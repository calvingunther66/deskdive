//! Apple's on-device transcriber (macOS 26 and later). Audio never leaves the
//! Mac, and the system owns the model.

use tokio::sync::mpsc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppleSpeechEvent {
    /// The current guess for speech since the last `Final`.
    Partial(String),
    Final(String),
    Ready,
    /// The system is fetching the model for a language it does not have yet.
    Downloading,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicrophoneAccess {
    /// macOS asks when the microphone is first opened, and sends zeros meanwhile.
    Undetermined,
    Denied,
    Granted,
}

#[cfg(apple_speech)]
mod bridge {
    use super::{AppleSpeechEvent as Event, MicrophoneAccess, mpsc};
    use std::ffi::{CStr, CString, c_char, c_void};

    type Sender = mpsc::UnboundedSender<Event>;

    // Implemented in apple.swift.
    unsafe extern "C" {
        fn dd_speech_open(
            locale: *const c_char,
            hints: *const c_char,
            context: *mut c_void,
            callback: unsafe extern "C" fn(*mut c_void, i32, *const c_char),
        ) -> *mut c_void;
        fn dd_speech_push(handle: *mut c_void, samples: *const i16, count: isize);
        fn dd_speech_flush(handle: *mut c_void);
        fn dd_speech_close(handle: *mut c_void);
        fn dd_microphone_access() -> i32;
        fn dd_microphone_name(
            context: *mut c_void,
            receive: unsafe extern "C" fn(*mut c_void, i32, *const c_char),
        );
    }

    pub fn microphone_access() -> MicrophoneAccess {
        match unsafe { dd_microphone_access() } {
            0 => MicrophoneAccess::Undetermined,
            3 => MicrophoneAccess::Granted,
            _ => MicrophoneAccess::Denied,
        }
    }

    pub fn microphone_name() -> Option<String> {
        unsafe extern "C" fn store(context: *mut c_void, _: i32, name: *const c_char) {
            let name = unsafe { CStr::from_ptr(name) };
            unsafe { *context.cast::<Option<String>>() = Some(name.to_string_lossy().into_owned()) }
        }
        let mut name: Option<String> = None;
        unsafe { dd_microphone_name((&raw mut name).cast(), store) };
        name
    }

    unsafe extern "C" fn receive(context: *mut c_void, kind: i32, text: *const c_char) {
        let text = || {
            unsafe { CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned()
        };
        let event = match kind {
            0 => Event::Partial(text()),
            1 => Event::Final(text()),
            2 => Event::Ready,
            3 => Event::Downloading,
            _ => Event::Failed(text()),
        };
        let _ = unsafe { &*context.cast::<Sender>() }.send(event);
    }

    pub struct AppleSpeech {
        handle: *mut c_void,
        sender: *mut Sender,
    }

    // The Swift session only touches its handle through thread-safe queues.
    unsafe impl Send for AppleSpeech {}

    impl AppleSpeech {
        /// `hints` are names the recognizer should expect. `None` before macOS 26.
        pub fn open(
            locale: &str,
            hints: &[&str],
        ) -> Option<(Self, mpsc::UnboundedReceiver<Event>)> {
            let locale = CString::new(locale).ok()?;
            let hints = CString::new(hints.join("\n")).ok()?;
            let (tx, rx) = mpsc::unbounded_channel();
            let sender = Box::into_raw(Box::new(tx));
            let handle =
                unsafe { dd_speech_open(locale.as_ptr(), hints.as_ptr(), sender.cast(), receive) };
            if handle.is_null() {
                drop(unsafe { Box::from_raw(sender) });
                return None;
            }
            Some((Self { handle, sender }, rx))
        }

        /// 16 kHz mono. Copies and returns without waiting for the recognizer.
        pub fn push(&self, pcm: &[i16]) {
            unsafe { dd_speech_push(self.handle, pcm.as_ptr(), pcm.len() as isize) }
        }

        /// Finish what was said so far instead of waiting for more context.
        pub fn flush(&self) {
            unsafe { dd_speech_flush(self.handle) }
        }
    }

    impl Drop for AppleSpeech {
        fn drop(&mut self) {
            unsafe {
                // No callback can use the sender once this returns.
                dd_speech_close(self.handle);
                drop(Box::from_raw(self.sender));
            }
        }
    }
}

/// Built with an SDK older than macOS 26.
#[cfg(not(apple_speech))]
mod bridge {
    use super::{AppleSpeechEvent as Event, MicrophoneAccess, mpsc};

    pub fn microphone_access() -> MicrophoneAccess {
        MicrophoneAccess::Undetermined
    }
    pub fn microphone_name() -> Option<String> {
        None
    }

    pub struct AppleSpeech;

    impl AppleSpeech {
        pub fn open(_: &str, _: &[&str]) -> Option<(Self, mpsc::UnboundedReceiver<Event>)> {
            None
        }
        pub fn push(&self, _: &[i16]) {}
        pub fn flush(&self) {}
    }
}

pub use bridge::{AppleSpeech, microphone_access, microphone_name};
