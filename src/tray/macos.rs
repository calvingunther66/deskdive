// Premultiplied black with an antialiased alpha mask. The status bar supplies the tint.
fn helmet_at(size: usize) -> Vec<u8> {
    let mut pixels = vec![0; size * size * 4];
    for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let mut samples = 0;
        for a in 0..4 {
            for b in 0..4 {
                let x =
                    (((i % size) as f64 + (a as f64 + 0.5) / 4.) * 36. / size as f64 - 18.).abs();
                let y = ((i / size) as f64 + (b as f64 + 0.5) / 4.) * 36. / size as f64;
                let shell = x * x + (y - 17.).powi(2) <= 14. * 14.
                    || (x < 15. && (16.0..=24.0).contains(&y));
                let visor = (x - 6.).max(0.).powi(2) + (y - 19.).powi(2) <= 5.5 * 5.5;
                if shell && !visor {
                    samples += 1;
                }
            }
        }
        pixel[3] = (255 * samples / 16) as u8;
    }
    pixels
}

/// The helmet in white on a solid badge, for while the agent has the desktop.
/// Not a template, so the status bar keeps the color.
fn badge_at(size: usize) -> Vec<u8> {
    const ACCENT: [f64; 3] = [255., 107., 44.];
    let mut pixels = helmet_at(size);
    let (half, radius) = (size as f64 / 2., size as f64 / 4.);
    for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let corner = |at: usize| ((at as f64 + 0.5 - half).abs() - (half - radius)).max(0.);
        let edge = radius - corner(i % size).hypot(corner(i / size));
        let coverage = (edge + 0.5).clamp(0., 1.);
        let helmet = f64::from(pixel[3]) / 255.;
        for (channel, accent) in pixel.iter_mut().zip(ACCENT) {
            *channel = ((accent + (255. - accent) * helmet) * coverage).round() as u8;
        }
        pixel[3] = (255. * coverage).round() as u8;
    }
    pixels
}

fn helmet() -> [u8; 36 * 36 * 4] {
    helmet_at(36).try_into().unwrap()
}

const START_RECORDING: isize = 4;
const STOP_RECORDING: isize = 5;
#[cfg(target_os = "macos")]
const PAUSE: isize = 6;
#[cfg(target_os = "macos")]
const STOP: isize = 7;
#[cfg(target_os = "macos")]
const ALLOW_SCREEN: isize = 8;
#[cfg(target_os = "macos")]
const ALLOW_ACCESS: isize = 9;

pub(crate) fn recording_entry(
    panel: &crate::overlay::panel::QuickPanel,
) -> Option<(isize, &'static str)> {
    use crate::overlay::PanelAction;
    let (label, action) = panel.recording_action()?;
    let tag = match action {
        PanelAction::StartRecording => START_RECORDING,
        PanelAction::StopRecording => STOP_RECORDING,
        _ => return None,
    };
    Some((tag, label))
}

#[cfg(target_os = "macos")]
pub(super) fn start() -> std::sync::Arc<dyn super::TrayHost> {
    native::start()
}

