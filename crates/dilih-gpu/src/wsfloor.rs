//! The working-set floor (`DILIH_WS_FLOOR`; off unless set; a live switch,
//! `DILIH_LIVE_FILE`): a hard minimum working set, so that Windows does not
//! take our pages out of memory while the PC is short of it.
//!
//! **Why.** In the pan benches the PC's free RAM falls to 0.3-2 GB (32 GB PC;
//! our working set 17-18 GB, the rest of the PC some 13 GB) and Windows trims
//! the largest working set, ours: AO116's fell from 18.0 to 13.0 GB in the
//! pan while our commit grew by 4.6 GB, AO112's by 1.7 GB in the 10 s the pan
//! began. Every trimmed page the title or we touch again faults back: from
//! the standby or modified list (a transition fault, a few microseconds), or
//! from the page file if Windows gave the page to someone else (a hard fault).
//! The pan's long frames show 5,000-110,000 faults each and up to 1,571 hard
//! faults of the PC, with free RAM under 1 GB; frames standing still with
//! 12 GB free show a few hundred.
//!
//! **What it does.** `SetProcessWorkingSetSizeEx` with
//! `QUOTA_LIMITS_HARDWS_MIN_ENABLE`: Windows keeps at least the floor of our
//! working set and trims others (other processes, the file cache's standby
//! pages) first. Nothing is read in or locked by it: pages above the floor
//! are trimmed as before, pages we let go (freed, unmapped) leave as before,
//! the maximum stays soft (`QUOTA_LIMITS_HARDWS_MAX_DISABLE`).
//! - `DILIH_WS_FLOOR=1` (or `follow`): the floor follows the working set up in
//!   256 MB steps, never down while on, up to `DILIH_WS_FLOOR_MOST_PCT` % of
//!   the PC's RAM (50 unless set, 10 to 80).
//! - `DILIH_WS_FLOOR=<MB>` (256 or more): that floor, held to the same most.
//! - `0` or unset: the process's own limits (as at the start; the soft
//!   maximum stays as the floor set it, so that turning it off trims
//!   nothing).
//!
//! A floor Windows refuses (it guarantees the minimums of all processes out
//! of the PC's RAM) is asked again 1 GB lower, down to 1 GB; a refused floor
//! is tried again 30 s later at the earliest.
//!
//! **Where it runs.** Once a frame from `crate::frame` (the title's frame
//! thread): a working-set read and the PC's fault counts (two calls); a
//! change at most once a second. Nothing of it runs unless
//! `DILIH_WS_FLOOR` or `DILIH_LIVE_FILE` is set.
//!
//! **The line** (every 5 s, log target `dilih_gpu::wsfloor`, on or off): the
//! floor, the working set and how far it fell between frames, the PC's
//! transition, demand-zero and hard faults and pages written out, our own
//! faults, free RAM; and since the start, per second with a floor and
//! without: transition and hard faults and MB fallen, with the faults and
//! MB the floor kept (the difference of the rates over the time with a
//! floor; an estimate that holds where both kinds of stretches see the same
//! scene, as the live A/B's do).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MB: u64 = 1 << 20;
/// The floor moves in steps of this many MB.
const STEP_MB: u64 = 256;
/// A refused floor is asked again this much lower (MB).
const BACK_MB: u64 = 1024;
/// The lowest floor asked (MB).
const LEAST_MB: u64 = 1024;
/// `DILIH_WS_FLOOR=1`: the floor follows the working set.
const FOLLOW: u64 = 1;

/// The switch's value: 0 off, [`FOLLOW`], or a floor in MB.
fn read(text: Option<&str>) -> u64 {
    let Some(text) = text.map(str::trim) else { return 0 };
    match text {
        "" | "0" | "off" => 0,
        "1" | "on" | "follow" | "auto" => FOLLOW,
        _ => match text.parse::<u64>() {
            Ok(mb) if mb >= STEP_MB => mb,
            Ok(_) => FOLLOW,
            Err(_) => 0,
        },
    }
}

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_WS_FLOOR", read);

/// Whether anything of this runs: the switch's variable or a live file set.
fn active() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let set = |name: &str| std::env::var(name).is_ok_and(|v| !v.trim().is_empty());
        set("DILIH_WS_FLOOR") || set("DILIH_LIVE_FILE")
    })
}

/// The most the floor goes to, MB: `DILIH_WS_FLOOR_MOST_PCT` % (10 to 80,
/// 50 unless set) of `ram` bytes.
fn most_mb(pct: Option<&str>, ram: u64) -> u64 {
    let pct = pct.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(50).clamp(10, 80);
    (ram / MB * pct / 100) / STEP_MB * STEP_MB
}

