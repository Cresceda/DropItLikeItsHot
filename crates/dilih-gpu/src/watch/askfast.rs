//! (`DILIH_ASK_FAST=1|verify`, live; off unless set) The submission's write-watch asking
//! ([`super::ask_once`]) asks the kernel without the reset; a helper thread resets behind it.
//! Ported from Darner's `askfast.rs` (`DARNER_ASK_FAST`).
//!
//! **Why.** `GetWriteWatch(WRITE_WATCH_FLAG_RESET)` clears the dirty bit of every page it finds
//! written, and every processor the process runs on must then forget those pages: the caller
//! interrupts them all and spins until each answers. With the title keeping every processor
//! busy that costs 70-105 us a call (Darner's measures); a call without the reset makes no round
//! of interrupts. AO207: 1.97 ms a frame of `NtGetWriteWatch` on the submitting thread.
//!
//! **What changes.** Under a submission's asking (a [`Scope`] on its thread) every kernel call
//! asks `GetWriteWatch(0)`: which pages were written since their last reset. What it finds is
//! noted in the journal under the asking's number exactly as before. The ranges where it found
//! pages are handed to `dilih-ask-reset`, which asks them again WITH the reset, each range held
//! in [`super::ASKING`] from before its call until its answer is in the journal, and notes what
//! it finds under a number of its own ([`super::reset_now`]). Its queue full, the submitting
//! thread resets them itself.
//!
//! **Why no write is missed.** A write's dirty bit is cleared only by a resetting call, and every
//! resetting call (any thread's `writes`, the askings, the helper) notes what it found under a
//! number drawn after its call, holding the range throughout: exactly the rule every asking
//! already keeps. A call without the reset clears nothing, so it can only add notes: a page it
//! names was written (its bit is set), and noting it makes copies take it again, which is always
//! allowed. So take a write W to page p and a copy C that took p under number s:
//! 1. p's bit is still set when an asking looks: a find-only call names it (noted under a number
//!    after the call), or a resetting call does (the same);
//! 2. a resetting call cleared it after W: that call noted p under h, drawn after the call, so
//!    after W. C took p under s drawn before W (else it read p after W and has W) so s < h, and
//!    C takes p again.
//!
//! What it costs: a page stays dirty until the helper resets it, and an asking in between names
//! it again, so a copy may take it once more (correct; rare, the helper resets right after).
//!
//! **`=verify`.** Each call asks without the reset, then with it (the range held, so nothing else
//! resets in between), and the resetting call's answer is used. Counted: pages the find-only call
//! named that the resetting call did not (**must be 0**), and those only the resetting call named
//! (written between the two, found by the next asking either way).
//!
//! Live: read once as a submission's asking begins; an asking begun under one value ends under it.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Instant;

pub(super) const OFF: u64 = 0;
pub(super) const ON: u64 = 1;
pub(super) const VERIFY: u64 = 2;

fn read(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        Some("1") | Some("on") => ON,
        Some("verify") | Some("check") => VERIFY,
        _ => OFF,
    }
}

static S: crate::live::Switch = crate::live::Switch::new("DILIH_ASK_FAST", read);

thread_local! {
    /// While a submission's asking runs on this thread: its mode and the page ranges
    /// (64 KiB pages, first and past the last) where find-only calls found pages.
    static SCOPE: std::cell::RefCell<Option<(u64, Vec<(usize, usize)>)>> = const { std::cell::RefCell::new(None) };
}

/// A submission's asking on this thread, until [`Scope::found`] or dropped.
pub(super) struct Scope(bool);

impl Scope {
    pub(super) fn begin() -> Scope {
        let mode = S.get();
        if mode == OFF {
            return Scope(false);
        }
        SCOPE.with(|s| *s.borrow_mut() = Some((mode, Vec::new())));
        Scope(true)
    }

    /// The ranges to reset behind it.
    pub(super) fn found(self) -> Vec<(usize, usize)> {
        if !self.0 {
            return Vec::new();
        }
        SCOPE.with(|s| s.borrow_mut().take()).map(|(_, found)| found).unwrap_or_default()
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        if self.0 {
            SCOPE.with(|s| *s.borrow_mut() = None);
        }
    }
}

