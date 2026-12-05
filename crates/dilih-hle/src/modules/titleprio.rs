//! (`DILIH_TITLE_PRIORITY_MAX=n`, -1 to 2; off unless set; live) Every title
//! thread held at priority `n` at most, "time critical" (the title's audio)
//! kept. Ported from Darner (`DARNER_TITLE_PRIORITY_MAX`, CREDITS.md): ten
//! of the title's job threads ask for "highest" and spin while they wait;
//! above our submitting thread and its helpers ("above normal") and our list
//! translators (normal) they take the processors from them.
//!
//! **Why** (AO232-AO238, camera turns): while the camera turns, 36-86 % of
//! frames are over 50 ms (7-10 a second against 2-5 standing still); the
//! translating threads' time "blocked or pushed off a processor" goes from
//! about 55 to 120-160 ms a frame, the lists wait 20-27 ms after their
//! submission for their translation (8 still), and the submitting thread's
//! preparing (the card idle meanwhile) is most of each long frame.
//!
//! **Live**: the title sets a thread's priority once or now and then, so a
//! change of the switch would reach only threads that ask after it. Each
//! title thread that asks above normal is kept (a handle of our own, by
//! thread id); with `DILIH_LIVE_FILE` a thread of ours looks at the switch
//! twice a second and gives those threads what the switch now says.
//!
//! Log (target `dilih_hle::modules::titleprio`): each priority value the title
//! asks for, once; every 10 s (with the live file) the threads kept, by what
//! they asked, and what they were given.

use std::collections::BTreeMap;
use std::sync::Mutex;

const TIME_CRITICAL: i32 = 15;

/// The switch's value: 0 off, else the cap + 3 (-1..2 -> 2..5).
fn read(text: Option<&str>) -> u64 {
    text.and_then(|v| v.trim().parse::<i32>().ok())
        .map_or(0, |n| (n.clamp(-1, 2) + 3) as u64)
}

static MAX: dilih_gpu::live::Switch = dilih_gpu::live::Switch::new("DILIH_TITLE_PRIORITY_MAX", read);

/// The cap now (`None`: off).
fn cap() -> Option<i32> {
    match MAX.get() {
        0 => None,
        v => Some(v as i32 - 3),
    }
}

/// `given` held at `max` at most, time critical kept.
pub(crate) fn held_at(given: i32, max: Option<i32>) -> i32 {
    match max {
        Some(max) if given != TIME_CRITICAL => given.min(max),
        _ => given,
    }
}

/// Title threads that asked above normal: thread id -> (our handle, asked).
static KEPT: Mutex<BTreeMap<u32, (usize, i32)>> = Mutex::new(BTreeMap::new());
/// Priority values asked for so far (logged once each).
static ASKED: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// The priority to give a title thread that asks for `given` (already
/// through the kernel module's idle/lowest rule), noting the thread if it
/// asked above normal so a later change of the switch reaches it.
pub(crate) fn give(thread: *mut core::ffi::c_void, given: i32) -> i32 {
    {
        let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
        if !asked.contains(&given) {
            asked.push(given);
            tracing::info!(asked = given, cap = ?cap(), "a title thread asks for this priority (logged once per value; DILIH_TITLE_PRIORITY_MAX)");
        }
    }
    if given > 0 && given != TIME_CRITICAL {
        keep(thread, given);
    }
    held_at(given, cap())
}

#[cfg(windows)]
fn keep(thread: *mut core::ffi::c_void, asked: i32) {
    use windows_sys::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetThreadId};
    let mut own = core::ptr::null_mut();
    // SAFETY: the title passes a thread handle (or the pseudo handle of its
    // own thread); the copy is ours and outlives the call.
    let ok = unsafe {
        DuplicateHandle(GetCurrentProcess(), thread, GetCurrentProcess(), &mut own, 0, 0, DUPLICATE_SAME_ACCESS)
    };
    if ok == 0 {
        return;
    }
    // SAFETY: a handle of ours, just made.
    let id = unsafe { GetThreadId(own) };
    let old = KEPT.lock().unwrap_or_else(|e| e.into_inner()).insert(id, (own as usize, asked));
    if let Some((old, _)) = old {
        // SAFETY: our earlier copy for the same thread id, no longer kept.
        unsafe { CloseHandle(old as _) };
    }
    start_watch();
}

