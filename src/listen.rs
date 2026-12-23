//! `deskdive listen`: one line on stdout per thing said to the agent. Speech that
//! is not addressed to it is dropped here and never printed.

use std::{
    io::{self, Write},
    path::PathBuf,
    process::{ChildStdin, Command, Stdio},
    time::Duration,
};

use futures::StreamExt;
use serde::Serialize;
use tokio::time::Instant;

use crate::{
    audio::{AudioBackend, AudioError},
    models::speech::apple::{
        AppleSpeech, AppleSpeechEvent, MicrophoneAccess, microphone_access, microphone_name,
    },
};

/// Quiet that ends an utterance. Shorter cuts people off mid-thought.
const PAUSE: Duration = Duration::from_millis(1200);
/// Longest wait for the recognizer to settle its last words.
const SETTLE: Duration = Duration::from_secs(2);
/// Nonstop speech is sent in pieces of about this many bytes.
const LONG_UTTERANCE: usize = 600;
/// macOS sends zeros, not an error, until microphone access is granted. Some
/// headsets also send zeros while nobody speaks, so silence proves nothing.
const ACCESS_POLL: Duration = Duration::from_secs(1);
const QUIET_HINT: Duration = Duration::from_secs(15);
const RECONNECTS: u32 = 5;
/// After sleep or an audio restart a stream can stay open and deliver nothing.
const STALLED: Duration = Duration::from_secs(5);
const LEVEL_EVERY: Duration = Duration::from_millis(60);

pub struct ListenOptions {
    pub language: String,
    /// `None` passes on everything that is said.
    pub wake: Option<String>,
    /// How long the conversation stays open without the wake phrase.
    pub window: Duration,
    pub json: bool,
    /// Print everything as it is heard, for DeskDive.app.
    pub feed: bool,
    /// Show what the agent is being told, if DeskDive.app is installed.
    pub panel: bool,
    /// The input `audio` was opened with, for messages. `None` is the system input.
    pub microphone: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ListenError {
    #[error("On-device transcription needs macOS 26 or later, and a build made with its SDK")]
    Unsupported,
    #[error("Transcription failed: {0}")]
    Speech(String),
    #[error(transparent)]
    Audio(#[from] AudioError),
    #[error(
        "No microphone access. Allow this terminal in System Settings > Privacy & Security > Microphone, then reopen it"
    )]
    Denied,
    #[error(transparent)]
    Output(#[from] io::Error),
}

/// One line of the feed. Keep in sync with macos/DeskDive/Feed.swift.
#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Feed<'a> {
    Downloading,
    Ready {
        text: &'a str,
    },
    /// Loudness from 0 to 1.
    Level {
        value: f32,
    },
    Awake,
    Asleep,
    /// All of the current utterance so far.
    Partial {
        text: &'a str,
    },
    Utterance {
        text: &'a str,
    },
    Stopped,
    Error {
        code: &'a str,
        text: &'a str,
    },
}

/// Where the feed goes. A panel that has gone away never stops the listening.
/// Without the reader of a `feed`, nobody would know that the microphone is on.
enum Viewer {
    None,
    Stdout,
    Panel(ChildStdin),
}

impl Viewer {
    fn open(options: &ListenOptions) -> Self {
        if options.feed {
            return Self::Stdout;
        }
        if !options.panel {
            return Self::None;
        }
        let panel = app_executable().and_then(|app| {
            Command::new(app)
                .arg("--feed")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()
        });
        // The panel closes with this pipe, however this process ends.
        panel
            .and_then(|mut child| child.stdin.take())
            .map_or(Self::None, Self::Panel)
    }

    fn show(&mut self, event: Feed<'_>) {
        let Ok(mut line) = serde_json::to_vec(&event) else {
            return;
        };
        line.push(b'\n');
        let shown = match self {
            Self::None => return,
            Self::Stdout => {
                let mut out = io::stdout().lock();
                out.write_all(&line).and_then(|()| out.flush())
            }
            Self::Panel(pipe) => pipe.write_all(&line),
        };
        if shown.is_err() {
            *self = Self::None;
        }
    }
}

