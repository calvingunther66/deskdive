//! Only the owner may turn a physical hold into a conversational cue.
use super::*;
use crate::desktop::F8Edge;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum InputUse {
    Free,
    Pointing(PointingCue),
    Actuating,
}

/// Slow movement counts as one gesture until the hand rests this long.
const MOTION_REST: Duration = Duration::from_millis(250);
/// How long a Resume click may wait for the restarted monitor to prove itself.
const RESUME_WAIT: Duration = Duration::from_secs(10);

impl Owner {
    /// When to stop watching input. Between steps it stays on, so that a person
    /// can still take over while the model thinks.
    pub(super) fn watch_rest_at(&self) -> Option<tokio::time::Instant> {
        let release = self.config.idle_input_release?;
        let busy = self.job.is_some()
            || self.pending.is_some()
            || self.browser_check.is_some()
            || self.speech.is_some()
            || self.playback.is_some()
            || self.authority.current_owner().is_some()
            || self.dialogue.as_ref().is_some_and(|brain| !brain.dormant);
        if self.watch_resting || self.monitor != MonitorState::Healthy || busy {
            return None;
        }
        match self.status.state {
            Terminated => Some(self.last_active),
            Ready | Paused => Some(self.last_active + release),
            _ => None,
        }
    }

    pub(super) fn needs_watch(&self, control: &Control) -> bool {
        match control {
            Control::Resume(_) => true,
            Control::AcquireGrant(..)
            | Control::BeginEdit(_)
            | Control::Command(..)
            | Control::Interrupt(..)
            | Control::ResetSession(..)
            | Control::SetMuted(false, _) => !matches!(self.status.state, Paused | Terminated),
            _ => false,
        }
    }

    /// Watch input again before anything can act on the desktop.
    pub(super) async fn watch_input(
        &mut self,
        inputs: &mut BoxStream<'static, Result<InputEvent, DesktopError>>,
    ) {
        self.last_active = tokio::time::Instant::now();
        if !std::mem::take(&mut self.watch_resting) {
            return;
        }
        *inputs = self.desktop.events();
        // Without a working watcher, pause here rather than after the action.
        match inputs.next().now_or_never() {
            None => {}
            Some(Some(Ok(event))) => self.input(event).await,
            Some(failure) => self.monitor_failed(failure.and_then(Result::err)).await,
        }
    }

    /// Nobody has used the desktop for a while. The ID and bounds stay to fence
    /// the next action, and `Work::before` fetches new pixels for it.
    pub(super) fn release_frames(&mut self) {
        // Input goes unseen from here on, so the focus can move unnoticed.
        self.acted = None;
        if self.dialogue.is_some() {
            return;
        }
        let empty = Arc::new(image::RgbaImage::new(0, 0));
        for held in [&mut self.last, &mut self.client_observation]
            .into_iter()
            .flatten()
        {
            held.frame = empty.clone();
        }
    }

    /// A restarted monitor must report physical input before anything can act.
    pub(super) fn reconnect_monitor(
        &mut self,
        inputs: &mut BoxStream<'static, Result<InputEvent, DesktopError>>,
    ) {
        if self.monitor == MonitorState::Failed {
            *inputs = self.desktop.events();
            self.monitor = MonitorState::AwaitingPhysicalInput;
        }
    }

    /// Resume was clicked on the desktop. After a monitor failure, the next
    /// physical event completes it, so that nobody has to click twice.
    pub(super) async fn resume_clicked(
        &mut self,
        inputs: &mut BoxStream<'static, Result<InputEvent, DesktopError>>,
    ) {
        if self.monitor == MonitorState::Healthy {
            let _ = self.resume().await;
        } else {
            self.reconnect_monitor(inputs);
            self.resume_by = Some(Instant::now() + RESUME_WAIT);
        }
    }

    pub(super) async fn monitor_proved(&mut self, event: &InputEvent) {
        self.monitor = MonitorState::Healthy;
        if self.resume_by.take().is_some_and(|by| Instant::now() <= by)
            && !event.is_interrupting_escape(true)
        {
            let _ = self.resume().await;
        }
    }