/// How a kernel call on this thread asks now: [`OFF`] (with the reset), [`ON`] (find only),
/// [`VERIFY`] (both).
pub(super) fn how() -> u64 {
    SCOPE.with(|s| s.borrow().as_ref().map_or(OFF, |s| s.0))
}

/// A find-only call found pages in `[first, last)` (64 KiB pages, inside the one reservation it
/// asked about).
pub(super) fn found_at(first: usize, last: usize) {
    SCOPE.with(|s| {
        if let Some((_, found)) = s.borrow_mut().as_mut() {
            found.push((first, last));
        }
    });
}

/// Ranges waiting for the helper; at most [`MOST`].
static PENDING: (Mutex<Vec<(usize, usize)>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());
const MOST: usize = 1 << 15;

/// Hands `ranges` to the helper (started the first time), which calls `reset` with them; gives
/// them back if its queue is full or it could not be started (the caller resets them itself).
pub(super) fn queue(ranges: Vec<(usize, usize)>, reset: fn(Vec<(usize, usize)>)) -> Result<(), Vec<(usize, usize)>> {
    if ranges.is_empty() {
        return Ok(());
    }
    static STARTED: OnceLock<bool> = OnceLock::new();
    let started = *STARTED.get_or_init(|| {
        std::thread::Builder::new()
            .name("dilih-ask-reset".into())
            .spawn(move || {
                loop {
                    let batch = {
                        let mut pending = PENDING.0.lock().unwrap_or_else(|e| e.into_inner());
                        while pending.is_empty() {
                            pending = PENDING.1.wait(pending).unwrap_or_else(|e| e.into_inner());
                        }
                        std::mem::take(&mut *pending)
                    };
                    let began = Instant::now();
                    count(C_HELPER_RANGES, batch.len() as u64);
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| reset(batch)));
                    count(C_HELPER_ROUNDS, 1);
                    count(C_HELPER_NS, began.elapsed().as_nanos() as u64);
                }
            })
            .map_err(|error| tracing::warn!(%error, "DILIH_ASK_FAST: the write-watch resetter could not be started; the submitting thread resets"))
            .is_ok()
    });
    if !started {
        return Err(ranges);
    }
    let mut pending = PENDING.0.lock().unwrap_or_else(|e| e.into_inner());
    if pending.len() + ranges.len() > MOST {
        return Err(ranges);
    }
    pending.extend(ranges);
    drop(pending);
    PENDING.1.notify_one();
    Ok(())
}

/// The helper's calls for `ranges`: ranges that overlap made one (they share a page, so they lie
/// in the same reservation, which each of their find-only calls asked about whole); each call
/// with the ranges it stands for (asked one by one if the joined call is refused).
pub(super) fn group(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize, Vec<(usize, usize)>)> {
    ranges.retain(|r| r.0 < r.1);
    ranges.sort_unstable();
    ranges.dedup();
    let mut out: Vec<(usize, usize, Vec<(usize, usize)>)> = Vec::new();
    for (a, b) in ranges {
        match out.last_mut() {
            Some(last) if a < last.1 => {
                last.1 = last.1.max(b);
                last.2.push((a, b));
            }
            _ => out.push((a, b, vec![(a, b)])),
        }
    }
    out
}

/// Of sorted `a` and `b`: how many only in `a`, how many only in `b`.
pub(super) fn differ(a: &[usize], b: &[usize]) -> (usize, usize) {
    let (mut only_a, mut only_b, mut i, mut k) = (0, 0, 0, 0);
    while i < a.len() || k < b.len() {
        match (a.get(i), b.get(k)) {
            (Some(x), Some(y)) if x == y => (i, k) = (i + 1, k + 1),
            (Some(x), Some(y)) if x < y => (only_a, i) = (only_a + 1, i + 1),
            (Some(_), Some(_)) | (None, Some(_)) => (only_b, k) = (only_b + 1, k + 1),
            (Some(_), None) => (only_a, i) = (only_a + 1, i + 1),
            (None, None) => break,
        }
    }
    (only_a, only_b)
}