/// The floor wanted (MB, 0 none), for the switch's `mode`, a working set of
/// `ws_mb`, the floor `given_mb` now and the most `cap_mb`.
fn wanted(mode: u64, ws_mb: u64, given_mb: u64, cap_mb: u64) -> u64 {
    match mode {
        0 => 0,
        FOLLOW => (ws_mb / STEP_MB * STEP_MB).max(given_mb).min(cap_mb),
        mb => mb.min(cap_mb),
    }
}

/// The switch's value as words.
fn mode_text(mode: u64, cap_mb: u64) -> String {
    match mode {
        0 => "0: off".into(),
        FOLLOW => format!("1: following the working set, at most {cap_mb} MB"),
        mb => format!("{mb} MB, at most {cap_mb} MB"),
    }
}

/// Per kind of time (0 without a floor, 1 with): seconds, transition faults,
/// hard faults, bytes the working set fell between frames.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Kind {
    secs: f64,
    transition: u64,
    hard: u64,
    fell: u64,
}

/// What a 5 s window counted.
#[derive(Clone, Copy, Default, Debug)]
struct Window {
    frames: u64,
    low: u64,
    high: u64,
    fell: u64,
    transition: u64,
    demand_zero: u64,
    hard: u64,
    written: u64,
    faults: u64,
}

/// One frame's readings: our working set and fault count, and the PC's
/// counts ([`crate::framelog::pc_counts`]).
#[derive(Clone, Copy)]
struct Reading {
    ws: u64,
    faults: u64,
    pc: [u32; 32],
}

struct State {
    /// Our process's limits as at the start: minimum, maximum (bytes), flags.
    original: (usize, usize, u32),
    /// The soft maximum the floor set (bytes), kept when it is taken off.
    max: usize,
    given_mb: u64,
    sets: u64,
    refused: u64,
    last_error: u32,
    /// The last change tried, and a refused floor (MB) with when.
    tried: Option<Instant>,
    refused_at: Option<(u64, Instant)>,
    last: Option<(Instant, Reading)>,
    since: Instant,
    window: Window,
    kinds: [Kind; 2],
}

/// What changes the floor: `Ok` or Windows' error.
trait Limits {
    fn floor(&mut self, mb: u64, max: usize) -> Result<(), u32>;
    fn off(&mut self, original: (usize, usize, u32), max: usize) -> Result<(), u32>;
}

impl State {
    fn new(original: (usize, usize, u32), ram: u64, now: Instant) -> Self {
        State {
            original,
            max: (ram as usize).max(original.1),
            given_mb: 0,
            sets: 0,
            refused: 0,
            last_error: 0,
            tried: None,
            refused_at: None,
            last: None,
            since: now,
            window: Window::default(),
            kinds: [Kind::default(); 2],
        }
    }

    /// The floor to `want` MB (0: off), at most once a second, a refused
    /// floor not again for 30 s; refused, 1 GB lower down to 1 GB.
    fn steer(&mut self, want: u64, now: Instant, limits: &mut impl Limits) {
        if want == self.given_mb || self.tried.is_some_and(|t| now - t < Duration::from_secs(1)) {
            return;
        }
        if want > self.given_mb
            && self.refused_at.is_some_and(|(mb, at)| want >= mb && now - at < Duration::from_secs(30))
        {
            return;
        }
        self.tried = Some(now);
        if want == 0 {
            match limits.off(self.original, self.max) {
                Ok(()) => {
                    self.given_mb = 0;
                    self.sets += 1;
                }
                Err(e) => {
                    self.refused += 1;
                    self.last_error = e;
                }
            }
            return;
        }
        let mut ask = want;
        loop {
            match limits.floor(ask, self.max) {
                Ok(()) => {
                    self.given_mb = ask;
                    self.sets += 1;
                    if ask < want {
                        self.refused_at = Some((want, now));
                    }
                    return;
                }
                Err(e) => {
                    self.refused += 1;
                    self.last_error = e;
                    // Lower, but not under the floor held now when raising it.
                    let lower = ask.saturating_sub(BACK_MB) / STEP_MB * STEP_MB;
                    let least = if want > self.given_mb && self.given_mb > 0 { self.given_mb + STEP_MB } else { LEAST_MB };
                    if lower < least {
                        self.refused_at = Some((want, now));
                        return;
                    }
                    ask = lower;
                }
            }
        }
    }