    pub(super) async fn monitor_failed(&mut self, error: Option<DesktopError>) {
        self.monitor = MonitorState::Failed;
        let caps = self.desktop.capabilities();
        if caps.capture && !caps.input_injection {
            // The optional monitor cannot revoke read-only observation.
            return;
        }
        self.status.pause_cause = Some(PauseCause::MonitorLost);
        let reason = error.map_or_else(|| "disconnected".into(), |e| e.to_string());
        self.pause_with_error(format!("Physical input monitor unavailable: {reason}"))
            .await;
    }

    fn cue(&mut self, cue: PointingCue) {
        if let Some(brain) = &mut self.dialogue
            && let Some(epoch) = brain.epoch
            && let Some(frame) = &self.last
            && cue.observation_id == frame.observation_id
        {
            brain.enqueue(
                BrainInput::Pointing {
                    epoch,
                    observation: frame.clone(),
                    scene_revision: self.status.scene_revision,
                    cue,
                },
                None,
                self.status.scene_revision,
            );
        }
    }

    pub(super) fn retire_pointing(&mut self) {
        if let InputUse::Pointing(cue) = self.input_use {
            self.input_use = InputUse::Free;
            self.cue(PointingCue { point: None, ..cue });
        }
    }

    // This runs on the input loop. Bound both drawing and clearing the ring.
    pub(super) async fn paint_pointing(&mut self) -> Result<(), OverlayError> {
        tokio::time::timeout(Duration::from_millis(80), self.present())
            .await
            .map_err(|_| OverlayError::Unavailable("Pointing display timed out".into()))?
    }

    async fn pointing_input(&mut self, event: &InputEvent) -> bool {
        let edge = event.f8_edge(self.config.conversational_pointing);
        // A configured pointing key has no function on a trusted review card.
        if self.status.state == Reviewing {
            return edge.is_some();
        }
        if edge == Some(F8Edge::Up) && matches!(self.input_use, InputUse::Pointing(_)) {
            self.retire_pointing();
            if let Err(error) = self.paint_pointing().await {
                self.report_error(error);
            }
            return true;
        }
        let Some(frame) = &self.last else {
            return false;
        };
        let point = match (self.input_use, edge, &event.kind) {
            (InputUse::Free, Some(F8Edge::Down), _) => {
                let Some(pointer) = frame.pointer else {
                    return false;
                };
                pointer.point
            }
            (InputUse::Pointing(_), Some(F8Edge::Down), _) => return true,
            (InputUse::Pointing(cue), _, InputKind::Motion { dx, dy })
                if frame.observation_id == cue.observation_id =>
            {
                let Some(mut point) = cue.point else {
                    return false;
                };
                let shift = |p: f64, delta: f64, extent: u32| {
                    if extent <= 1 {
                        0.
                    } else {
                        (p + delta / f64::from(extent - 1)).clamp(0., 1.)
                    }
                };
                point.x = shift(point.x, *dx, frame.bounds.width);
                point.y = shift(point.y, *dy, frame.bounds.height);
                if Some(point) == cue.point {
                    return true;
                }
                point
            }
            _ => return false,
        };
        if self.status.state != Running
            || self.job.is_some()
            || self.pending.is_some()
            || self.overlay.active_trusted().is_some()
            || self.monitor != MonitorState::Healthy
            || !self.intervention_available()
            || !self.models.brain.supports_pointing()
            || !self
                .dialogue
                .as_ref()
                .is_some_and(|d| d.can_point(frame.observation_id, self.status.scene_revision))
        {
            self.retire_pointing();
            return false;
        }
        let cue = PointingCue {
            observation_id: frame.observation_id,
            point: Some(point),
        };
        self.input_use = InputUse::Pointing(cue);
        if let Err(error) = self.paint_pointing().await {
            self.retire_pointing();
            self.report_error(error);
            // The original request may already be queued on the native thread.
            let _ = self.paint_pointing().await;
        } else {
            self.cue(cue);
        }
        true
    }

