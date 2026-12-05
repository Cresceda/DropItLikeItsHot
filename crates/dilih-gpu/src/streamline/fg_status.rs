//! What DLSS Frame Generation did, every five seconds, and the system
//! settings it depends on.
//!
//! - The line "frame generation: base fps X, presented fps Y, generated per
//!   present Z, status ..." ([`line`]): the presents of the title's frames,
//!   the frames shown with the generated ones (`slDLSSGGetState`'s
//!   `numFramesActuallyPresented`, summed over the presents), what frame
//!   generation reports, its estimate of the card's memory, and a guess at
//!   why no generated frame was shown when none was.
//! - Hardware-accelerated GPU scheduling ([`hags`]), which frame generation
//!   needs: read from the registry once, a warning when it is off.
//! - Whether the swap chain's window is in front ([`window_focused`]):
//!   frame generation shows no generated frame for a window without focus
//!   ("DLSS-G disabled: window not focused", `sl.dlss_g`).
//! - Streamline's own lines about frame generation's state ([`fg_message`]),
//!   which it logs at its info level: passed on at ours, at most one of a
//!   kind every five seconds.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// How often the line is written.
pub(crate) const PERIOD: Duration = Duration::from_secs(5);

/// Windows' hardware-accelerated GPU scheduling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hags {
    On,
    Off,
    Unknown,
}

impl Hags {
    fn name(self) -> &'static str {
        match self {
            Hags::On => "on",
            Hags::Off => "OFF",
            Hags::Unknown => "not known",
        }
    }
}

/// `HwSchMode` under `HKLM\SYSTEM\CurrentControlSet\Control\GraphicsDrivers`:
/// 2 on, 1 off; anything else (or none) is not known.
pub(crate) fn hags_from(value: Option<u32>) -> Hags {
    match value {
        Some(2) => Hags::On,
        Some(1) => Hags::Off,
        _ => Hags::Unknown,
    }
}

/// The scheduling setting, read once (it takes a restart of Windows to change).
pub(crate) fn hags() -> Hags {
    static READ: std::sync::OnceLock<Hags> = std::sync::OnceLock::new();
    *READ.get_or_init(|| hags_from(read_hw_sch_mode()))
}

fn read_hw_sch_mode() -> Option<u32> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
    let key: Vec<u16> = "SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers\0".encode_utf16().collect();
    let name: Vec<u16> = "HwSchMode\0".encode_utf16().collect();
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: NUL-terminated names and a DWORD-sized answer into locals.
    let code = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    (code == 0).then_some(value)
}

/// With frame generation asked for: a warning when the scheduling is off.
pub(crate) fn warn_if_hags_off() {
    match hags() {
        Hags::Off => tracing::warn!(
            "frame generation: hardware-accelerated GPU scheduling is OFF in Windows; DLSS Frame Generation needs it \
             (Settings > System > Display > Graphics > Change default graphics settings > Hardware-accelerated GPU \
             scheduling: On, then restart Windows)"
        ),
        Hags::Unknown => tracing::info!(
            "frame generation: hardware-accelerated GPU scheduling not readable from the registry (HwSchMode); DLSS Frame \
             Generation needs it on"
        ),
        Hags::On => tracing::info!("frame generation: hardware-accelerated GPU scheduling is on"),
    }
}

/// The window the swap chain presents to (0: none yet).
static WINDOW: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn set_window(hwnd: usize) {
    WINDOW.store(hwnd, Relaxed);
}

/// Whether the swap chain's window (or a window of its own family) is the
/// one in front; `None` before the swap chain is made.
pub(crate) fn window_focused() -> Option<bool> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetForegroundWindow};
    let ours = WINDOW.load(Relaxed);
    if ours == 0 {
        return None;
    }
    // SAFETY: plain window queries; a stale handle only answers null.
    let (front, root_front, root_ours) = unsafe {
        let front = GetForegroundWindow();
        (front as usize, GetAncestor(front, GA_ROOT) as usize, GetAncestor(ours as _, GA_ROOT) as usize)
    };
    Some(same_window(ours, front, root_ours, root_front))
}

/// Ours is in front: the same window, or the same top-level window.
fn same_window(ours: usize, front: usize, root_ours: usize, root_front: usize) -> bool {
    front != 0 && (front == ours || (root_front != 0 && root_front == root_ours))
}

