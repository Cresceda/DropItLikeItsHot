//! Keeps the screen on and the PC awake while the title runs
//! (`DILIH_KEEP_AWAKE`, on unless `0`).
//!
//! A pad read through GameInput's synthetic pad, or a stand-in pad driven by
//! keys we read ourselves, is not input Windows sees: its idle timer runs on
//! during a long drive with the pad alone, and the screen goes dark or the PC
//! sleeps in the middle of play. So for as long as the [`Awake`] the front
//! end holds lives, a power request asks for the display and the system
//! (what `powercfg /requests`, run as administrator, lists under DISPLAY and
//! SYSTEM with this module's reason). Where a power request cannot be made,
//! `SetThreadExecutionState` with `ES_CONTINUOUS | ES_DISPLAY_REQUIRED |
//! ES_SYSTEM_REQUIRED` on the holding thread asks the same. Dropped (or the
//! process gone), the request goes with it.
//!
//! The title's own screen-timeout deferrals (`dilih-hle`'s `display` module)
//! hold the display only while the title asks for one (cutscenes); this one
//! is held for the whole run, and the two are requests of their own.

/// Whether the switch asks for it: on unless `0` (or `off`, `false`, `no`).
fn wanted(value: Option<&str>) -> bool {
    !matches!(value.map(str::trim), Some("0" | "off" | "false" | "no"))
}

/// The request held; let go when dropped.
#[derive(Debug)]
pub struct Awake {
    #[cfg(windows)]
    how: How,
}

#[cfg(windows)]
#[derive(Debug)]
enum How {
    /// A power request's handle.
    Request(windows_sys::Win32::Foundation::HANDLE),
    /// The holding thread's execution state.
    ThreadState,
}

// SAFETY: a kernel handle, usable from any thread; the thread state is let go wherever the guard ends
// up (a call from another thread only clears that thread's, which is harmless).
#[cfg(windows)]
unsafe impl Send for Awake {}

/// Asks Windows to keep the screen on and the PC awake until the returned
/// guard is dropped; `None` when `DILIH_KEEP_AWAKE=0` or nothing could be
/// asked (said in the log).
pub fn hold() -> Option<Awake> {
    if !wanted(std::env::var("DILIH_KEEP_AWAKE").ok().as_deref()) {
        tracing::info!("keep awake: off (DILIH_KEEP_AWAKE=0); the screen may go dark during play with a pad alone");
        return None;
    }
    #[cfg(windows)]
    {
        let awake = request().or_else(thread_state);
        match &awake {
            Some(Awake { how: How::Request(_) }) => {
                tracing::info!("keep awake: the screen stays on and the PC awake while the game runs (a power request; DILIH_KEEP_AWAKE=0: not)")
            }
            Some(Awake { how: How::ThreadState }) => tracing::info!(
                "keep awake: the screen stays on and the PC awake while the game runs (SetThreadExecutionState; DILIH_KEEP_AWAKE=0: not)"
            ),
            None => tracing::warn!("keep awake: Windows took neither a power request nor an execution state; the screen may go dark"),
        }
        awake
    }
    #[cfg(not(windows))]
    None
}

/// A power request for the display and the system.
#[cfg(windows)]
fn request() -> Option<Awake> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Power::{PowerCreateRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired, PowerSetRequest};
    use windows_sys::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};
    let mut reason: Vec<u16> =
        "DILIH: the game is running (pad input through GameInput does not reset the idle timer)".encode_utf16().chain([0]).collect();
    let context = REASON_CONTEXT {
        // (POWER_REQUEST_CONTEXT_VERSION)
        Version: 0,
        Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
        Reason: REASON_CONTEXT_0 { SimpleReasonString: reason.as_mut_ptr() },
    };
    // SAFETY: a filled structure whose string lives through the call (the system copies it).
    let handle = unsafe { PowerCreateRequest(&context) };
    if handle.is_null() || handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: our own request's handle.
    let set = unsafe {
        PowerSetRequest(handle, PowerRequestDisplayRequired) != 0 && PowerSetRequest(handle, PowerRequestSystemRequired) != 0
    };
    if !set {
        // SAFETY: as above; nothing else holds it.
        unsafe { CloseHandle(handle) };
        return None;
    }
    Some(Awake { how: How::Request(handle) })
}

/// The holding thread's execution state, where no power request was made.
#[cfg(windows)]
fn thread_state() -> Option<Awake> {
    use windows_sys::Win32::System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
    // SAFETY: a plain call; 0 says it failed.
    let before = unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED) };
    (before != 0).then_some(Awake { how: How::ThreadState })
}

#[cfg(windows)]
impl Drop for Awake {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Power::{
            ES_CONTINUOUS, PowerClearRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired, SetThreadExecutionState,
        };
        // SAFETY: our own request's handle, closed once; a plain call otherwise.
        unsafe {
            match self.how {
                How::Request(handle) => {
                    PowerClearRequest(handle, PowerRequestDisplayRequired);
                    PowerClearRequest(handle, PowerRequestSystemRequired);
                    CloseHandle(handle);
                }
                How::ThreadState => {
                    SetThreadExecutionState(ES_CONTINUOUS);
                }
            }
        }
        tracing::info!("keep awake: let go");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_unless_turned_off() {
        assert!(wanted(None));
        assert!(wanted(Some("1")));
        assert!(wanted(Some("")));
        for off in ["0", " 0", "off", "false", "no"] {
            assert!(!wanted(Some(off)), "{off:?}");
        }
    }

    /// A request is made and let go (Windows takes it from any process, no rights needed).
    #[cfg(windows)]
    #[test]
    fn a_request_is_made_and_let_go() {
        let awake = request().or_else(thread_state);
        assert!(awake.is_some());
        drop(awake);
    }
}