    fn drifted(&mut self, at: Instant, dx: f64, dy: f64) -> bool {
        let (x, y) = match self.drift {
            Some((last, x, y)) if at.saturating_duration_since(last) <= MOTION_REST => (x, y),
            _ => (0., 0.),
        };
        let (x, y) = (x + dx, y + dy);
        self.drift = Some((at, x, y));
        dx.hypot(dy).max(x.hypot(y)) > self.config.deadband_px
    }

    pub(super) async fn input(&mut self, event: InputEvent) {
        if !event
            .source
            .may_interrupt(self.config.interrupt_on_external_input)
        {
            return;
        }
        let physical = event.source == InputSource::Physical;
        // The focus may have moved, so the client must look again. Off macOS it
        // can also follow the pointer.
        if match event.kind {
            InputKind::Key { pressed, .. } | InputKind::Button { pressed, .. } => pressed,
            InputKind::Motion { .. } => !cfg!(target_os = "macos"),
            InputKind::Scroll { .. } => false,
        } {
            self.acted = None;
        }
        if physical && self.input_use != InputUse::Actuating && self.pointing_input(&event).await {
            return;
        }
        let cause = if physical {
            PauseCause::PhysicalTakeover
        } else {
            PauseCause::ExternalInput
        };
        // Physical events can queue while a local speech interruption drains.
        let running = self.input_use == InputUse::Actuating
            || self.status.state == Running
            || (matches!(self.status.state, Ready | Listening)
                && (self.authority.current_owner().is_some() || self.browser_check.is_some()))
            || self.job.is_some() && !self.observing && self.pending.is_none()
            || (self.status.state == Listening
                && self.takeover_until.is_some_and(|until| event.at <= until));
        let takeover = match event.kind {
            _ if event.is_interrupting_escape(self.config.interrupt_on_external_input) => {
                if self
                    .last_escape
                    .as_ref()
                    .and_then(|last| event.interval_since(last))
                    .is_some_and(|gap| gap <= DOUBLE_ESCAPE_WINDOW)
                {
                    self.last_escape = None;
                    let _ = self.interrupt(Terminated).await;
                    return;
                }
                self.last_escape = Some(event);
                if !matches!(self.status.state, Paused | Terminated) {
                    let _ = self.pause_for(cause).await;
                }
                return;
            }
            InputKind::Key { key, pressed } if physical && self.status.state == Reviewing => {
                match key.to_ascii_lowercase().as_str() {
                    "ctrl" | "control" | "control_l" | "control_r" => {
                        self.review_ctrl = pressed && self.job.is_none();
                        return;
                    }
                    "enter" | "return" | "ctrl+enter"
                        if pressed
                            && (self.review_ctrl || key.eq_ignore_ascii_case("ctrl+enter")) =>
                    {
                        self.review_ctrl = false;
                        self.activate_review(
                            self.status.review_id.unwrap(),
                            ReviewOrigin::PhysicalShortcut,
                        )
                        .await;
                        return;
                    }
                    _ => pressed,
                }
            }
            InputKind::Key { pressed, .. } => pressed,
            // The user must be able to move the pointer to a trusted decision.
            InputKind::Motion { dx, dy } => {
                running && self.overlay.active_trusted().is_none() && self.drifted(event.at, dx, dy)
            }
            InputKind::Button {
                pressed,
                on_overlay,
                ..
            } => pressed && !(physical && on_overlay),
            InputKind::Scroll { delta } => {
                let owned = physical
                    && self.status.state == Reviewing
                    && self.pending.as_ref().is_some_and(|pending| {
                        !pending.withdrawn
                            && pending.pin.is_some()
                            && self.desktop.review_scroll_owner(&event)
                                == Some(pending.prompt.presentation_id)
                    });
                delta != 0 && !owned
            }
        };
        if takeover && (running || self.status.state == Reviewing) {
            let _ = self.pause_for(cause).await;
        }
    }
}