/// What five seconds of presents counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Period {
    /// Presents with frame generation on, and off.
    pub on: u64,
    pub off: u64,
    /// Frames shown at the presents with it on (`numFramesActuallyPresented`).
    pub shown: u64,
    /// Presents with the window's focus known, and with it in front.
    pub focus_known: u64,
    pub focused: u64,
    /// Reflex sleeps and the microseconds they took.
    pub sleeps: u64,
    pub slept_us: u64,
}

/// What frame generation said and was asked, for the line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Said {
    /// `DLSSGState::status`.
    pub status: u32,
    /// `DLSSGState::estimatedVRAMUsageInBytes` (`None` when not asked or 0).
    pub vram: Option<u64>,
    /// Frames generated for each rendered one, asked, and the most it can.
    pub asked: u32,
    pub most: u32,
    /// The swap chain lets presents tear (vsync off without waiting).
    pub tearing: bool,
    pub hags: Hags,
    /// The upscaler whose inputs frame generation is given ([`fed_by`]).
    pub fed_by: &'static str,
}

/// Which upscaler hands frame generation its depth, motion vectors and
/// camera: both DLSS kinds note the same inputs at the same place.
pub(crate) fn fed_by(dlss: bool, rr: bool) -> &'static str {
    match (dlss, rr) {
        (true, true) => "DLSS Ray Reconstruction",
        (true, false) => "DLSS Super Resolution",
        (false, _) => "the title's FidelityFX (DLSS off)",
    }
}

/// `DLSSGStatus` in words: "ok", or its failure bits.
pub(crate) fn status_text(status: u32) -> String {
    const BITS: [(u32, &str); 6] = [
        (1, "output too small"),
        (2, "Reflex not seen at run time"),
        (4, "HDR format not supported"),
        (8, "common constants invalid"),
        (16, "back buffer index not asked"),
        (32, "reserved fault"),
    ];
    if status == 0 {
        return "ok".into();
    }
    let mut parts: Vec<String> = BITS.iter().filter(|(bit, _)| status & bit != 0).map(|(_, name)| (*name).to_string()).collect();
    let known = BITS.iter().fold(0, |all, (bit, _)| all | bit);
    if status & !known != 0 {
        parts.push(format!("unknown bits {:#x}", status & !known));
    }
    format!("{} ({status:#x})", parts.join(", "))
}

/// Generated frames shown per present with frame generation on.
pub(crate) fn generated_per_present(p: &Period) -> f64 {
    if p.on == 0 { 0.0 } else { p.shown.saturating_sub(p.on) as f64 / p.on as f64 }
}

/// Why fewer generated frames were shown than asked, when that can be told.
pub(crate) fn diagnosis(p: &Period, s: &Said) -> Option<&'static str> {
    if p.on == 0 {
        return (p.off > 0).then_some(
            "frame generation off at every present (no upscaling tagged since the last: a menu, a load, or DLSS not running)",
        );
    }
    let generated = generated_per_present(p);
    if generated >= f64::from(s.asked.max(1)) * 0.75 {
        return None;
    }
    if s.status != 0 {
        return Some("frame generation reports a fault (status): it shows only the rendered frames");
    }
    if s.hags == Hags::Off {
        return Some("hardware-accelerated GPU scheduling is off: turn it on in Windows' graphics settings and restart");
    }
    if p.focus_known > 0 && p.focused * 2 < p.focus_known {
        return Some(
            "the game's window was not in front for most presents: DLSS Frame Generation shows generated frames only for \
             the focused window (click the game's window)",
        );
    }
    if generated < 0.05 {
        return Some(
            "no generated frame shown though frame generation is on and reports ok: see Streamline's lines above \
             (DILIH_STREAMLINE_LOG=<folder> writes its full log)",
        );
    }
    Some("fewer generated frames shown than asked: the pacer drops those it cannot show evenly (uneven presents, a frame cap)")
}

