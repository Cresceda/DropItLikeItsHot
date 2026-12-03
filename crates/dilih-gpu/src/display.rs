//! How the picture's window is made (`DILIH_DISPLAY`; a window with a caption, as before,
//! unless set).
//!
//! The title makes a window as big as its picture, with a caption and borders (the runtime's
//! `CreateWindowEx`, `dilih-hle`'s `lifecycle`). On a monitor of that very size (a 2560x1440
//! picture on a 2560x1440 screen) it does not fit the work area and is made smaller, keeping
//! its proportions: 2458x1353 inside on the development PC, in every run. The swap chain
//! stretches the picture into that, so every pixel is resampled and the picture is 4 to 6 %
//! smaller than it was drawn: softer than anything the title's own passes do to it, and for
//! nothing.
//!
//! `DILIH_DISPLAY=borderless` (or `fullscreen`): a window without caption or borders over the
//! whole of the main monitor. A picture of the monitor's size is then shown pixel for pixel;
//! one of another size is stretched over the whole screen, as a full-screen game is. Alt+Tab
//! and the taskbar work as with any window (it is no exclusive full screen). The window keeps
//! its text (the caption the scripts read) though none is drawn.
//!
//! Both windows: the title's own (its top-level window of a picture's size, made without
//! caption and borders and placed over the monitor instead of fitted to the work area), and
//! the one the layer makes when the title made none.

use std::sync::OnceLock;

use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN, SetProcessDPIAware};

/// Whether `DILIH_DISPLAY`'s text asks for a window without borders over the monitor. Pure,
/// for testing.
pub fn asks_borderless(text: Option<&str>) -> bool {
    text.map(|t| t.trim().to_ascii_lowercase()).is_some_and(|t| t == "borderless" || t == "fullscreen")
}

/// The place and size (x, y, width, height) of a window over the whole main monitor, if
/// `DILIH_DISPLAY` asks for one (said once); `None`: a window with a caption, as before.
pub fn borderless() -> Option<[i32; 4]> {
    static ASKED: OnceLock<bool> = OnceLock::new();
    if !*ASKED.get_or_init(|| asks_borderless(std::env::var("DILIH_DISPLAY").ok().as_deref())) {
        return None;
    }
    // SAFETY: plain calls. The monitor's size in its own pixels: without this a process on a
    // scaled desktop is told a smaller screen and its window is stretched by the system.
    let (width, height) = unsafe {
        let _ = SetProcessDPIAware();
        (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
    };
    if width <= 0 || height <= 0 {
        tracing::warn!(width, height, "DILIH_DISPLAY=borderless: the monitor's size is not known; a window as before");
        return None;
    }
    tracing::info!(width, height, "DILIH_DISPLAY=borderless: the picture's window has no borders and covers the main monitor");
    Some([0, 0, width, height])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_reads() {
        for on in ["borderless", " Borderless ", "fullscreen", "FULLSCREEN"] {
            assert!(asks_borderless(Some(on)), "{on:?}");
        }
        for off in ["", "0", "1", "window", "windowed", "exclusive"] {
            assert!(!asks_borderless(Some(off)), "{off:?}");
        }
        assert!(!asks_borderless(None));
    }
}
