//! (`DILIH_CHECK_SPLIT=1`) Who makes the looks and who stands for the watch's locks: the second
//! line of the split, `check split, who`.
//!
//! - **By caller.** The place that asked for the look says so on its thread just before
//!   ([`at`]): in front of a submission's steps (`Batch::refresh_front`), at a flush
//!   (`Batch::flush_all`), each either by the submitting thread alone (256 spans or fewer: one
//!   after the other, before any thread is woken) or handed to all the refreshing threads;
//!   one copy before shaders are given a range of it (`Batch::flush_one`); the ranges of
//!   `DILIH_REFRESH_PAGES`; ahead of the writes (`Batch::refresh_ahead`). With each: how many
//!   found nothing new.
//! - **By thread.** The submitting thread, the heap mirror's, the refresh helpers
//!   (`dilih-wide-N`), the relay and landing threads, the list threads, other threads of ours,
//!   the title's (every thread not named `dilih...`).
//! - **Again.** Each copy keeps its last look (frame, a hash of the range, the answer) in one
//!   word: a look of the same range earlier in the same frame, or as the copy's last look in an
//!   earlier frame, is counted, with how many were clean both times. Those are the looks a note
//!   "clean since" can answer (`DILIH_LOOK_GEN`); a range looked at twice in a frame is a
//!   repeat a caller could leave out.
//! - **Waits by thread.** The four waits of the first line, by the kind of thread that stood.
//!
//! Counted only with the switch on; a look answered by its stamp (`DILIH_LOOK_GEN=1`) is not a
//! look and is in that switch's own line.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{GUARDS, HOLD, JOURNAL_READ, JOURNAL_WRITE, on};

/// The places that look ([`at`]).
pub(crate) const AT_OTHER: usize = 0;
pub(crate) const AT_FRONT_FEW: usize = 1;
pub(crate) const AT_FRONT_MANY: usize = 2;
pub(crate) const AT_FLUSH_FEW: usize = 3;
pub(crate) const AT_FLUSH_MANY: usize = 4;
pub(crate) const AT_FLUSH_ONE: usize = 5;
pub(crate) const AT_RUNS: usize = 6;
pub(crate) const AT_AHEAD: usize = 7;
const SITES: usize = 8;
const SITE_NAMES: [&str; SITES] = [
    "elsewhere",
    "in front of a submission's steps, by the submitting thread alone",
    "in front of the steps, handed to the refreshing threads",
    "at a flush, by the submitting thread alone",
    "at a flush, handed to the refreshing threads",
    "one copy before shaders get it",
    "the ranges of DILIH_REFRESH_PAGES",
    "ahead of writes",
];

/// The kinds of thread.
const T_SUBMIT: usize = 0;
const T_HEAP: usize = 1;
const T_WIDE: usize = 2;
const T_RELAY: usize = 3;
const T_LIST: usize = 4;
const T_OURS: usize = 5;
const T_TITLE: usize = 6;
const KINDS: usize = 7;
const KIND_NAMES: [&str; KINDS] = [
    "the submitting thread",
    "the heap mirror's",
    "refresh helpers",
    "relay and landing",
    "list threads",
    "other threads of ours",
    "the title's threads",
];

/// A copy's last look against this one.
const R_FIRST: usize = 0;
const R_FRAME_SAME: usize = 1;
const R_FRAME_SAME_CLEAN: usize = 2;
const R_FRAME_OTHER: usize = 3;
const R_EARLIER_SAME: usize = 4;
const R_EARLIER_SAME_CLEAN: usize = 5;
const R_EARLIER_OTHER: usize = 6;
const REPEATS: usize = 7;

/// Looks, their nanoseconds, those that found nothing new.
static BY_SITE: [[AtomicU64; 3]; SITES] = [const { [const { AtomicU64::new(0) }; 3] }; SITES];
/// Looks and their nanoseconds.
static BY_KIND: [[AtomicU64; 2]; KINDS] = [const { [const { AtomicU64::new(0) }; 2] }; KINDS];
/// Per wait (`super::HOLD` to `super::GUARDS`) and kind of thread: waits, nanoseconds.
static WAITS: [[[AtomicU64; 2]; KINDS]; 4] = [const { [const { [const { AtomicU64::new(0) }; 2] }; KINDS] }; 4];
static AGAIN: [AtomicU64; REPEATS] = [const { AtomicU64::new(0) }; REPEATS];

thread_local! {
    /// The place this thread's next looks are made for.
    static SITE: Cell<usize> = const { Cell::new(AT_OTHER) };
    /// This thread's kind (`usize::MAX`: not looked up yet).
    static KIND: Cell<usize> = const { Cell::new(usize::MAX) };
}

/// The looks this thread makes from now on are made for `site`.
#[inline]
pub(crate) fn at(site: usize) {
    if on() {
        SITE.with(|s| s.set(site.min(SITES - 1)));
    }
}