/// A second copy of the app's program, outside its bundle identity. Otherwise
/// macOS could send a request for the app to the panel.
fn app_executable() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    [home, Some("/".into())]
        .into_iter()
        .flatten()
        .map(|root| root.join("Applications/DeskDive.app/Contents/Helpers/DeskDiveFeed"))
        .find(|path| path.is_file())
}

/// Quiet rooms sit near -55 dB and close speech near -10 dB.
fn loudness(pcm: &[i16]) -> f32 {
    if pcm.is_empty() {
        return 0.;
    }
    let power = pcm.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / pcm.len() as f64;
    let decibels = 10. * (power / f64::from(i16::MAX).powi(2)).max(1e-12).log10();
    ((decibels + 55.) / 45.).clamp(0., 1.) as f32
}

fn words(text: &str) -> impl Iterator<Item = (String, usize)> {
    text.split_whitespace().filter_map(move |word| {
        let end = word.as_ptr() as usize - text.as_ptr() as usize + word.len();
        let word: String = word
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();
        (!word.is_empty()).then_some((word, end))
    })
}

/// "Claude" is rare enough in speech models that they often write a homophone.
fn same_word(heard: &str, wake: &str) -> bool {
    heard == wake
        || wake == "claude" && matches!(heard, "cloud" | "claud" | "clod" | "clawed" | "klaud")
}

/// What follows the wake phrase, which may come after other words.
fn after_wake<'a>(text: &'a str, wake: &str) -> Option<&'a str> {
    let wake: Vec<_> = words(wake).map(|(word, _)| word).collect();
    let heard: Vec<_> = words(text).collect();
    let end = heard
        .windows(wake.len().max(1))
        .find(|run| {
            run.iter()
                .zip(&wake)
                .all(|((word, _), w)| same_word(word, w))
        })?
        .last()?
        .1;
    Some(text[end..].trim_start_matches(|c: char| !c.is_alphanumeric()))
}

#[derive(Debug, PartialEq, Eq)]
enum Heard {
    Ignored,
    /// The wake phrase alone.
    Woken,
    Say(String),
    StopListening,
}

struct Gate {
    wake: Option<String>,
    window: Duration,
    open_until: Option<Instant>,
}

impl Gate {
    /// The part of `text` that is meant for the agent, if any is.
    fn addressed<'a>(&self, text: &'a str, started: Instant) -> Option<&'a str> {
        match self.wake.as_deref().map(|wake| after_wake(text, wake)) {
            None => Some(text),
            Some(Some(rest)) => Some(rest),
            Some(None) if self.open_until.is_some_and(|until| started <= until) => Some(text),
            Some(None) => None,
        }
        .map(str::trim)
    }

    /// Without a wake phrase the conversation never ends.
    fn must_close(&self, awake: bool) -> bool {
        awake && self.wake.is_some() && self.open_until.is_some()
    }

    fn admit(&mut self, text: &str, started: Instant, now: Instant) -> Heard {
        let Some(said) = self.addressed(text, started) else {
            return Heard::Ignored;
        };
        self.open_until = Some(now + self.window);
        if said.is_empty() {
            return Heard::Woken;
        }
        let spoken: Vec<_> = words(said).map(|(word, _)| word).collect();
        if spoken == ["stop", "listening"] {
            return Heard::StopListening;
        }
        // One utterance is one line, whatever the recognizer returns.
        Heard::Say(said.split_whitespace().collect::<Vec<_>>().join(" "))
    }
}

/// Joins recognizer results into utterances, ended by a pause.
#[derive(Default)]
struct Utterance {
    settled: String,
    partial: String,
    started: Option<Instant>,
    changed: Option<Instant>,
    flushed: Option<Instant>,
}