#[cfg(test)]
mod tests {
    #[test]
    fn control_badge_is_a_solid_premultiplied_tile_with_a_white_helmet() {
        let pixels = super::badge_at(36);
        let at = |x: usize, y: usize| &pixels[(y * 36 + x) * 4..][..4];
        assert_eq!(at(18, 5), [255; 4]);
        assert_eq!(at(18, 19), [255, 107, 44, 255]);
        assert_eq!(at(0, 18), [255, 107, 44, 255]);
        assert_eq!(at(0, 0)[3], 0);
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[..3].iter().all(|c| *c <= p[3]))
        );
    }

    #[test]
    fn template_helmet_has_clear_edges_and_transparent_visor() {
        let pixels = super::helmet();
        let alpha = |x: usize, y: usize| pixels[(y * 36 + x) * 4 + 3];
        assert_eq!(alpha(18, 5), 255);
        assert_eq!(alpha(18, 19), 0);
        assert_eq!(alpha(18, 29), 255);
        for y in 0..36 {
            assert_eq!(alpha(0, y), 0);
            for x in 0..36 {
                assert_eq!(alpha(x, y), alpha(35 - x, y));
            }
        }
        assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[..3] == [0; 3]));
        let scale3 = super::helmet_at(54);
        let alpha3 = |x: usize, y: usize| scale3[(y * 54 + x) * 4 + 3];
        assert_eq!(alpha3(27, 8), 255);
        assert_eq!(alpha3(27, 28), 0);
        for y in 0..54 {
            for x in 0..27 {
                assert_eq!(alpha3(x, y), alpha3(53 - x, y));
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod native {
    use crate::{
        control::SessionState,
        daemon::{
            SystemAccess,
            lifecycle::{ACCESSIBILITY_SETTINGS, SCREEN_RECORDING_SETTINGS},
        },
        desktop::macos::objc::{Id, NO, ObjcBool, YES, class, msg, rgba_bitmap, sel_registerName},
        i18n::{I18nCatalog, MsgKey},
        overlay::{
            NativeOverlay,
            panel::{PanelAction, QuickPanel},
        },
        tray::{TrayAvailability, TrayHost},
    };
    use core_graphics::{base::CGFloat, display::CGSize};
    use futures::stream::{self, BoxStream};
    use std::{
        cell::RefCell,
        collections::HashMap,
        ffi::{CString, c_char, c_void},
        ptr::null_mut,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };
    use tokio::sync::{broadcast, watch};

    // NSStatusBar.h defines NSVariableStatusItemLength inline.
    const NS_VARIABLE_STATUS_ITEM_LENGTH: CGFloat = -1.0;
    unsafe extern "C" {
        fn objc_allocateClassPair(parent: Id, name: *const c_char, extra: usize) -> Id;
        fn objc_registerClassPair(class: Id);
        fn objc_disposeClassPair(class: Id);
        fn class_addMethod(
            class: Id,
            selector: Id,
            implementation: *const c_void,
            types: *const c_char,
        ) -> ObjcBool;
    }

    struct Host {
        id: usize,
        availability: watch::Sender<TrayAvailability>,
        actions: broadcast::Sender<PanelAction>,
    }

    pub(super) fn start() -> Arc<dyn TrayHost> {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let availability = watch::channel(TrayAvailability::Unavailable).0;
        let actions = broadcast::channel(32).0;
        let host = Arc::new(Host {
            id,
            availability: availability.clone(),
            actions: actions.clone(),
        });
        NativeOverlay::dispatch_appkit(move || {
            if let Some(item) = Item::attach(actions, availability.clone()) {
                ITEMS.with_borrow_mut(|items| items.insert(id, item));
                availability.send_replace(TrayAvailability::Available);
            }
        });
        host
    }

    impl TrayHost for Host {
        fn availability(&self) -> watch::Receiver<TrayAvailability> {
            self.availability.subscribe()
        }
        fn actions(&self) -> BoxStream<'static, PanelAction> {
            Box::pin(stream::unfold(
                self.actions.subscribe(),
                |mut rx| async move {
                    loop {
                        match rx.recv().await {
                            Ok(action) => return Some((action, rx)),
                            Err(broadcast::error::RecvError::Closed) => return None,
                            Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        }
                    }
                },
            ))
        }
        fn update(&self, panel: QuickPanel) -> std::io::Result<()> {
            let id = self.id;
            let replay = match panel.replay_action() {
                Some(PanelAction::ReplayHistory {
                    session_id,
                    timestamp_ms,
                }) => Some((session_id, timestamp_ms)),
                _ => None,
            };
            NativeOverlay::dispatch_appkit(move || {
                ITEMS.with_borrow(|items| {
                    if let Some(item) = items.get(&id) {
                        *item.replay.borrow_mut() = replay;
                        item.menu(&panel, replay.is_some());
                    }
                })
            });
            Ok(())
        }
    }
    impl Drop for Host {
        fn drop(&mut self) {
            let id = self.id;
            NativeOverlay::dispatch_appkit(move || {
                ITEMS.with_borrow_mut(|items| items.remove(&id));
            });
        }
    }

    // Only the AppKit thread ever owns a native reference. A host may outlive
    // run_with_appkit, so release any remaining registrations before it returns.
    thread_local! {
    static ITEMS:RefCell<HashMap<usize,Item>>=RefCell::new(HashMap::new());
    }
    impl NativeOverlay {
        pub(crate) fn clear_status_items() {
            ITEMS.with_borrow_mut(|items| items.clear());
        }

        /// Call on the AppKit thread.
        pub(crate) fn mark_status_items(in_control: bool) {
            ITEMS.with_borrow(|items| {
                for item in items.values() {
                    let image = icon(in_control);
                    if !image.is_null() {
                        unsafe {
                            let button = msg!(item.status, c"button", Id);
                            msg!(button, c"setImage:", (), Id => image);
                        }
                    }
                }
            });
        }
    }
    struct Item {
        status: Id,
        target: Id,
        menu: RefCell<Id>,
        actions: broadcast::Sender<PanelAction>,
        availability: watch::Sender<TrayAvailability>,
        replay: RefCell<Option<(uuid::Uuid, u64)>>,
    }

    fn is_context_click(status: Id, sender: Id) -> bool {
        unsafe {
            // The panel entry in the menu also has tag zero.
            if sender != msg!(status, c"button", Id) {
                return false;
            }
            let app = msg!(class(c"NSApplication"), c"sharedApplication", Id);
            let event = msg!(app, c"currentEvent", Id);
            matches!(msg!(event, c"type", usize), 3 | 4)
                || msg!(event, c"modifierFlags", usize) & (1usize << 18) != 0
        }
    }

    /// Show the setting, and the file to drag into its list if it is missing there.
    fn open_settings(pane: &'static str) {
        std::thread::spawn(move || {
            let open = |args: &[&std::ffi::OsStr]| {
                let _ = std::process::Command::new("/usr/bin/open")
                    .args(args)
                    .status();
            };
            if let Ok(exe) = std::env::current_exe() {
                open(&["-R".as_ref(), exe.as_os_str()]);
            }
            open(&[pane.as_ref()]);
        });
    }

    extern "C" fn perform(target: Id, _cmd: Id, sender: Id) {
        let tag = unsafe { msg!(sender, c"tag", isize) };
        match tag {
            super::ALLOW_SCREEN => return open_settings(SCREEN_RECORDING_SETTINGS),
            super::ALLOW_ACCESS => return open_settings(ACCESSIBILITY_SETTINGS),
            _ => {}
        }
        let popup = ITEMS.with(|items| {
            let items = items.try_borrow().ok()?;
            let item = items.values().find(|item| item.target == target)?;
            let action = match tag {
                0 if is_context_click(item.status, sender) => {
                    let menu = *item.menu.borrow();
                    if menu.is_null() {
                        return None;
                    }
                    let status = unsafe { msg!(item.status, c"retain", Id) };
                    return Some((status, sender, menu));
                }
                1 => PanelAction::OpenConsole,
                2 => PanelAction::Quit,
                super::START_RECORDING => PanelAction::StartRecording,
                super::STOP_RECORDING => PanelAction::StopRecording,
                super::PAUSE => PanelAction::Pause,
                super::STOP => PanelAction::Stop,
                3 => {
                    let (session_id, timestamp_ms) = (*item.replay.borrow())?;
                    PanelAction::ReplayHistory {
                        session_id,
                        timestamp_ms,
                    }
                }
                _ => PanelAction::TogglePanel,
            };
            let _ = item.actions.send(action);
            None
        });
        // AppKit can dispatch menu actions and remove the item while tracking the menu.
        if let Some((status, button, menu)) = popup {
            unsafe {
                msg!(status, c"setMenu:", (), Id => menu);
                msg!(button, c"performClick:", (), Id => null_mut());
                msg!(status, c"setMenu:", (), Id => null_mut());
                msg!(status, c"release", ());
            }
        }
    }

    fn target_class() -> Id {
        let name = c"DeskDiveTrayTarget";
        let existing = class(name);
        if !existing.is_null() {
            return existing;
        }
        unsafe {
            let cls = objc_allocateClassPair(class(c"NSObject"), name.as_ptr(), 0);
            if cls.is_null() {
                return cls;
            }
            if class_addMethod(
                cls,
                sel_registerName(c"performAction:".as_ptr()),
                perform as *const c_void,
                c"v@:@".as_ptr(),
            ) == NO
            {
                objc_disposeClassPair(cls);
                return null_mut();
            }
            objc_registerClassPair(cls);
            cls
        }
    }

    fn icon(in_control: bool) -> Id {
        let sides = if in_control {
            [(36, super::badge_at(36)), (54, super::badge_at(54))]
        } else {
            [(36, super::helmet().to_vec()), (54, super::helmet_at(54))]
        };
        unsafe {
            let size = CGSize::new(18., 18.);
            let image =
                msg!(msg!(class(c"NSImage"), c"alloc", Id), c"initWithSize:", Id, CGSize => size);
            msg!(image, c"autorelease", Id);
            for (side, pixels) in sides {
                let rep = rgba_bitmap(side, side);
                if rep.is_null() {
                    return null_mut();
                }
                let dst = msg!(rep, c"bitmapData", *mut u8);
                if dst.is_null() {
                    return null_mut();
                }
                std::ptr::copy_nonoverlapping(pixels.as_ptr(), dst, pixels.len());
                msg!(rep, c"setSize:", (), CGSize => size);
                msg!(image, c"addRepresentation:", (), Id => rep);
            }
            msg!(image, c"setTemplate:", (), ObjcBool => if in_control { NO } else { YES });
            image
        }
    }

    /// Menu entries by tag, in the groups that separators divide.
    fn groups(panel: &QuickPanel, has_replay: bool) -> Vec<Vec<(isize, &'static str)>> {
        let catalog = I18nCatalog::new(panel.settings.locale);
        let t = |key| catalog.text(key);
        let state = panel.session_state.unwrap_or(SessionState::Ready);
        let mut session = vec![];
        if !matches!(
            state,
            SessionState::Paused | SessionState::Terminated | SessionState::Editing
        ) {
            session.push((super::PAUSE, t(MsgKey::BtnPause)));
            session.push((super::STOP, t(MsgKey::BtnStop)));
        }
        let mut access = vec![];
        if let Some(allowed) = SystemAccess::current() {
            if !allowed.screen_recording {
                access.push((super::ALLOW_SCREEN, t(MsgKey::TrayAllowScreen)));
            }
            if !allowed.accessibility {
                access.push((super::ALLOW_ACCESS, t(MsgKey::TrayAllowAccess)));
            }
        }
        let mut tools = vec![(0, t(MsgKey::PanelTitle)), (1, t(MsgKey::PanelOpenConsole))];
        if has_replay {
            tools.push((3, t(MsgKey::BtnReplay)));
        }
        tools.extend(super::recording_entry(panel));
        let mut groups = vec![session, access, tools, vec![(2, t(MsgKey::PanelQuit))]];
        groups.retain(|group| !group.is_empty());
        groups
    }

    impl Item {
        fn attach(
            actions: broadcast::Sender<PanelAction>,
            availability: watch::Sender<TrayAvailability>,
        ) -> Option<Self> {
            unsafe {
                let image = icon(false);
                if image.is_null() {
                    return None;
                }
                let bar = msg!(class(c"NSStatusBar"), c"systemStatusBar", Id);
                let status = msg!(bar, c"statusItemWithLength:", Id, CGFloat => NS_VARIABLE_STATUS_ITEM_LENGTH);
                if status.is_null() {
                    return None;
                }
                let item = Self {
                    status: msg!(status, c"retain", Id),
                    target: msg!(target_class(), c"new", Id),
                    menu: RefCell::new(null_mut()),
                    actions,
                    availability,
                    replay: RefCell::new(None),
                };
                let button = msg!(status, c"button", Id);
                if button.is_null() || item.target.is_null() {
                    return None;
                }
                msg!(button, c"setImage:", (), Id => image);
                msg!(button, c"setTag:", (), isize => 0);
                msg!(button, c"setTarget:", (), Id => item.target);
                msg!(button, c"setAction:", (), Id => sel_registerName(c"performAction:".as_ptr()));
                msg!(button, c"sendActionOn:", isize, usize => (1usize << 2) | (1usize << 3));
                item.menu(&QuickPanel::default(), false);
                Some(item)
            }
        }

        fn menu(&self, panel: &QuickPanel, has_replay: bool) {
            unsafe {
                let menu = msg!(class(c"NSMenu"), c"new", Id);
                if menu.is_null() {
                    return;
                }
                msg!(menu, c"autorelease", Id);
                let string = |text: &str| {
                    CString::new(text).map_or(null_mut(), |text| {
                        msg!(class(c"NSString"), c"stringWithUTF8String:", Id, *const c_char => text.as_ptr())
                    })
                };
                let status = format!("DeskDive · {}", panel.tray_tooltip());
                for (i, group) in groups(panel, has_replay).into_iter().enumerate() {
                    if i > 0 {
                        msg!(menu, c"addItem:", (), Id => msg!(class(c"NSMenuItem"), c"separatorItem", Id));
                    } else {
                        let title = string(&status);
                        if title.is_null() {
                            return;
                        }
                        // Without an action AppKit shows it dimmed.
                        msg!(menu, c"addItemWithTitle:action:keyEquivalent:", Id,
                            Id => title, Id => null_mut(), Id => string(""));
                    }
                    for (tag, label) in group {
                        let (title, key) = (string(label), string(if tag == 2 { "q" } else { "" }));
                        if title.is_null() || key.is_null() {
                            return;
                        }
                        let entry = msg!(menu, c"addItemWithTitle:action:keyEquivalent:", Id,
                            Id => title,
                            Id => sel_registerName(c"performAction:".as_ptr()),
                            Id => key);
                        msg!(entry, c"setTarget:", (), Id => self.target);
                        msg!(entry, c"setTag:", (), isize => tag);
                    }
                }
                let previous = self.menu.replace(msg!(menu, c"retain", Id));
                if !previous.is_null() {
                    msg!(previous, c"release", ());
                }
                let label = string(&status);
                if !label.is_null() {
                    let button = msg!(self.status, c"button", Id);
                    msg!(button, c"setToolTip:", (), Id => label);
                    // The icon alone tells VoiceOver nothing.
                    msg!(button, c"setAccessibilityLabel:", (), Id => label);
                }
            }
        }
    }
    impl Drop for Item {
        fn drop(&mut self) {
            self.availability
                .send_replace(TrayAvailability::Unavailable);
            unsafe {
                let button = msg!(self.status, c"button", Id);
                msg!(button, c"setTarget:", (), Id => null_mut());
                let menu = *self.menu.get_mut();
                if !menu.is_null() {
                    msg!(menu, c"release", ());
                }
                let bar = msg!(class(c"NSStatusBar"), c"systemStatusBar", Id);
                msg!(bar, c"removeStatusItem:", (), Id => self.status);
                msg!(self.status, c"release", ());
                msg!(self.target, c"release", ());
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_menu_offers_stop_only_while_it_would_change_something() {
            let tags = |state| {
                let panel = QuickPanel {
                    session_state: Some(state),
                    ..Default::default()
                };
                let groups = groups(&panel, false);
                assert_eq!(
                    groups.last().unwrap()[0].0,
                    2,
                    "quit stands alone at the end"
                );
                groups.concat().into_iter().map(|e| e.0).collect::<Vec<_>>()
            };
            assert!(tags(SessionState::Running).contains(&super::super::STOP));
            assert!(tags(SessionState::Ready).contains(&super::super::STOP));
            assert!(!tags(SessionState::Terminated).contains(&super::super::STOP));
            assert!(!tags(SessionState::Paused).contains(&super::super::PAUSE));
        }
    }
}
