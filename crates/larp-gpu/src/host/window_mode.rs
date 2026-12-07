//! Alt+Enter and the display mode: the window the picture is shown in
//! switches between how it was and a borderless window over its monitor.
//! The layer never uses DXGI's exclusive full screen (the swap chain's
//! factory is told `DXGI_MWA_NO_ALT_ENTER`), and the swap chain is not
//! touched by a switch: its buffers keep the title's size and stretch to the
//! window, so neither its buffers nor its HDR colour space are sent again.
//!
//! A switch is asked for in one of two ways ([`Ask`]): Alt+Enter toggles,
//! and the start's request (`LARP_DISPLAY_MODE`, or the launcher's posted
//! Alt+Enter with [`SET_BORDERLESS`]) only makes the window borderless,
//! doing nothing where it already is. A toggle within [`SETTLE`] of the last
//! switch is dropped, so a doubled key or the launcher's Alt+Enter landing
//! just after the player's cannot flip the window back and forth.

use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::*;

/// A bit of a key message's flags no keyboard sets (25 to 28 are
/// reserved): on a posted Alt+Enter it asks for a borderless window, not a
/// toggle. Older builds ignore it and toggle, as before.
const SET_BORDERLESS: isize = 1 << 25;

/// How long after a switch another toggle is dropped.
const SETTLE: Duration = Duration::from_secs(1);

/// What a message asks of the window.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ask {
    /// Alt+Enter: the other mode.
    Toggle,
    /// The start's request: borderless, if it is not already.
    Borderless,
}

/// What is done for an [`Ask`].
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    ToBorderless,
    ToWindowed,
    Nothing,
}

/// The switch for `ask`, with the window `borderless` now and its last
/// switch at `last`.
fn step(ask: Ask, borderless: bool, last: Option<Instant>, now: Instant) -> Step {
    match ask {
        Ask::Borderless if borderless => Step::Nothing,
        Ask::Borderless => Step::ToBorderless,
        Ask::Toggle if last.is_some_and(|t| now.saturating_duration_since(t) < SETTLE) => {
            Step::Nothing
        }
        Ask::Toggle if borderless => Step::ToWindowed,
        Ask::Toggle => Step::ToBorderless,
    }
}

/// Whether `LARP_DISPLAY_MODE` asks for a borderless window at start
/// (gamingwithhomie/larp 6ad6d8778 and bd01a134e, there also `fullscreen`:
/// exclusive full screen shows nothing with this flip-model swap chain, so it
/// is taken as borderless here).
pub(super) fn start_borderless() -> bool {
    let mode = std::env::var("LARP_DISPLAY_MODE")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    matches!(
        mode.as_str(),
        "borderless"
            | "borderless-fullscreen"
            | "borderless_fullscreen"
            | "fullscreen"
            | "exclusive"
    )
}

/// The start's request for a borderless window, posted so that the
/// window's own thread switches it.
pub(super) fn post_borderless(hwnd: HWND) {
    // SAFETY: a plain post to a window.
    let _ = unsafe {
        PostMessageW(
            Some(hwnd),
            WM_SYSKEYDOWN,
            windows::Win32::Foundation::WPARAM(0x0D),
            windows::Win32::Foundation::LPARAM((1 << 29) | SET_BORDERLESS),
        )
    };
}

/// For the procedure of a window (the title's, through `larp-hle`, or
/// ours), before anything else sees `message`: true if it is Alt+Enter in
/// the window the picture is shown in, which then goes no further. The key
/// switches that window ([`step`]).
pub fn alt_enter(hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> bool {
    // Alt held: bit 29 of the key's flags.
    const ALT: isize = 1 << 29;
    // The key was already down: a repeat.
    const REPEAT: isize = 1 << 30;
    const VK_RETURN: usize = 0x0D;
    let enter = match message {
        WM_SYSKEYDOWN => wparam == VK_RETURN,
        // The character the key makes, which the default procedure would
        // turn into the window menu's key.
        WM_SYSCHAR => wparam == usize::from(b'\r'),
        _ => false,
    };
    if !enter || lparam & ALT == 0 || hwnd as usize != super::SHOWN_IN.load(Ordering::Acquire) {
        return false;
    }
    if message == WM_SYSKEYDOWN && lparam & REPEAT == 0 {
        let ask = if lparam & SET_BORDERLESS != 0 {
            Ask::Borderless
        } else {
            Ask::Toggle
        };
        switch(HWND(hwnd), ask);
    }
    true
}

/// How a window was before it was made to cover its monitor.
struct Windowed {
    hwnd: usize,
    style: isize,
    ex_style: isize,
    placement: WINDOWPLACEMENT,
}

// SAFETY: a window's handle as a number and plain values.
unsafe impl Send for Windowed {}

/// The window as it was while it is borderless, and the time of the last switch.
static STATE: Mutex<(Option<Windowed>, Option<Instant>)> = Mutex::new((None, None));

/// Whether the window the picture is shown in covers its monitor now: its
/// caption is not seen then, and is not set ([`super::meter`]).
pub(super) fn borderless() -> bool {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).0.is_some()
}