/// The line, from five seconds (`secs`) of presents.
pub(crate) fn line(p: &Period, secs: f64, s: &Said) -> String {
    let secs = secs.max(0.001);
    let base = (p.on + p.off) as f64 / secs;
    let presented = (p.shown + p.off) as f64 / secs;
    let mut text = format!(
        "frame generation: base fps {base:.1}, presented fps {presented:.1}, generated per present {:.2} (asked {}, at most {}), \
         fed by {}, status {}",
        generated_per_present(p),
        s.asked,
        s.most,
        s.fed_by,
        status_text(s.status)
    );
    if let Some(why) = diagnosis(p, s) {
        text.push_str(&format!(" ({why})"));
    }
    text.push_str(&format!("; presents with it on {}, off {}", p.on, p.off));
    if let Some(bytes) = s.vram {
        text.push_str(&format!("; estimated card memory {} MB", bytes / (1024 * 1024)));
    }
    if p.focus_known > 0 {
        text.push_str(&format!("; window in front {:.0} % of presents", p.focused as f64 * 100.0 / p.focus_known as f64));
    }
    if p.sleeps > 0 {
        text.push_str(&format!(
            "; Reflex sleep {:.2} ms a frame ({} sleeps)",
            p.slept_us as f64 / 1000.0 / p.sleeps as f64,
            p.sleeps
        ));
    } else {
        text.push_str("; no Reflex sleep");
    }
    text.push_str(&format!(
        "; presents {}; hardware GPU scheduling {}",
        if s.tearing { "may tear (vsync off)" } else { "wait for the refresh or the compositor" },
        s.hags.name()
    ));
    text
}

struct State {
    began: Option<Instant>,
    period: Period,
}

static STATE: Mutex<State> = Mutex::new(State { began: None, period: Period { on: 0, off: 0, shown: 0, focus_known: 0, focused: 0, sleeps: 0, slept_us: 0 } });

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A present: frame generation on (with the frames it said it showed) or off.
pub(crate) fn note_present(on: bool, shown: u32) {
    let focused = window_focused();
    let mut s = state();
    s.began.get_or_insert_with(Instant::now);
    let p = &mut s.period;
    if on {
        p.on += 1;
        p.shown += u64::from(shown);
    } else {
        p.off += 1;
    }
    if let Some(focused) = focused {
        p.focus_known += 1;
        p.focused += u64::from(focused);
    }
}

/// A Reflex sleep that took `us` microseconds.
pub(crate) fn note_sleep(us: u64) {
    let mut s = state();
    s.period.sleeps += 1;
    s.period.slept_us += us;
}

/// Whether the line is due (five seconds since the period began).
pub(crate) fn due(now: Instant) -> bool {
    state().began.is_some_and(|b| now.duration_since(b) >= PERIOD)
}

/// The period, and its length in seconds, if it is due; a new one begins.
pub(crate) fn take(now: Instant) -> Option<(Period, f64)> {
    let mut s = state();
    let began = s.began?;
    let secs = now.duration_since(began);
    if secs < PERIOD {
        return None;
    }
    s.began = Some(now);
    Some((std::mem::take(&mut s.period), secs.as_secs_f64()))
}

/// Streamline's lines about frame generation's state worth passing on (it
/// logs them at its info level), by kind.
const FG_MESSAGES: [&str; 14] = [
    "interpolation state changed",
    "window not focused",
    "created swap-chain",
    "bypass mode",
    "skipping the dlfg frame",
    "skipping present",
    "skip the present",
    "skipping the frame",
    "could not find exact constants",
    "vsync is on",
    "vsync disabled",
    "disabled interpolation",
    "flip-metering",
    "has timed out",
];

/// The kind of a Streamline line worth passing on, if it is one.
pub(crate) fn fg_message(text: &str) -> Option<usize> {
    let lower = text.to_ascii_lowercase();
    FG_MESSAGES.iter().position(|m| lower.contains(m))
}

/// Milliseconds since the run began when each kind was last passed on (0: never).
static LAST: [AtomicU64; FG_MESSAGES.len()] = [const { AtomicU64::new(0) }; FG_MESSAGES.len()];

/// Whether a line of kind `kind` at `now_ms` (milliseconds since the first
/// call, from 1) may be passed on: the first, and then one each period.
pub(crate) fn forward(kind: usize, now_ms: u64) -> bool {
    let Some(last) = LAST.get(kind) else { return false };
    let before = last.load(Relaxed);
    if !may_forward(before, now_ms) {
        return false;
    }
    last.compare_exchange(before, now_ms, Relaxed, Relaxed).is_ok()
}

fn may_forward(last_ms: u64, now_ms: u64) -> bool {
    last_ms == 0 || now_ms.saturating_sub(last_ms) >= PERIOD.as_millis() as u64
}