impl Utterance {
    fn partial(&mut self, text: String, now: Instant) {
        if text.trim() != self.partial.trim() {
            self.touch(now);
            self.partial = text;
        }
    }

    fn settle(&mut self, text: &str, now: Instant) {
        self.partial.clear();
        if !text.trim().is_empty() {
            // After a flush this is the end of the utterance, not more speech.
            if self.flushed.is_none() {
                self.touch(now);
            }
            self.settled.push(' ');
            self.settled.push_str(text.trim());
        }
    }

    /// Everything heard so far and when it began.
    fn so_far(&self) -> Option<(String, Instant)> {
        let text = format!("{} {}", self.settled.trim(), self.partial.trim());
        Some((text.trim().to_owned(), self.started?))
    }

    fn touch(&mut self, now: Instant) {
        self.started.get_or_insert(now);
        self.changed = Some(now);
        self.flushed = None;
    }

    /// When `take` or `needs_flush` can next have something to do.
    fn deadline(&self) -> Option<Instant> {
        match self.flushed {
            Some(at) => Some(at + SETTLE),
            None => self.changed.map(|at| at + PAUSE),
        }
    }

    fn needs_flush(&mut self, now: Instant) -> bool {
        let due = self.flushed.is_none()
            && !self.partial.trim().is_empty()
            && self.changed.is_some_and(|at| now >= at + PAUSE);
        if due {
            self.flushed = Some(now);
        }
        due
    }

    fn take(&mut self, now: Instant) -> Option<(String, Instant)> {
        let settled = self.partial.trim().is_empty();
        let over = match self.flushed {
            Some(at) => settled || now >= at + SETTLE,
            None => {
                settled
                    && (self.settled.len() >= LONG_UTTERANCE
                        || self.changed.is_some_and(|at| now >= at + PAUSE))
            }
        };
        if !over {
            return None;
        }
        std::mem::take(self).so_far()
    }
}

/// Runs until "stop listening", an error, or the end of the process.
pub async fn run(audio: &dyn AudioBackend, options: ListenOptions) -> Result<(), ListenError> {
    let mut viewer = Viewer::open(&options);
    let result = listen(audio, options, &mut viewer).await;
    match &result {
        Ok(()) => viewer.show(Feed::Stopped),
        Err(error) => viewer.show(Feed::Error {
            code: match error {
                ListenError::Denied => "microphone_denied",
                ListenError::Unsupported => "unsupported",
                _ => "failed",
            },
            text: &error.to_string(),
        }),
    }
    result
}