/// The kind of a thread of this name.
fn kind_of(name: Option<&str>) -> usize {
    match name {
        Some(n) if n.contains("submit") => T_SUBMIT,
        Some(n) if n.contains("heap-mirror") => T_HEAP,
        Some(n) if n.starts_with("dilih-wide") || n.starts_with("dilih-fanout") => T_WIDE,
        Some(n) if n.contains("relay") || n.contains("land") => T_RELAY,
        Some(n) if n.starts_with("dilih-list") => T_LIST,
        Some(n) if n.starts_with("dilih") => T_OURS,
        _ => T_TITLE,
    }
}

fn kind() -> usize {
    KIND.with(|k| {
        if k.get() == usize::MAX {
            k.set(kind_of(std::thread::current().name()));
        }
        k.get()
    })
}

/// A look of this thread took `ns` and found nothing new (`clean`) or not.
pub(super) fn looked(ns: u64, clean: bool) {
    let site = &BY_SITE[SITE.with(Cell::get)];
    site[0].fetch_add(1, Relaxed);
    site[1].fetch_add(ns, Relaxed);
    site[2].fetch_add(u64::from(clean), Relaxed);
    let kind = &BY_KIND[kind()];
    kind[0].fetch_add(1, Relaxed);
    kind[1].fetch_add(ns, Relaxed);
}

/// This thread stood `ns` for lock `what`.
pub(super) fn waited(what: usize, ns: u64) {
    let w = &WAITS[what.min(GUARDS)][kind()];
    w[0].fetch_add(1, Relaxed);
    w[1].fetch_add(ns, Relaxed);
}