/// Milliseconds since the first call, from 1.
pub(crate) fn now_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(asked: u32) -> Said {
        Said { status: 0, vram: None, asked, most: 3, tearing: true, hags: Hags::On, fed_by: fed_by(true, true) }
    }

    #[test]
    fn hags_reads_the_registry_values() {
        assert_eq!(hags_from(Some(2)), Hags::On);
        assert_eq!(hags_from(Some(1)), Hags::Off);
        assert_eq!(hags_from(Some(0)), Hags::Unknown);
        assert_eq!(hags_from(None), Hags::Unknown);
    }

    #[test]
    fn status_names_its_bits() {
        assert_eq!(status_text(0), "ok");
        assert_eq!(status_text(2), "Reflex not seen at run time (0x2)");
        assert_eq!(status_text(9), "output too small, common constants invalid (0x9)");
        assert_eq!(status_text(0x40), "unknown bits 0x40 (0x40)");
    }

    #[test]
    fn four_x_working_shows_three_generated_per_present() {
        let p = Period { on: 100, shown: 400, focus_known: 100, focused: 100, ..Period::default() };
        assert_eq!(generated_per_present(&p), 3.0);
        assert_eq!(diagnosis(&p, &said(3)), None);
        let text = line(&p, 5.0, &said(3));
        assert!(text.starts_with("frame generation: base fps 20.0, presented fps 80.0, generated per present 3.00"), "{text}");
        assert!(text.contains("status ok;"), "{text}");
    }

    #[test]
    fn one_frame_per_present_is_explained() {
        // The FG1 run: 4x asked, one frame shown per present, status ok.
        let unfocused = Period { on: 90, shown: 90, focus_known: 90, focused: 0, ..Period::default() };
        assert!(diagnosis(&unfocused, &said(3)).unwrap().contains("not in front"));
        let focused = Period { focused: 90, ..unfocused };
        assert!(diagnosis(&focused, &said(3)).unwrap().contains("no generated frame shown"));
        let faulty = Said { status: 2, ..said(3) };
        assert!(diagnosis(&focused, &faulty).unwrap().contains("fault"));
        let off = Said { hags: Hags::Off, ..said(3) };
        assert!(diagnosis(&focused, &off).unwrap().contains("scheduling"));
        let some = Period { shown: 180, ..focused };
        assert!(diagnosis(&some, &said(3)).unwrap().contains("fewer"));
    }

    #[test]
    fn presents_with_it_off_count_as_one_frame_each() {
        let p = Period { on: 0, off: 50, ..Period::default() };
        let text = line(&p, 5.0, &said(1));
        assert!(text.starts_with("frame generation: base fps 10.0, presented fps 10.0, generated per present 0.00"), "{text}");
        assert!(text.contains("off at every present"), "{text}");
    }

    #[test]
    fn the_line_carries_memory_focus_and_sleep() {
        let p = Period { on: 10, shown: 20, focus_known: 10, focused: 5, sleeps: 10, slept_us: 25_000, ..Period::default() };
        let s = Said { vram: Some(1536 * 1024 * 1024), ..said(1) };
        let text = line(&p, 5.0, &s);
        assert!(text.contains("estimated card memory 1536 MB"), "{text}");
        assert!(text.contains("window in front 50 %"), "{text}");
        assert!(text.contains("Reflex sleep 2.50 ms a frame (10 sleeps)"), "{text}");
        assert!(text.contains("fed by DLSS Ray Reconstruction, status ok"), "{text}");
    }

    #[test]
    fn the_line_names_the_upscaler_that_fed_it() {
        assert_eq!(fed_by(true, true), "DLSS Ray Reconstruction");
        assert_eq!(fed_by(true, false), "DLSS Super Resolution");
        assert!(fed_by(false, true).contains("DLSS off"));
    }

    #[test]
    fn same_window_takes_the_top_level_window() {
        assert!(same_window(5, 5, 5, 5));
        assert!(same_window(5, 7, 9, 9));
        assert!(!same_window(5, 7, 5, 7));
        assert!(!same_window(5, 0, 5, 0));
    }

    #[test]
    fn streamline_lines_are_picked_and_rate_limited() {
        assert_eq!(fg_message("DLSS-G disabled: window not focused"), Some(1));
        assert_eq!(
            fg_message("DLSS-G interpolation state changed from off to on (mode=eOn, numFramesToGenerate=3, SyncInterval=0)"),
            Some(0)
        );
        assert_eq!(fg_message("something else"), None);
        assert!(may_forward(0, 1));
        assert!(!may_forward(1000, 5999));
        assert!(may_forward(1000, 6000));
    }
}