#[cfg(not(windows))]
fn keep(_: *mut core::ffi::c_void, _: i32) {}

/// With `DILIH_LIVE_FILE`: a thread that gives the kept threads the switch's
/// value when it changes, and logs them every 10 s.
fn start_watch() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if std::env::var_os("DILIH_LIVE_FILE").is_none() {
        return;
    }
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("dilih-title-prio".into()).spawn(|| {
            let mut was = cap();
            let mut ticks = 0u32;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let now = cap();
                if now != was {
                    let n = apply(now);
                    tracing::info!(cap = ?now, threads = n, "title threads given the new priority cap (DILIH_TITLE_PRIORITY_MAX)");
                    was = now;
                }
                ticks += 1;
                if ticks == 20 {
                    ticks = 0;
                    tracing::info!("{}", line(now));
                }
            }
        });
    });
}

/// Every kept thread set to what the cap gives it; returns how many.
#[cfg(windows)]
fn apply(max: Option<i32>) -> usize {
    use windows_sys::Win32::System::Threading::SetThreadPriority;
    let kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    for &(handle, asked) in kept.values() {
        // SAFETY: our own copy of a title thread's handle (an ended thread's
        // call fails, no harm).
        unsafe { SetThreadPriority(handle as _, held_at(asked, max)) };
    }
    kept.len()
}

#[cfg(not(windows))]
fn apply(_: Option<i32>) -> usize {
    0
}

/// The 10-s line: kept threads by asked priority and what they are given.
fn line(max: Option<i32>) -> String {
    let kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let mut by: BTreeMap<i32, usize> = BTreeMap::new();
    for &(_, asked) in kept.values() {
        *by.entry(asked).or_default() += 1;
    }
    let parts: Vec<String> = by.iter().map(|(a, n)| format!("{n} asked {a}, given {}", held_at(*a, max))).collect();
    format!(
        "title threads above normal (DILIH_TITLE_PRIORITY_MAX={}: live): {}",
        max.map_or("-".to_string(), |m| m.to_string()),
        if parts.is_empty() { "none".to_string() } else { parts.join("; ") }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Highest and above normal held at the cap, time critical kept, the
    /// rest unchanged; off, nothing changes.
    #[test]
    fn the_cap_holds_all_but_time_critical() {
        let asks = [-1, 0, 1, 2, 15];
        let held = |max| -> Vec<i32> { asks.iter().map(|&p| held_at(p, max)).collect() };
        assert_eq!(held(None), [-1, 0, 1, 2, 15]);
        assert_eq!(held(Some(0)), [-1, 0, 0, 0, 15]);
        assert_eq!(held(Some(1)), [-1, 0, 1, 1, 15]);
        assert_eq!(held(Some(-1)), [-1, -1, -1, -1, 15]);
    }

    /// The switch's text: unset or not a number off, numbers clamped to -1..2.
    #[test]
    fn the_switch_reads_a_clamped_number() {
        let cap = |t| match read(t) {
            0 => None,
            v => Some(v as i32 - 3),
        };
        assert_eq!(cap(None), None);
        assert_eq!(cap(Some("x")), None);
        assert_eq!(cap(Some("0")), Some(0));
        assert_eq!(cap(Some(" -1 ")), Some(-1));
        assert_eq!(cap(Some("7")), Some(2));
        assert_eq!(cap(Some("-9")), Some(-1));
    }

    /// A thread that asks above normal is kept by id and a change reaches it.
    #[cfg(windows)]
    #[test]
    fn a_kept_thread_takes_a_new_cap() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
        std::thread::spawn(|| {
            // SAFETY: plain calls on this thread.
            let me = unsafe { GetCurrentThread() };
            assert_eq!(give(me, 2), 2, "off: as asked");
            assert_eq!(line(None).matches("asked 2, given 2").count(), 1, "{}", line(None));
            apply(Some(0));
            // SAFETY: as above.
            assert_eq!(unsafe { GetThreadPriority(me) }, 0);
            apply(None);
            // SAFETY: as above.
            assert_eq!(unsafe { GetThreadPriority(me) }, 2);
            assert!(line(Some(0)).contains("given 0"), "{}", line(Some(0)));
        })
        .join()
        .unwrap();
    }
}