async fn listen(
    audio: &dyn AudioBackend,
    options: ListenOptions,
    viewer: &mut Viewer,
) -> Result<(), ListenError> {
    let mut hints = vec!["DeskDive"];
    hints.extend(options.wake.as_deref());
    let (speech, mut events) =
        AppleSpeech::open(&options.language, &hints).ok_or(ListenError::Unsupported)?;
    let mut gate = Gate {
        wake: options.wake.clone(),
        window: options.window,
        open_until: None,
    };
    let mut utterance = Utterance::default();
    let mut microphone = audio.capture_16k();
    let mut access = microphone_access();
    let mut poll_access = tokio::time::interval(ACCESS_POLL);
    let mut quiet_hint = Some(Instant::now() + QUIET_HINT);
    let mut failures = 0;
    let mut last_frame = Instant::now();
    let mut last_level = Instant::now();
    let mut awake = options.wake.is_none();
    let mut shown = String::new();

    loop {
        let deadline = utterance.deadline();
        tokio::select! {
            event = events.recv() => {
                let now = Instant::now();
                match event {
                    Some(AppleSpeechEvent::Partial(text)) => utterance.partial(text, now),
                    Some(AppleSpeechEvent::Final(text)) => utterance.settle(&text, now),
                    Some(AppleSpeechEvent::Ready) => {
                        let device = options.microphone.clone().or_else(microphone_name);
                        let device = device.unwrap_or_else(|| "the microphone".into());
                        let start = match &options.wake {
                            Some(wake) => format!("Say \"{wake}\", then talk."),
                            None => "Everything said is printed.".into(),
                        };
                        eprintln!("Listening to {device}. {start} Say \"stop listening\" to end.");
                        viewer.show(Feed::Ready { text: &device });
                        if !awake {
                            viewer.show(Feed::Asleep);
                        }
                    }
                    Some(AppleSpeechEvent::Downloading) => {
                        eprintln!("macOS is downloading the {} speech model.", options.language);
                        viewer.show(Feed::Downloading);
                    }
                    Some(AppleSpeechEvent::Failed(reason)) => return Err(ListenError::Speech(reason)),
                    None => return Err(ListenError::Speech("recognizer closed".into())),
                }
            }
            frame = microphone.next() => match frame {
                Some(Ok(pcm)) => {
                    failures = 0;
                    last_frame = Instant::now();
                    if awake && last_frame >= last_level + LEVEL_EVERY {
                        last_level = last_frame;
                        viewer.show(Feed::Level { value: loudness(&pcm) });
                    }
                    if pcm.iter().any(|&sample| sample != 0) {
                        quiet_hint = None;
                    }
                    speech.push(&pcm);
                }
                // Headphones connecting or leaving end the stream of the old device.
                failure => {
                    failures += 1;
                    if failures > RECONNECTS {
                        return Err(match failure {
                            Some(Err(error)) => error.into(),
                            _ => AudioError::Capture("microphone closed".into()).into(),
                        });
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    microphone = audio.capture_16k();
                    last_frame = Instant::now();
                }
            },
            () = tokio::time::sleep_until(last_frame + STALLED), if access == MicrophoneAccess::Granted => {
                microphone = audio.capture_16k();
                last_frame = Instant::now();
            }
            () = async { tokio::time::sleep_until(gate.open_until.unwrap()).await }, if gate.must_close(awake) && deadline.is_none() => {}
            _ = poll_access.tick(), if access != MicrophoneAccess::Granted => {
                access = microphone_access();
                match access {
                    MicrophoneAccess::Denied => return Err(ListenError::Denied),
                    // The stream opened before the answer can stay silent.
                    MicrophoneAccess::Granted => microphone = audio.capture_16k(),
                    MicrophoneAccess::Undetermined => {}
                }
            }
            () = async { tokio::time::sleep_until(quiet_hint.unwrap()).await }, if quiet_hint.is_some() => {
                quiet_hint = None;
                eprintln!("No sound from the microphone yet. It may be muted or in its case. --microphone picks another.");
            }
            () = async { tokio::time::sleep_until(deadline.unwrap()).await }, if deadline.is_some() => {}
        }

        if options.feed && matches!(viewer, Viewer::None) {
            return Ok(());
        }
        let now = Instant::now();
        // Words appear while they are spoken, but only those meant for the agent.
        let live = utterance.so_far().and_then(|(text, started)| {
            let text = gate.addressed(&text, started)?;
            Some(text.to_owned())
        });
        let open = options.wake.is_none()
            || live.is_some()
            || gate.open_until.is_some_and(|until| now < until);
        if open != awake {
            awake = open;
            viewer.show(if open { Feed::Awake } else { Feed::Asleep });
        }
        if let Some(text) = live
            && !text.is_empty()
            && text != shown
        {
            viewer.show(Feed::Partial { text: &text });
            shown = text;
        }
        if utterance.needs_flush(now) {
            speech.flush();
        }
        if let Some((text, started)) = utterance.take(now)
            && !text.is_empty()
        {
            shown.clear();
            match gate.admit(&text, started, now) {
                Heard::Ignored => {}
                Heard::Woken => eprintln!("Go ahead."),
                Heard::StopListening => return Ok(()),
                Heard::Say(text) if options.feed => viewer.show(Feed::Utterance { text: &text }),
                Heard::Say(text) => {
                    viewer.show(Feed::Utterance { text: &text });
                    let mut out = io::stdout().lock();
                    if options.json {
                        writeln!(
                            out,
                            "{}",
                            serde_json::json!({"type": "speech", "text": text})
                        )?;
                    } else {
                        writeln!(out, "{text}")?;
                    }
                    out.flush()?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_phrase_survives_punctuation_homophones_and_leading_words() {
        for (text, rest) in [
            ("Hey, Claude, run the tests.", Some("run the tests.")),
            ("Hey Cloud run the tests.", Some("run the tests.")),
            ("So, um, hey Claude. What's next?", Some("What's next?")),
            ("Hey Claude.", Some("")),
            ("I told Claude to run the tests.", None),
            ("Hey, the cloud looks nice.", None),
            ("", None),
        ] {
            assert_eq!(after_wake(text, "hey claude"), rest, "{text:?}");
        }
        assert_eq!(after_wake("Olá, João: abre", "olá joão"), Some("abre"));
    }

    #[test]
    fn conversation_stays_open_for_its_window_and_then_needs_the_wake_phrase() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let mut gate = Gate {
            wake: Some("hey claude".into()),
            window: Duration::from_secs(60),
            open_until: None,
        };
        let say = |text: &str| Heard::Say(text.into());
        assert_eq!(gate.admit("Private talk.", at(0), at(1)), Heard::Ignored);
        assert_eq!(gate.admit("Stop listening.", at(1), at(2)), Heard::Ignored);
        assert_eq!(gate.admit("Hey Claude.", at(3), at(4)), Heard::Woken);
        assert_eq!(
            gate.admit("Run the tests.", at(5), at(6)),
            say("Run the tests.")
        );
        // Judged by when it began, so a long sentence is not lost.
        assert_eq!(gate.admit("And\nthen", at(65), at(90)), say("And then"));
        assert_eq!(
            gate.admit("Dinner is ready.", at(151), at(152)),
            Heard::Ignored
        );
        assert_eq!(
            gate.admit("Hey Claude, stop listening.", at(200), at(201)),
            Heard::StopListening
        );

        assert!(gate.must_close(true));
        gate.wake = None;
        assert_eq!(gate.admit("Anything.", at(900), at(901)), say("Anything."));
        assert!(gate.open_until.is_some() && !gate.must_close(true));
    }

    #[test]
    fn only_words_meant_for_the_agent_are_shown_while_they_are_spoken() {
        let start = Instant::now();
        let mut gate = Gate {
            wake: Some("hey claude".into()),
            window: Duration::from_secs(15),
            open_until: None,
        };
        assert_eq!(gate.addressed("Private talk", start), None);
        assert_eq!(gate.addressed("Hey Claude", start), Some(""));
        assert_eq!(gate.addressed("Hey Claude open", start), Some("open"));
        gate.open_until = Some(start);
        assert_eq!(gate.addressed("And then", start), Some("And then"));
        let later = start + Duration::from_secs(1);
        assert_eq!(gate.addressed("Private talk", later), None);
    }

    #[test]
    fn feed_lines_match_the_app() {
        let line = |event: Feed| serde_json::to_string(&event).unwrap();
        assert_eq!(line(Feed::Awake), r#"{"event":"awake"}"#);
        assert_eq!(
            line(Feed::Partial { text: "Open the" }),
            r#"{"event":"partial","text":"Open the"}"#
        );
        assert_eq!(
            line(Feed::Error {
                code: "microphone_denied",
                text: "No"
            }),
            r#"{"event":"error","code":"microphone_denied","text":"No"}"#
        );
    }

    #[test]
    fn loudness_spans_silence_to_speech() {
        assert_eq!(loudness(&[]), 0.);
        assert_eq!(loudness(&[0; 320]), 0.);
        assert_eq!(loudness(&[i16::MAX; 320]), 1.);
        let speech = loudness(&[1500; 320]);
        assert!((0.4..0.8).contains(&speech), "{speech}");
    }

    #[test]
    fn a_pause_joins_settled_and_late_words_into_one_utterance() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut heard = Utterance::default();
        assert_eq!(heard.deadline(), None);
        heard.partial("Open the".into(), at(0));
        heard.settle("Open the door.", at(300));
        heard.partial("Then".into(), at(900));
        // The same guess again is not new speech.
        heard.partial("Then".into(), at(2000));
        assert!(!heard.needs_flush(at(2099)));
        assert!(heard.needs_flush(at(2100)));
        assert!(!heard.needs_flush(at(2101)), "flushed once");
        assert_eq!(heard.take(at(2101)), None, "waits for the last words");
        heard.settle("Then leave.", at(2300));
        assert_eq!(
            heard.take(at(2300)),
            Some(("Open the door. Then leave.".into(), at(0)))
        );
        assert_eq!(heard.take(at(9000)), None);
        assert_eq!(heard.deadline(), None);
    }

    #[test]
    fn speech_resuming_during_a_flush_and_a_silent_recognizer_lose_nothing() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut heard = Utterance::default();
        heard.partial("One".into(), at(0));
        assert!(heard.needs_flush(at(1200)));
        heard.partial("One two".into(), at(1300));
        assert_eq!(heard.take(at(1300)), None);
        assert!(heard.needs_flush(at(2500)));
        assert_eq!(heard.take(at(4499)), None);
        assert_eq!(heard.take(at(4500)), Some(("One two".into(), at(0))));
    }

    /// Needs the en-US model. Run with `--ignored`.
    #[tokio::test]
    #[ignore = "uses the system speech model"]
    async fn transcribes_synthesized_speech_from_a_live_stream() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("speech.wav");
        let status = std::process::Command::new("say")
            .args(["-v", "Samantha", "--data-format=LEI16@16000", "-o"])
            .arg(&wav)
            .arg("Hey Claude, run the tests. [[slnc 2500]] Now open the settings.")
            .status()
            .unwrap();
        assert!(status.success());
        let bytes = std::fs::read(&wav).unwrap();
        let data = bytes.windows(4).position(|w| w == b"data").unwrap() + 8;
        let pcm: Vec<i16> = bytes[data..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect();
        let (speech, mut events) = AppleSpeech::open("en-US", &["hey claude"]).unwrap();
        while events.recv().await.unwrap() != AppleSpeechEvent::Ready {}

        let mut heard = Utterance::default();
        let mut said = Vec::new();
        let mut frames = pcm.chunks(320).map(<[i16]>::to_vec);
        let mut clock = tokio::time::interval(Duration::from_millis(20));
        let begun = Instant::now();
        while begun.elapsed() < Duration::from_secs(14) && said.len() < 2 {
            tokio::select! {
                _ = clock.tick() => speech.push(&frames.next().unwrap_or(vec![0; 320])),
                event = events.recv() => match event.unwrap() {
                    AppleSpeechEvent::Partial(text) => heard.partial(text, Instant::now()),
                    AppleSpeechEvent::Final(text) => heard.settle(&text, Instant::now()),
                    other => panic!("{other:?}"),
                }
            }
            if heard.needs_flush(Instant::now()) {
                speech.flush();
            }
            if let Some((text, _)) = heard.take(Instant::now()) {
                eprintln!("{:?} {text}", begun.elapsed());
                said.push(text);
            }
        }
        assert_eq!(said.len(), 2, "{said:?}");
        assert_eq!(after_wake(&said[0], "hey claude"), Some("run the tests."));
        assert_eq!(said[1], "Now open the settings.");
    }
}
