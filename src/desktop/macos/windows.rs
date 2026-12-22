//! Exact window listing and activation for `focus_window`.
use super::objc::Pool;
use super::screen::{NormalWindow, active_window, normal_windows};
use super::*;
use std::time::Duration;

const SETTLE_TIMEOUT: Duration = Duration::from_millis(500);
const SETTLE_POLL: Duration = Duration::from_millis(10);

unsafe extern "C" {
    static kCFBooleanTrue: CFRef;
    fn CGRectEqualToRect(a: CGRect, b: CGRect) -> bool;
    fn CFRetain(value: CFRef) -> CFRef;
    fn CFArrayGetTypeID() -> usize;
    fn CFArrayGetCount(array: CFRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFRef, index: isize) -> CFRef;
    fn AXUIElementCreateApplication(pid: i32) -> CFRef;
    fn AXUIElementSetAttributeValue(element: CFRef, key: CFRef, value: CFRef) -> i32;
    fn AXUIElementPerformAction(element: CFRef, action: CFRef) -> i32;
}

fn on_screen() -> Result<Vec<NormalWindow>, DesktopError> {
    let _pool = Pool::new();
    let own = std::process::id() as i32;
    Ok(normal_windows()
        .ok_or_else(|| DesktopError::Backend("CGWindowListCopyWindowInfo".into()))?
        .filter(|window| window.pid != own)
        .collect())
}

fn list() -> Result<Vec<FocusCandidate>, DesktopError> {
    Ok(on_screen()?
        .into_iter()
        .map(|window| FocusCandidate {
            id: window.id.to_string(),
            title: window.title.unwrap_or_default(),
            app: window.app,
            class: None,
        })
        .collect())
}

/// Accessibility has no public window number. Match the Quartz frame, then the
/// title, and refuse to guess between windows that share both.
fn accessible_window(app: &OwnedCF, target: &NormalWindow) -> Option<OwnedCF> {
    let frame = target.frame?;
    let array = app.attribute(c"AXWindows").ok()??;
    if unsafe { CFGetTypeID(array.0) != CFArrayGetTypeID() } {
        return None;
    }
    let count = unsafe { CFArrayGetCount(array.0) };
    let mut matches: Vec<OwnedCF> = (0..count)
        .filter_map(|index| {
            let window = unsafe { CFArrayGetValueAtIndex(array.0, index) };
            if window.is_null() {
                return None;
            }
            OwnedCF(unsafe { CFRetain(window) }).element().ok()
        })
        .filter(|window| {
            window
                .frame()
                .is_ok_and(|rect| unsafe { CGRectEqualToRect(rect, frame) })
        })
        .collect();
    if matches.len() > 1 {
        matches.retain(|window| window.string(c"AXTitle").ok().flatten() == target.title);
    }
    (matches.len() == 1).then(|| matches.remove(0))
}

fn activate(id: u32, cancelled: impl Fn() -> bool) -> Result<bool, DesktopError> {
    let failed = |reason: &str| DesktopError::Backend(format!("focus_window failed: {reason}"));
    check_access()?;
    let target = on_screen()?
        .into_iter()
        .find(|window| window.id == id)
        .ok_or_else(|| failed(&format!("window {id} is no longer on screen")))?;
    let app = unsafe { AXUIElementCreateApplication(target.pid) };
    if app.is_null() {
        return Err(failed("AXUIElementCreateApplication"));
    }
    let window = OwnedCF(app)
        .element()
        .ok()
        .and_then(|app| Some((accessible_window(&app, &target)?, app)));
    let Some((window, app)) = window else {
        return Err(failed(&format!(
            "Accessibility cannot identify window {id}"
        )));
    };
    if cancelled() {
        return Err(DesktopError::Cancelled);
    }
    // Busy applications can time out after accepting a request. The caller
    // compares the resulting foreground window ID, so don't trust these codes.
    window.set_true(c"AXMain");
    window.perform(c"AXRaise");
    app.set_true(c"AXFrontmost");

    let expected = id.to_string();
    let deadline = std::time::Instant::now() + SETTLE_TIMEOUT;
    while active_window(&[]).is_none_or(|window| window.id != expected)
        && std::time::Instant::now() < deadline
    {
        if cancelled() {
            return Err(DesktopError::Cancelled);
        }
        std::thread::sleep(SETTLE_POLL);
    }
    Ok(true)
}

impl OwnedCF {
    fn key(name: &CStr) -> Option<Self> {
        let key = unsafe { CFStringCreateWithCString(std::ptr::null(), name.as_ptr(), UTF8) };
        (!key.is_null()).then(|| Self(key))
    }

    fn set_true(&self, name: &CStr) {
        if let Some(key) = Self::key(name) {
            unsafe { AXUIElementSetAttributeValue(self.0, key.0, kCFBooleanTrue) };
        }
    }

    fn perform(&self, name: &CStr) {
        if let Some(action) = Self::key(name) {
            unsafe { AXUIElementPerformAction(self.0, action.0) };
        }
    }
}

pub(super) async fn list_windows() -> Result<Option<Vec<FocusCandidate>>, DesktopError> {
    tokio::task::spawn_blocking(list)
        .await
        .map_err(|error| DesktopError::Backend(error.to_string()))?
        .map(Some)
}

pub(super) async fn focus_window_by_id(id: &str) -> Result<bool, DesktopError> {
    let id = id
        .trim()
        .parse()
        .map_err(|_| DesktopError::InvalidInput(format!("Invalid macOS window ID: {id}")))?;
    // Dropping this future closes the channel, so a cancelled request that is
    // still queued never raises a window.
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let result = activate(id, || tx.is_closed());
        let _ = tx.send(result);
    });
    rx.await
        .map_err(|error| DesktopError::Backend(error.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn malformed_window_ids_are_rejected_before_any_accessibility_call() {
        for id in ["", "0x10", "-1", "Safari", "4294967296"] {
            assert!(
                matches!(
                    focus_window_by_id(id).await,
                    Err(DesktopError::InvalidInput(_))
                ),
                "{id}"
            );
        }
    }
}