/// The submitting thread's find-only calls and their ns; the ranges queued; reset inline (queue
/// full); the helper's rounds, ranges, ns; verify: calls checked, pages only the find-only call
/// named (must be 0), pages only the resetting one named.
const C_FIND: usize = 0;
const C_FIND_NS: usize = 1;
const C_QUEUED: usize = 2;
const C_INLINE: usize = 3;
const C_HELPER_ROUNDS: usize = 4;
const C_HELPER_RANGES: usize = 5;
const C_HELPER_NS: usize = 6;
const C_CHECKED: usize = 7;
const C_ONLY_FAST: usize = 8;
const C_ONLY_RESET: usize = 9;
const COUNTS_N: usize = 10;
static COUNTS: [AtomicU64; COUNTS_N] = [const { AtomicU64::new(0) }; COUNTS_N];
/// Pages only the find-only call named, since the start.
static ONLY_FAST_EVER: AtomicU64 = AtomicU64::new(0);

fn count(i: usize, n: u64) {
    COUNTS[i].fetch_add(n, Relaxed);
}

/// A find-only call of `ns`.
pub(super) fn found_call(ns: u64) {
    count(C_FIND, 1);
    count(C_FIND_NS, ns);
}

/// (Verify) The find-only call named `find`, the resetting call right after it `reset` (4 KiB
/// page addresses, in order).
pub(super) fn checked(find: &[usize], reset: &[usize]) {
    count(C_CHECKED, 1);
    let (only_fast, only_reset) = differ(find, reset);
    count(C_ONLY_FAST, only_fast as u64);
    count(C_ONLY_RESET, only_reset as u64);
    if only_fast > 0 && ONLY_FAST_EVER.fetch_add(only_fast as u64, Relaxed) < 16 {
        tracing::warn!(only_fast, "DILIH_ASK_FAST=verify: the find-only call named pages the resetting call right after it did not (MUST NOT HAPPEN)");
    }
}

/// `n` ranges queued to the helper, or (`inline`) reset by the submitting thread.
pub(super) fn handed(n: usize, inline: bool) {
    count(if inline { C_INLINE } else { C_QUEUED }, n as u64);
    line_if_due();
}

/// The line, when 5 s have gone by since the last.
fn line_if_due() {
    static DUE: AtomicU64 = AtomicU64::new(0);
    static START: OnceLock<Instant> = OnceLock::new();
    static FRAME: AtomicU64 = AtomicU64::new(0);
    let ms = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let due = DUE.load(Relaxed);
    if ms < due || DUE.compare_exchange(due, ms + 5000, Relaxed, Relaxed).is_err() {
        return;
    }
    let frame = crate::frame::current();
    let frames = frame.saturating_sub(FRAME.swap(frame, Relaxed));
    let counts: [u64; COUNTS_N] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    if due == 0 || frames == 0 {
        return;
    }
    tracing::info!("{}", text(S.get(), &counts, frames as f64, ONLY_FAST_EVER.load(Relaxed)));
}