    /// A frame's readings counted, to the kind of time the floor gave it.
    fn count(&mut self, now: Instant, r: Reading) {
        let w = &mut self.window;
        w.low = if w.frames == 0 { r.ws } else { w.low.min(r.ws) };
        w.high = w.high.max(r.ws);
        w.frames += 1;
        if let Some((then, p)) = self.last {
            let d = |i: usize| u64::from(r.pc[i].wrapping_sub(p.pc[i]));
            let fell = p.ws.saturating_sub(r.ws);
            let (transition, hard) = (d(crate::framelog::PC_TRANSITION), d(crate::framelog::PC_PAGE_READS));
            w.fell += fell;
            w.transition += transition;
            w.demand_zero += d(crate::framelog::PC_DEMAND_ZERO);
            w.hard += hard;
            w.written += d(crate::framelog::PC_DIRTY_WRITTEN);
            w.faults += r.faults.saturating_sub(p.faults);
            let k = &mut self.kinds[usize::from(self.given_mb > 0)];
            k.secs += (now - then).as_secs_f64();
            k.transition += transition;
            k.hard += hard;
            k.fell += fell;
        }
        self.last = Some((now, r));
    }
}

/// Per second of a kind: transition faults, hard faults, MB fallen.
fn rates(k: &Kind) -> (f64, f64, f64) {
    if k.secs <= 0.0 {
        return (0.0, 0.0, 0.0);
    }
    (k.transition as f64 / k.secs, k.hard as f64 / k.secs, k.fell as f64 / MB as f64 / k.secs)
}

/// What the floor kept over its time, from the rates without and with it:
/// transition faults, hard faults, MB (0 until both kinds have run 5 s).
fn kept(kinds: &[Kind; 2]) -> (f64, f64, f64) {
    let [off, on] = kinds;
    if off.secs < 5.0 || on.secs < 5.0 {
        return (0.0, 0.0, 0.0);
    }
    let (a, b) = (rates(off), rates(on));
    ((a.0 - b.0) * on.secs, (a.1 - b.1) * on.secs, (a.2 - b.2) * on.secs)
}

/// The 5 s line.
fn text(s: &State, mode: u64, cap_mb: u64, secs: f64, ws: u64, free_mb: u64) -> String {
    let floor = if s.given_mb > 0 {
        format!("floor {} MB, hard", s.given_mb)
    } else {
        "no floor (the process's own limits)".into()
    };
    let w = &s.window;
    let (off, on) = (rates(&s.kinds[0]), rates(&s.kinds[1]));
    let (faults, hard, mb) = kept(&s.kinds);
    format!(
        "working-set floor (DILIH_WS_FLOOR={}): {floor}; set {} times, refused {} (last error {}); working set {} MB now, \
         {} to {} in the last {secs:.1} s ({} frames), fell {} MB between frames (Windows trimming it, or memory we let go); \
         whole PC in that time: {} transition faults (pages back from the standby or modified lists), {} demand-zero (fresh \
         pages), {} page reads (hard), {} modified pages written out; our process {} faults; free RAM {free_mb} MB; since \
         the start, per second, with a floor ({:.0} s): {:.0} transition, {:.1} hard, {:.1} MB fallen; without ({:.0} s): \
         {:.0} transition, {:.1} hard, {:.1} MB fallen; kept by the floor (the rates' difference over its time, an \
         estimate): {faults:.0} transition faults, {hard:.0} hard, {mb:.0} MB",
        mode_text(mode, cap_mb),
        s.sets,
        s.refused,
        s.last_error,
        ws / MB,
        w.low / MB,
        w.high / MB,
        w.frames,
        w.fell / MB,
        w.transition,
        w.demand_zero,
        w.hard,
        w.written,
        w.faults,
        s.kinds[1].secs,
        on.0,
        on.1,
        on.2,
        s.kinds[0].secs,
        off.0,
        off.1,
        off.2,
    )
}