/// The word a copy keeps of a look: the frame (20 bits), a hash of the range (41 bits), the
/// answer, and a bit that says there was one.
fn word(frame: u64, from: usize, to: usize, clean: bool) -> u64 {
    let h = (from as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (to as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    (frame & 0xF_FFFF) << 44 | ((h ^ (h >> 29)) & ((1 << 41) - 1)) << 3 | u64::from(clean) << 1 | 1
}

/// Which count a look falls under, after the copy's last one (`old`, 0: none), and whether
/// both were clean.
fn against(old: u64, new: u64) -> (usize, bool) {
    if old & 1 == 0 {
        return (R_FIRST, false);
    }
    let same_frame = old >> 44 == new >> 44;
    let same_range = (old >> 3) & ((1 << 41) - 1) == (new >> 3) & ((1 << 41) - 1);
    let both = old & new & 2 != 0;
    match (same_frame, same_range) {
        (true, true) => (R_FRAME_SAME, both),
        (true, false) => (R_FRAME_OTHER, false),
        (false, true) => (R_EARLIER_SAME, both),
        (false, false) => (R_EARLIER_OTHER, false),
    }
}

/// A copy (its word `last`) was looked at over `[from, to)` and found clean or not.
#[inline]
pub(crate) fn repeat(last: &AtomicU64, from: usize, to: usize, clean: bool) {
    if !on() {
        return;
    }
    let new = word(crate::frame::current(), from, to, clean);
    let (which, both) = against(last.swap(new, Relaxed), new);
    AGAIN[which].fetch_add(1, Relaxed);
    if both {
        AGAIN[which + 1].fetch_add(1, Relaxed);
    }
}

pub(super) type Taken = ([[u64; 3]; SITES], [[u64; 2]; KINDS], [[[u64; 2]; KINDS]; 4], [u64; REPEATS]);

pub(super) fn take() -> Taken {
    (
        std::array::from_fn(|s| std::array::from_fn(|i| BY_SITE[s][i].swap(0, Relaxed))),
        std::array::from_fn(|k| std::array::from_fn(|i| BY_KIND[k][i].swap(0, Relaxed))),
        std::array::from_fn(|w| std::array::from_fn(|k| std::array::from_fn(|i| WAITS[w][k][i].swap(0, Relaxed)))),
        std::array::from_fn(|i| AGAIN[i].swap(0, Relaxed)),
    )
}

/// The line's text: everything per frame; what is nothing is left out.
pub(super) fn text((sites, kinds, waits, again): &Taken, frames: f64) -> String {
    let n = |v: u64| v as f64 / frames;
    let ms = |ns: u64| ns as f64 / 1e6 / frames;
    let by_site: Vec<String> = (0..SITES)
        .filter(|&s| sites[s][0] != 0)
        .map(|s| {
            format!(
                "{} {:.0} in {:.2} ms ({:.0} % found nothing new)",
                SITE_NAMES[s],
                n(sites[s][0]),
                ms(sites[s][1]),
                sites[s][2] as f64 * 100.0 / sites[s][0] as f64
            )
        })
        .collect();
    let by_kind: Vec<String> =
        (0..KINDS).filter(|&k| kinds[k][0] != 0).map(|k| format!("{} {:.0} in {:.2} ms", KIND_NAMES[k], n(kinds[k][0]), ms(kinds[k][1]))).collect();
    let wait = |w: usize| -> String {
        let by: Vec<String> =
            (0..KINDS).filter(|&k| waits[w][k][0] != 0).map(|k| format!("{} {:.1} in {:.2} ms", KIND_NAMES[k], n(waits[w][k][0]), ms(waits[w][k][1]))).collect();
        if by.is_empty() { "none".into() } else { by.join(", ") }
    };
    let none = |v: Vec<String>| if v.is_empty() { "none".to_string() } else { v.join("; ") };
    format!(
        "check split, who (DILIH_CHECK_SPLIT=1, {frames:.0} frames), per frame: looks by caller: {}; looks by thread: {}; a copy looked at again: the same range \
         earlier in the frame {:.0} ({:.0} clean both times), another range earlier in the frame {:.0}, the same range as its last look in an earlier \
         frame {:.0} ({:.0} clean both times), another range than its last look {:.0}, a first look {:.0}; waits for the watch's locks by thread: another \
         thread's asking: {}; the journal read: {}; the journal written: {}; the guards: {}",
        none(by_site),
        none(by_kind),
        n(again[R_FRAME_SAME]),
        n(again[R_FRAME_SAME_CLEAN]),
        n(again[R_FRAME_OTHER]),
        n(again[R_EARLIER_SAME]),
        n(again[R_EARLIER_SAME_CLEAN]),
        n(again[R_EARLIER_OTHER]),
        n(again[R_FIRST]),
        wait(HOLD),
        wait(JOURNAL_READ),
        wait(JOURNAL_WRITE),
        wait(GUARDS),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_are_told_apart_by_kind() {
        assert_eq!(kind_of(Some("dilih-submit")), T_SUBMIT);
        assert_eq!(kind_of(Some("dilih-heap-mirror")), T_HEAP);
        assert_eq!(kind_of(Some("dilih-wide-3")), T_WIDE);
        assert_eq!(kind_of(Some("dilih-relay")), T_RELAY);
        assert_eq!(kind_of(Some("dilih-list-0")), T_LIST);
        assert_eq!(kind_of(Some("dilih-standby")), T_OURS);
        assert_eq!(kind_of(Some("RenderThread")), T_TITLE);
        assert_eq!(kind_of(None), T_TITLE);
    }

    #[test]
    fn a_look_is_told_from_the_copys_last() {
        let first = word(7, 0x1000, 0x3000, true);
        assert_eq!(against(0, first), (R_FIRST, false));
        // The same range later in the frame: clean both times, or not.
        assert_eq!(against(first, word(7, 0x1000, 0x3000, true)), (R_FRAME_SAME, true));
        assert_eq!(against(first, word(7, 0x1000, 0x3000, false)), (R_FRAME_SAME, false));
        assert_eq!(against(first, word(7, 0x1000, 0x4000, true)), (R_FRAME_OTHER, false));
        // A later frame.
        assert_eq!(against(first, word(8, 0x1000, 0x3000, true)), (R_EARLIER_SAME, true));
        assert_eq!(against(word(7, 0x1000, 0x3000, false), word(8, 0x1000, 0x3000, true)), (R_EARLIER_SAME, false));
        assert_eq!(against(first, word(8, 0x2000, 0x3000, true)), (R_EARLIER_OTHER, false));
        // The frame's number wraps at 20 bits and is still told apart from the one before.
        assert_eq!(against(word(0xF_FFFF, 1, 2, true), word(0x10_0000, 1, 2, true)), (R_EARLIER_SAME, true));
    }

    #[test]
    fn the_line_names_callers_threads_repeats_and_waits() {
        let mut sites = [[0u64; 3]; SITES];
        sites[AT_FRONT_MANY] = [54_000, 30_000_000, 51_300];
        sites[AT_FLUSH_FEW] = [20_000, 40_000_000, 15_000];
        let mut kinds = [[0u64; 2]; KINDS];
        kinds[T_SUBMIT] = [20_000, 40_000_000];
        kinds[T_WIDE] = [54_000, 30_000_000];
        let mut waits = [[[0u64; 2]; KINDS]; 4];
        waits[HOLD][T_HEAP] = [150, 30_000_000];
        waits[GUARDS][T_TITLE] = [400, 25_000_000];
        let again = [100, 3_000, 2_500, 400, 60_000, 55_000, 500];
        let line = text(&(sites, kinds, waits, again), 10.0);
        assert!(line.contains("in front of the steps, handed to the refreshing threads 5400 in 3.00 ms (95 % found nothing new)"), "{line}");
        assert!(line.contains("at a flush, by the submitting thread alone 2000 in 4.00 ms (75 % found nothing new)"), "{line}");
        assert!(line.contains("looks by thread: the submitting thread 2000 in 4.00 ms; refresh helpers 5400 in 3.00 ms"), "{line}");
        assert!(line.contains("the same range earlier in the frame 300 (250 clean both times), another range earlier in the frame 40"), "{line}");
        assert!(line.contains("in an earlier frame 6000 (5500 clean both times), another range than its last look 50, a first look 10"), "{line}");
        assert!(line.contains("another thread's asking: the heap mirror's 15.0 in 3.00 ms; the journal read: none"), "{line}");
        assert!(line.contains("the guards: the title's threads 40.0 in 2.50 ms"), "{line}");
        assert!(!line.contains("ahead of writes"), "{line}");
    }
}
