//! Hang watch (`DILIH_HANG_WATCH_S`: 8 in diagnostics builds and 15 in the
//! others unless given; 0 off): when no frame has begun and nothing was drawn
//! for that many seconds while the title runs, says once (per stall) where the
//! layer's threads are waiting and what the submitting thread was doing, and
//! then, in diagnostics builds, every thread's stack (the dumper the loader
//! registers there, `set_stacks`). The line goes to the log and to stderr;
//! with `DILIH_HANG_CRASH_LOG=1` (off unless given) to the runtime's crash
//! log as well ([`set_report`]), where a tester's freeze is read after the
//! window is gone. Off by default because the test harness takes anything in
//! that file for a crash, and a stall that ends is not one.
//!
//! Runs 63-70 hung 10 s into the scene and were then killed by the title's
//! own watchdog with nothing in the log saying why: the submit thread had
//! taken a list's step lock twice. From now on the next hang is one log
//! read: "hang watch: no frame for 8 s ...; <thread> waiting in <site> for
//! T s; ...; locks held now: ...; stacks follow".
//!
//! It runs in every build, from the title's first frame (it was written for
//! diagnostics builds and never started: with the title's own watchdog off,
//! as the launcher runs it, a freeze said nothing anywhere). It changes
//! nothing the title sees: it costs a thread that reads two counters twice a
//! second, and says something only when both have stood still for the whole
//! time.
//!
//! Sites: [`at`] marks the calling thread's current wait site until the
//! guard drops (two relaxed stores; the slot is made once per thread).

use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

struct Slot {
    name: String,
    tid: u32,
    /// The site, a `&'static &'static str` (null: none).
    site: AtomicPtr<&'static str>,
    /// When the site was entered (ms since START).
    since: AtomicU64,
}

static SLOTS: Mutex<Vec<Arc<Slot>>> = Mutex::new(Vec::new());
static START: OnceLock<std::time::Instant> = OnceLock::new();

fn now_ms() -> u64 {
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

thread_local! {
    static SLOT: Arc<Slot> = {
        let slot = Arc::new(Slot {
            name: this_thread_name(),
            tid: this_thread_id(),
            site: AtomicPtr::new(std::ptr::null_mut()),
            since: AtomicU64::new(0),
        });
        SLOTS.lock().unwrap_or_else(|e| e.into_inner()).push(slot.clone());
        slot
    };
}

#[cfg(windows)]
fn this_thread_id() -> u32 {
    // SAFETY: plain query.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}
#[cfg(not(windows))]
fn this_thread_id() -> u32 {
    0
}

fn this_thread_name() -> String {
    if let Some(n) = std::thread::current().name() {
        return n.to_string();
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadDescription};
        let mut text: windows_sys::core::PWSTR = std::ptr::null_mut();
        // SAFETY: this thread's pseudo handle; the text is freed below.
        let hr = unsafe { GetThreadDescription(GetCurrentThread(), &mut text) };
        if hr >= 0 && !text.is_null() {
            // SAFETY: a NUL-terminated wide string the call allocated.
            let name = unsafe {
                let mut n = 0;
                while *text.add(n) != 0 {
                    n += 1;
                }
                String::from_utf16_lossy(std::slice::from_raw_parts(text, n))
            };
            // SAFETY: memory the call allocated with LocalAlloc.
            unsafe { LocalFree(text.cast()) };
            if !name.is_empty() {
                return name;
            }
        }
    }
    String::from("(unnamed)")
}

/// The calling thread is at `site` until the guard drops (then back at the
/// site it was at before).
pub struct Site {
    was: *mut &'static str,
    since: u64,
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = SLOT.try_with(|s| {
            s.site.store(self.was, Relaxed);
            s.since.store(self.since, Relaxed);
        });
    }
}

/// Marks the calling thread as at `site` (`&"what it waits for"`).
#[must_use]
pub fn at(site: &'static &'static str) -> Site {
    let now = now_ms();
    SLOT.try_with(|s| Site {
        was: s.site.swap(std::ptr::from_ref(site).cast_mut(), Relaxed),
        since: s.since.swap(now, Relaxed),
    })
    // (Lazily: an unused fallback's drop would clear the site just set.)
    .unwrap_or_else(|_| Site { was: std::ptr::null_mut(), since: 0 })
}