#[cfg(windows)]
mod sys {
    use windows_sys::Win32::System::Memory::{
        GetProcessWorkingSetSizeEx, QUOTA_LIMITS_HARDWS_MAX_DISABLE, QUOTA_LIMITS_HARDWS_MIN_DISABLE,
        QUOTA_LIMITS_HARDWS_MIN_ENABLE, SetProcessWorkingSetSizeEx,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// Our process's limits: minimum, maximum (bytes), flags.
    pub(super) fn limits() -> (usize, usize, u32) {
        let (mut min, mut max, mut flags) = (0usize, 0usize, 0u32);
        // SAFETY: our own process and three valid out pointers.
        unsafe { GetProcessWorkingSetSizeEx(GetCurrentProcess(), &mut min, &mut max, &mut flags) };
        (min, max, flags)
    }

    /// `SeIncreaseWorkingSetPrivilege` enabled (it is granted to users, and
    /// raising a minimum past the working set needs it).
    fn privilege() {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LUID};
        use windows_sys::Win32::Security::{
            AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_INC_WORKING_SET_NAME,
            SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
        };
        use windows_sys::Win32::System::Threading::OpenProcessToken;
        static DONE: std::sync::Once = std::sync::Once::new();
        DONE.call_once(|| {
            let mut token: HANDLE = std::ptr::null_mut();
            // SAFETY: our own process and a valid out pointer.
            if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token) } == 0 {
                return;
            }
            let mut luid = LUID { LowPart: 0, HighPart: 0 };
            // SAFETY: a constant name and a valid out pointer.
            if unsafe { LookupPrivilegeValueW(std::ptr::null(), SE_INC_WORKING_SET_NAME, &mut luid) } != 0 {
                let new = TOKEN_PRIVILEGES {
                    PrivilegeCount: 1,
                    Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
                };
                // SAFETY: the token opened above and a sized structure; no previous state asked.
                unsafe { AdjustTokenPrivileges(token, 0, &new, 0, std::ptr::null_mut(), std::ptr::null_mut()) };
            }
            // SAFETY: the token opened above.
            unsafe { CloseHandle(token) };
        });
    }

    fn last_error() -> u32 {
        // SAFETY: a plain query.
        unsafe { windows_sys::Win32::Foundation::GetLastError() }
    }

    pub(super) struct Process;

    impl super::Limits for Process {
        fn floor(&mut self, mb: u64, max: usize) -> Result<(), u32> {
            privilege();
            let min = (mb * super::MB) as usize;
            let max = max.max(min + (64 << 20));
            let flags = QUOTA_LIMITS_HARDWS_MIN_ENABLE | QUOTA_LIMITS_HARDWS_MAX_DISABLE;
            // SAFETY: our own process; sizes with min <= max.
            if unsafe { SetProcessWorkingSetSizeEx(GetCurrentProcess(), min, max, flags) } != 0 { Ok(()) } else { Err(last_error()) }
        }

        fn off(&mut self, original: (usize, usize, u32), max: usize) -> Result<(), u32> {
            // The maximum stays as the floor set it (soft): a maximum under
            // the working set could trim it.
            let flags = QUOTA_LIMITS_HARDWS_MIN_DISABLE | QUOTA_LIMITS_HARDWS_MAX_DISABLE;
            let min = original.0.min(max);
            // SAFETY: our own process; sizes with min <= max.
            if unsafe { SetProcessWorkingSetSizeEx(GetCurrentProcess(), min, max, flags) } != 0 { Ok(()) } else { Err(last_error()) }
        }
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static SAID: AtomicBool = AtomicBool::new(false);

/// A frame ends (`crate::frame`, the title's frame thread): the readings
/// counted, the floor steered, the line every 5 s.
#[cfg(windows)]
pub(crate) fn frame() {
    if !active() {
        return;
    }
    let mode = SWITCH.get();
    let now = Instant::now();
    let (ws, _) = crate::memline::process_memory();
    let reading = Reading { ws, faults: process_faults(), pc: crate::framelog::pc_counts() };
    let ram = ram_bytes();
    let cap_mb = most_mb(std::env::var("DILIH_WS_FLOOR_MOST_PCT").ok().as_deref(), ram);
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let s = state.get_or_insert_with(|| State::new(sys::limits(), ram, now));
    s.count(now, reading);
    let want = wanted(mode, ws / MB, s.given_mb, cap_mb);
    let before = s.given_mb;
    s.steer(want, now, &mut sys::Process);
    if s.given_mb != before && !SAID.swap(true, Ordering::Relaxed) {
        let (min, max, flags) = sys::limits();
        tracing::info!(
            "working-set floor: first change, {} -> {} MB (the process's limits now: minimum {} MB, maximum {} MB, flags {flags:#x})",
            before,
            s.given_mb,
            min as u64 / MB,
            max as u64 / MB
        );
    }
    let secs = (now - s.since).as_secs_f64();
    if secs < 5.0 {
        return;
    }
    let free_mb = u64::from(reading.pc[crate::framelog::PC_AVAILABLE_PAGES]) * 4096 / MB;
    let line = text(s, mode, cap_mb, secs, ws, free_mb);
    s.window = Window::default();
    s.since = now;
    drop(state);
    tracing::info!("{line}");
}

/// Our process's page faults so far.
#[cfg(windows)]
fn process_faults() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    u64::from(c.PageFaultCount)
}

/// The PC's RAM in bytes (read once).
#[cfg(windows)]
fn ram_bytes() -> u64 {
    static RAM: OnceLock<u64> = OnceLock::new();
    *RAM.get_or_init(|| {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: plain data the call fills in.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: a sized structure.
        if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 { m.ullTotalPhys } else { 16 << 30 }
    })
}

#[cfg(test)]
mod tests;
