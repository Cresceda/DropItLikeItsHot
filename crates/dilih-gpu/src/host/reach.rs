//! How the picture reaches the screen: straight from our swap chain, or through the desktop's
//! compositor. Two lines at info, in every build.
//!
//! A flip swap chain whose window covers the whole monitor at the monitor's size can be shown
//! by the system directly. Any other window (one with a caption, or smaller than the screen)
//! is drawn by the compositor, on the same card. Measured on the development PC (2560x1440 at
//! 164 Hz): with the monitor on the compositor held 9 to 12 % of the card and our passes of
//! 100 us and more were 5 to 6 ms a frame longer than with the monitor asleep (runs AO177 to
//! AO202); a window without borders (`DILIH_DISPLAY=borderless`, `crate::display`) did not
//! change that there (AO211), so what keeps the compositor busy matters more than the window.
//!
//! The first line is said when the swap chain is made, from the window's and the screen's
//! sizes. The second once, some hundred presents in, from what the system itself says
//! (`IDXGISwapChainMedia::GetFrameStatisticsMedia`), where it answers for this swap chain.
//!
//! The first line also names the programs running that copy the screen for a viewer elsewhere
//! or a recording ([`WATCHERS`]). While one of them has a viewer, every frame is composed and
//! copied on this card whatever the window: card times of such a run are not those of a run
//! nobody watched. Running is all that is known here, not whether a viewer is connected.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dxgi::{
    DXGI_FRAME_PRESENTATION_MODE, DXGI_FRAME_PRESENTATION_MODE_COMPOSED, DXGI_FRAME_PRESENTATION_MODE_COMPOSITION_FAILURE,
    DXGI_FRAME_PRESENTATION_MODE_NONE, DXGI_FRAME_PRESENTATION_MODE_OVERLAY, DXGI_FRAME_STATISTICS_MEDIA, IDXGISwapChain3,
    IDXGISwapChainMedia,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
use windows::core::Interface;

/// The title frame at which the system is asked once ([`asked`]): the world is not drawn yet,
/// the window is.
const ASK_AT: u64 = 600;

/// Whether a window whose inside is `inside` can be shown without the compositor: it is as
/// large as the `screen` and so is the `picture`. Pure, for testing.
fn direct(inside: (i32, i32), screen: (i32, i32), picture: (u32, u32)) -> bool {
    inside == screen && (picture.0 as i32, picture.1 as i32) == screen
}

/// Programs that copy the screen (remote desktops, streamers, recorders), by the start of
/// their file's name in lower case.
const WATCHERS: [&str; 10] =
    ["rustdesk", "parsec", "sunshine", "anydesk", "teamviewer", "obs64", "obs32", "moonlight", "vncserver", "steamstreaming"];

/// Whether a process's file name is one of [`WATCHERS`]. Pure, for testing.
fn watches(file: &str) -> bool {
    let file = file.to_ascii_lowercase();
    WATCHERS.iter().any(|w| file.starts_with(w))
}

/// The [`WATCHERS`] running now, each named once.
fn watchers() -> Vec<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    let mut found = Vec::new();
    // SAFETY: a snapshot of the process list, walked with an entry of the stated size and closed.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return found;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let file = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if watches(&file) && !found.contains(&file) {
                found.push(file);
            }
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    found
}

/// Says, as the swap chain is made, whether its window can be shown directly.
pub(super) fn made(hwnd: HWND, width: u32, height: u32) {
    let mut rect = RECT::default();
    // SAFETY: plain queries of our own window and of the main monitor.
    let (inside, screen) = unsafe {
        let _ = GetClientRect(hwnd, &mut rect);
        ((rect.right - rect.left, rect.bottom - rect.top), (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)))
    };
    let how = if direct(inside, screen, (width, height)) {
        "the window covers the screen at its size: the system can show it directly while nothing is drawn over it and nothing copies the screen"
    } else {
        "the window does not cover the screen at its size: every frame is drawn once more by the desktop's compositor, on this card"
    };
    let watchers = watchers();
    let watched = if watchers.is_empty() {
        "no program that copies the screen for a viewer or a recording is running".to_string()
    } else {
        format!(
            "running and able to copy the screen: {} (with a viewer connected every frame is composed and copied on this card,              whatever the window: card times are then not comparable)",
            watchers.join(", ")
        )
    };
    tracing::info!(
        "how the picture reaches the screen: a {width}x{height} picture in a window {}x{} inside on a {}x{} screen; {how}; {watched}",
        inside.0,
        inside.1,
        screen.0,
        screen.1
    );
}

/// What the system's word for a presentation mode means. Pure, for testing.
fn named(mode: DXGI_FRAME_PRESENTATION_MODE) -> &'static str {
    match mode {
        DXGI_FRAME_PRESENTATION_MODE_COMPOSED => "drawn by the desktop's compositor",
        DXGI_FRAME_PRESENTATION_MODE_OVERLAY => "shown on a plane of its own (no compositor)",
        DXGI_FRAME_PRESENTATION_MODE_NONE => "shown directly (no compositor)",
        DXGI_FRAME_PRESENTATION_MODE_COMPOSITION_FAILURE => "the compositor failed to show it",
        _ => "a mode not known here",
    }
}

/// At title frame [`ASK_AT`], once: what the system says of the last present shown.
pub(super) fn asked(chain: &IDXGISwapChain3, frame: u64) {
    if frame != ASK_AT {
        return;
    }
    let mut stats = DXGI_FRAME_STATISTICS_MEDIA::default();
    // SAFETY: a plain query of our own live swap chain, under the presenter's lock.
    let said = chain.cast::<IDXGISwapChainMedia>().and_then(|media| unsafe { media.GetFrameStatisticsMedia(&mut stats) });
    match said {
        Ok(()) => tracing::info!("how the picture reaches the screen, as the system says at frame {frame}: {}", named(stats.CompositionMode)),
        Err(e) => tracing::info!(
            "how the picture reaches the screen: the system does not say for this swap chain ({:#010x}); the line of the window's size stands",
            e.code().0 as u32
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_window_of_the_screens_size_is_direct() {
        assert!(direct((2560, 1440), (2560, 1440), (2560, 1440)));
        // The window with a caption on the development PC.
        assert!(!direct((2458, 1353), (2560, 1440), (2560, 1440)));
        // Borderless, but a picture the system must stretch.
        assert!(!direct((2560, 1440), (2560, 1440), (3840, 2160)));
    }

    #[test]
    fn screen_copiers_are_known_by_name() {
        for file in ["RustDesk.exe", "rustdesk.exe", "parsecd.exe", "sunshine.exe", "obs64.exe"] {
            assert!(watches(file), "{file}");
        }
        for file in ["dilih.exe", "chrome.exe", "dwm.exe", "explorer.exe"] {
            assert!(!watches(file), "{file}");
        }
        // This very list: whatever runs here, each name once.
        let found = watchers();
        assert!(found.iter().all(|f| watches(f)));
    }

    #[test]
    fn the_modes_have_their_names() {
        assert!(named(DXGI_FRAME_PRESENTATION_MODE_COMPOSED).contains("compositor"));
        assert!(named(DXGI_FRAME_PRESENTATION_MODE_NONE).contains("directly"));
        assert_ne!(named(DXGI_FRAME_PRESENTATION_MODE_OVERLAY), named(DXGI_FRAME_PRESENTATION_MODE_COMPOSED));
    }
}