/// Every marked thread now: `name (tid) in <site> for T s`, idle ones last.
pub fn sites() -> String {
    let now = now_ms();
    let slots: Vec<Arc<Slot>> = SLOTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut out = Vec::new();
    for s in slots {
        let p = s.site.load(Relaxed);
        if p.is_null() {
            out.push((u64::MAX, format!("\"{}\" ({}) not at a marked site", s.name, s.tid)));
            continue;
        }
        // SAFETY: only ever a `&'static &'static str` (see `at`).
        let site: &'static str = unsafe { *p };
        let for_ms = now.saturating_sub(s.since.load(Relaxed));
        out.push((u64::MAX - for_ms, format!("\"{}\" ({}) waiting in {site} for {:.1} s", s.name, s.tid, for_ms as f64 / 1e3)));
    }
    out.sort();
    out.into_iter().map(|e| e.1).collect::<Vec<_>>().join("; ")
}

/// Prints every thread's stack (the loader's `dump_stacks`).
static STACKS: OnceLock<fn()> = OnceLock::new();

/// Registers the stack dumper (once; later calls do nothing).
pub fn set_stacks(dump: fn()) {
    let _ = STACKS.set(dump);
}

/// The layer's state for the report (locks held, flights): set by the
/// code that knows it (the host's, once they are ported); "-" else.
static STATE: OnceLock<fn() -> String> = OnceLock::new();

/// Registers [`STATE`] (once).
pub fn set_state(f: fn() -> String) {
    let _ = STATE.set(f);
}

/// Where a stall's report goes besides the log with `DILIH_HANG_CRASH_LOG=1`,
/// once set (the runtime's crash log, which also prints it).
static REPORT: OnceLock<fn(&str)> = OnceLock::new();

/// Registers [`REPORT`] (once).
pub fn set_report(to: fn(&str)) {
    let _ = REPORT.set(to);
}

/// Whether a stall's report goes to the crash log too
/// (`DILIH_HANG_CRASH_LOG=1`; off unless given).
#[cfg(all(windows, not(test)))]
fn to_crash_log() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_HANG_CRASH_LOG").is_some_and(|v| v != "0"))
}

/// Seconds without a frame before the watch speaks (0: off).
pub fn seconds() -> u64 {
    static S: OnceLock<u64> = OnceLock::new();
    *S.get_or_init(|| seconds_of(std::env::var("DILIH_HANG_WATCH_S").ok().as_deref(), cfg!(feature = "diagnostics")))
}

/// [`seconds`] of what `DILIH_HANG_WATCH_S` holds (`None`: unset): the number
/// given; unset or not a number, 8 in diagnostics builds and 15 in the others
/// (a tester's load that shows nothing for ten seconds is no hang).
fn seconds_of(set: Option<&str>, diagnostics: bool) -> u64 {
    set.and_then(|v| v.trim().parse().ok()).unwrap_or(if diagnostics { 8 } else { 15 })
}

/// Starts the watch (once; from the first frame: `crate::frame` calls it
/// when the title begins a frame). Not in unit tests, which begin frames
/// and then stand still.
pub(crate) fn start() {
    #[cfg(all(windows, not(test)))]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let n = seconds();
            if n == 0 {
                return;
            }
            let _ = START.get_or_init(std::time::Instant::now);
            if let Err(e) = std::thread::Builder::new().name("dilih-hang-watch".into()).spawn(move || watch(n)) {
                tracing::warn!(error = %e, "no hang watch thread (DILIH_HANG_WATCH_S)");
            } else {
                tracing::info!(seconds = n, "hang watch on: where the layer's threads wait is said once a stall when no frame begins for this long (DILIH_HANG_WATCH_S, 0 off)");
            }
        });
    }
}

/// Progress: frames begun, draws run on the host (the base counts no
/// presents of its own outside the host).
#[cfg(all(windows, not(test)))]
fn progress() -> (u64, u64) {
    (crate::frame::current(), crate::draw::drawn())
}