fn text(mode: u64, c: &[u64; COUNTS_N], frames: f64, ever: u64) -> String {
    let n = |v: u64| v as f64 / frames;
    let ms = |ns: u64| ns as f64 / 1e6 / frames;
    format!(
        "asking without the reset (DILIH_ASK_FAST={}), per frame over 5 s: {:.1} find-only kernel calls ({:.2} ms) found pages; {:.1} ranges \
         reset behind on the helper, {:.1} by the submitting thread (queue full); helper {:.1} rounds, {:.1} ranges, {:.2} ms; verify: {:.1} calls \
         checked, {:.1} pages named only by the find-only call ({} since the start; MUST BE 0), {:.1} only by the resetting call (written between)",
        match mode {
            ON => "1",
            VERIFY => "verify",
            _ => "0",
        },
        n(c[C_FIND]),
        ms(c[C_FIND_NS]),
        n(c[C_QUEUED]),
        n(c[C_INLINE]),
        n(c[C_HELPER_ROUNDS]),
        n(c[C_HELPER_RANGES]),
        ms(c[C_HELPER_NS]),
        n(c[C_CHECKED]),
        n(c[C_ONLY_FAST]),
        ever,
        n(c[C_ONLY_RESET]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_read_as_modes() {
        assert_eq!(read(None), OFF);
        assert_eq!(read(Some("0")), OFF);
        assert_eq!(read(Some("1")), ON);
        assert_eq!(read(Some(" verify ")), VERIFY);
    }

    #[test]
    fn only_overlapping_ranges_are_joined() {
        // 10-12 and 11-14 share page 11 (one reservation); 14-15 only touches 11-14: apart.
        let g = group(vec![(14, 15), (11, 14), (10, 12), (10, 12), (20, 20)]);
        let spans: Vec<(usize, usize)> = g.iter().map(|&(a, b, _)| (a, b)).collect();
        assert_eq!(spans, vec![(10, 14), (14, 15)]);
        assert_eq!(g[0].2, vec![(10, 12), (11, 14)]);
    }

    #[test]
    fn the_two_answers_are_told_apart_page_by_page() {
        assert_eq!(differ(&[1, 3, 5, 9], &[1, 2, 5, 9, 11]), (1, 2));
        assert_eq!(differ(&[], &[]), (0, 0));
        assert_eq!(differ(&[4], &[]), (1, 0));
    }

    #[test]
    fn a_scope_asks_by_its_mode_and_ends_with_it() {
        assert_eq!(how(), OFF);
        crate::live::set_for_test("DILIH_ASK_FAST", Some("1"));
        let scope = Scope::begin();
        // A value changed while the asking runs does not change it.
        crate::live::set_for_test("DILIH_ASK_FAST", Some("verify"));
        assert_eq!(how(), ON);
        found_at(3, 5);
        assert_eq!(scope.found(), vec![(3, 5)]);
        assert_eq!(how(), OFF);
        crate::live::set_for_test("DILIH_ASK_FAST", None);
        assert!(!Scope::begin().0);
    }

    /// Found without the reset, a page stays written for the kernel (found again) until the
    /// helper's reset, which notes it once more; `verify` answers as the resetting call does.
    #[test]
    fn found_pages_stay_dirty_until_reset_behind_and_are_noted() {
        use super::super::{Asking, PAGE, journal, kernel_written, next_asking, reset_now};
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(p, 0);
        let first = p / PAGE;
        let written = |w: Option<Vec<(usize, u16)>>| w.expect("watched").into_iter().map(|w| w.0).collect::<Vec<_>>();
        // SAFETY: committed pages of ours.
        unsafe { ((p + PAGE + 8) as *mut u8).write(1) };
        crate::live::set_for_test("DILIH_ASK_FAST", Some("1"));
        let scope = Scope::begin();
        {
            let _held = Asking::hold(first, first + 4);
            assert_eq!(written(kernel_written(first, first + 4)), [first + 1]);
            assert_eq!(written(kernel_written(first, first + 4)), [first + 1], "not reset: found again");
        }
        let found = scope.found();
        assert_eq!(found, [(first + 1, first + 2), (first + 1, first + 2)]);
        crate::live::set_for_test("DILIH_ASK_FAST", None);
        let before = next_asking();
        reset_now(found);
        assert!(journal().written.get(&(first + 1)).is_some_and(|&n| n > before), "the helper's reset noted it");
        {
            let _held = Asking::hold(first, first + 4);
            assert!(written(kernel_written(first, first + 4)).is_empty(), "reset");
        }
        // Verify: both calls, the resetting one's answer, nothing named by the first alone.
        // SAFETY: as above.
        unsafe { ((p + 3 * PAGE) as *mut u8).write(1) };
        let ever = ONLY_FAST_EVER.load(Relaxed);
        crate::live::set_for_test("DILIH_ASK_FAST", Some("verify"));
        let scope = Scope::begin();
        {
            let _held = Asking::hold(first, first + 4);
            assert_eq!(written(kernel_written(first, first + 4)), [first + 3]);
            assert!(written(kernel_written(first, first + 4)).is_empty(), "verify resets");
        }
        assert!(scope.found().is_empty());
        crate::live::set_for_test("DILIH_ASK_FAST", None);
        assert_eq!(ONLY_FAST_EVER.load(Relaxed), ever);
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }
}