/// Does what `ask` asks of `hwnd`. On the window's thread.
fn switch(hwnd: HWND, ask: Ask) {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    let now = Instant::now();
    // Not held while the window is moved: that sends it messages.
    let was = {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let ours = state.0.as_ref().is_some_and(|w| w.hwnd == hwnd.0 as usize);
        match step(ask, ours, state.1, now) {
            Step::Nothing => {
                tracing::debug!(
                    ?ask,
                    borderless = ours,
                    "Alt+Enter: nothing to switch (already so, or just switched)"
                );
                return;
            }
            Step::ToWindowed => state.0.take(),
            Step::ToBorderless => None,
        }
    };
    // SAFETY: our caller's window, on its own thread; plain calls on it.
    unsafe {
        if let Some(was) = was {
            SetWindowLongPtrW(hwnd, GWL_STYLE, was.style);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, was.ex_style);
            let _ = SetWindowPlacement(hwnd, &was.placement);
            // The frame put back is drawn.
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
            );
            STATE.lock().unwrap_or_else(|e| e.into_inner()).1 = Some(now);
            tracing::info!("Alt+Enter: the window is back as it was");
            return;
        }
        let mut placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetWindowPlacement(hwnd, &mut placement).is_err()
            || !GetMonitorInfoW(
                MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            )
            .as_bool()
        {
            tracing::warn!(
                "Alt+Enter: the window's place or its monitor is not known; the window stays as it is"
            );
            return;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let frame = WS_OVERLAPPEDWINDOW.0 as isize;
        let edges = (WS_EX_DLGMODALFRAME | WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE | WS_EX_STATICEDGE).0
            as isize;
        SetWindowLongPtrW(hwnd, GWL_STYLE, style & !frame);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style & !edges);
        let m = monitor.rcMonitor;
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            m.left,
            m.top,
            m.right - m.left,
            m.bottom - m.top,
            SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
        );
        *STATE.lock().unwrap_or_else(|e| e.into_inner()) = (
            Some(Windowed {
                hwnd: hwnd.0 as usize,
                style,
                ex_style,
                placement,
            }),
            Some(now),
        );
        tracing::info!(
            left = m.left,
            top = m.top,
            width = m.right - m.left,
            height = m.bottom - m.top,
            ?ask,
            "Alt+Enter: the window covers its monitor, without a frame"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alt_enter_toggles_but_not_twice_within_a_second() {
        let t0 = Instant::now();
        assert_eq!(step(Ask::Toggle, false, None, t0), Step::ToBorderless);
        assert_eq!(step(Ask::Toggle, true, None, t0), Step::ToWindowed);
        let soon = t0 + Duration::from_millis(400);
        assert_eq!(step(Ask::Toggle, true, Some(t0), soon), Step::Nothing);
        assert_eq!(step(Ask::Toggle, false, Some(t0), soon), Step::Nothing);
        let later = t0 + Duration::from_millis(1100);
        assert_eq!(step(Ask::Toggle, true, Some(t0), later), Step::ToWindowed);
    }

    #[test]
    fn the_start_request_only_makes_it_borderless() {
        let t0 = Instant::now();
        assert_eq!(step(Ask::Borderless, false, None, t0), Step::ToBorderless);
        // Already borderless (LARP_DISPLAY_MODE and the launcher both asked): stays.
        assert_eq!(
            step(Ask::Borderless, true, Some(t0), t0 + Duration::from_secs(3)),
            Step::Nothing
        );
        // Not held back by a recent switch: a windowed window is made borderless.
        assert_eq!(
            step(Ask::Borderless, false, Some(t0), t0),
            Step::ToBorderless
        );
    }

    #[test]
    fn the_marker_bit_is_not_a_keyboard_flag() {
        // Repeat count 0-15, scan code 16-23, extended 24, context 29, previous 30, transition 31.
        let keyboard: isize = 0xFFFF | (0xFF << 16) | (1 << 24) | (1 << 29) | (1 << 30) | (1 << 31);
        assert_eq!(keyboard & SET_BORDERLESS, 0);
    }
}