/// What the watch does after a look: the counters `moved` since the look
/// before or not, it has `said` this stall already or not, and nothing has
/// moved for `stalled_s` seconds against the `limit`.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
enum Look {
    /// Frames go on; `true` if a stall was reported and is over now.
    Moving(bool),
    /// Standing still: under the limit, or reported already.
    Waiting,
    /// Standing still past the limit: to be reported now.
    Report,
}

#[cfg_attr(not(windows), allow(dead_code))]
fn look(moved: bool, said: bool, stalled_s: u64, limit: u64) -> Look {
    if moved {
        Look::Moving(said)
    } else if said || stalled_s < limit {
        Look::Waiting
    } else {
        Look::Report
    }
}

#[cfg(all(windows, not(test)))]
fn watch(n: u64) {
    let mut last = progress();
    let mut since = std::time::Instant::now();
    let mut said = false;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let now = progress();
        match look(now != last, said, since.elapsed().as_secs(), n) {
            Look::Moving(after_a_stall) => {
                if after_a_stall {
                    tracing::warn!(
                        "hang watch: frames go on again after {:.1} s (frame {})",
                        since.elapsed().as_secs_f64(),
                        now.0
                    );
                }
                last = now;
                since = std::time::Instant::now();
                said = false;
            }
            Look::Waiting => {}
            Look::Report => {
                said = true;
                let line = report(since.elapsed().as_secs_f64(), now);
                tracing::warn!("{line}");
                // Also straight to stderr (a hang may be inside the log's own
                // lock); through the crash log instead, which prints it too,
                // when asked (`DILIH_HANG_CRASH_LOG=1`).
                match REPORT.get().filter(|_| to_crash_log()) {
                    Some(to) => to(&format!("DILIH: {line}")),
                    None => eprintln!("DILIH: {line}"),
                }
                if let Some(dump) = STACKS.get() {
                    eprintln!("DILIH: hang watch: stacks follow");
                    dump();
                }
            }
        }
    }
}

/// The text of a stall's report.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn report(stalled_s: f64, (frame, presents): (u64, u64)) -> String {
    format!(
        "hang watch: no frame for {stalled_s:.0} s (frame {frame}, draws {presents}); {}; layer state: {} (DILIH_HANG_WATCH_S={})",
        sites(),
        STATE.get().map_or_else(|| "-".to_string(), |f| f()),
        seconds()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites_are_marked_and_restored() {
        {
            let _a = at(&"outer wait");
            {
                let _b = at(&"inner wait");
                assert!(sites().contains("waiting in inner wait"), "{}", sites());
            }
            assert!(sites().contains("waiting in outer wait"), "{}", sites());
        }
        let here = this_thread_id();
        assert!(sites().contains(&format!("({here}) not at a marked site")), "{}", sites());
    }

    #[test]
    fn the_limit_is_the_number_given_or_the_builds_own() {
        assert_eq!(seconds_of(None, true), 8);
        assert_eq!(seconds_of(None, false), 15);
        assert_eq!(seconds_of(Some(" 30 "), false), 30);
        assert_eq!(seconds_of(Some("0"), true), 0, "off");
        assert_eq!(seconds_of(Some("soon"), false), 15);
    }

    #[test]
    fn a_stall_is_reported_once_and_its_end_is_told() {
        // Frames go on: nothing to say.
        assert_eq!(look(true, false, 0, 15), Look::Moving(false));
        // Standing still, under the limit.
        assert_eq!(look(false, false, 14, 15), Look::Waiting);
        // At the limit: reported, once.
        assert_eq!(look(false, false, 15, 15), Look::Report);
        assert_eq!(look(false, true, 60, 15), Look::Waiting);
        // Frames go on again after a reported stall.
        assert_eq!(look(true, true, 61, 15), Look::Moving(true));
    }

    #[test]
    fn a_report_names_the_stall_the_sites_and_the_switch() {
        let _here = at(&"a test's wait");
        let text = report(15.4, (120, 3456));
        assert!(text.starts_with("hang watch: no frame for 15 s (frame 120, draws 3456); "), "{text}");
        assert!(text.contains("waiting in a test's wait for "), "{text}");
        assert!(text.contains("(DILIH_HANG_WATCH_S="), "{text}");
    }
}
