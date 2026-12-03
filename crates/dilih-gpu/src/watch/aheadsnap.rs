//! (CPU round 2) The page ranges the submission's asking stands for ([`super::Ahead`]), searched
//! by halving and read without the journal's lock. Both off by default, until a run of the title
//! has tried them.
//!
//! Every look whether a copy has anything new (`Shadow::nothing_new`, some 11,000 a frame, nine in
//! ten of them finding nothing) asks whether one of those ranges holds the copy's range: under the
//! journal's read lock, which all the refreshing threads take at once, and by a walk over every
//! range. Here:
//!
//! - `DILIH_AHEAD_SEARCH=1`: the ranges by their starts, with the furthest end so far, so whether
//!   one holds a range is found by halving ([`Sorted`]; the journal's own search is the same). The
//!   same answers as the walk. [`Held`] does it for `super::ask_rest` too.
//! - `DILIH_CLEAN_SNAP=1` (with `DILIH_CLEAN_STAMP=1` and `DILIH_CLEAN_STAMP_JOURNAL=1`): a clean
//!   stamp the journal gave is checked against the ranges as a thread last read them, read again
//!   (under the lock, once) only when they changed ([`GEN`], raised under the journal's write lock
//!   whenever they change). The answer is the one the locked check gives at the moment the number
//!   was read: the ranges are read first and the blocks' numbers after, as there.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

/// Page ranges `[a, b)` by their starts, with, for each, the furthest end of it and those before it.
#[derive(Debug, Default)]
pub(super) struct Sorted {
    ranges: Vec<(usize, usize)>,
    most: Vec<usize>,
}

impl Sorted {
    pub(super) fn new(mut ranges: Vec<(usize, usize)>) -> Sorted {
        ranges.sort_unstable();
        let mut most = 0;
        let most = ranges
            .iter()
            .map(|r| {
                most = most.max(r.1);
                most
            })
            .collect();
        Sorted { ranges, most }
    }

    /// Whether one of the ranges holds pages `[first, last)`: of those that start at `first` or
    /// before, the furthest end reaches `last` (that range holds it).
    pub(super) fn holds(&self, first: usize, last: usize) -> bool {
        let n = self.ranges.partition_point(|r| r.0 <= first);
        n > 0 && self.most[n - 1] >= last
    }
}

/// Whether the journal's ranges are searched by halving (`DILIH_AHEAD_SEARCH=1`; else walked).
pub(super) fn search() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_AHEAD_SEARCH").is_ok_and(|v| v.trim() == "1"))
}

/// `DILIH_CLEAN_SNAP=1` (see the module), and only where its answers are asked for: with the
/// journal's stamps on (else nothing is kept for it).
pub(super) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_CLEAN_SNAP").is_ok_and(|v| v.trim() == "1") && crate::copystep::clean_stamp_journal())
}

/// Raised, under the journal's write lock, whenever its ranges change.
pub(super) static GEN: AtomicU64 = AtomicU64::new(1);

/// The ranges changed (the caller holds the journal's write lock).
pub(super) fn changed() {
    GEN.fetch_add(1, SeqCst);
}

thread_local! {
    /// The number and the ranges this thread last read.
    static SEEN: std::cell::RefCell<(u64, Option<Arc<Sorted>>)> = const { std::cell::RefCell::new((0, None)) };
}

/// Whether the ranges the submission's asking stands for hold pages `[first, last)`, as they are
/// now; `read` gives them with their number, under the journal's lock (called only when they
/// changed since this thread last read them).
pub(super) fn holds_now(first: usize, last: usize, read: impl FnOnce() -> (u64, Option<Arc<Sorted>>)) -> bool {
    let now = GEN.load(SeqCst);
    SEEN.with(|seen| {
        let mut seen = seen.borrow_mut();
        if seen.0 != now {
            *seen = read();
        }
        seen.1.as_ref().is_some_and(|s| s.holds(first, last))
    })
}

/// (`super::ask_rest`) Ranges held so far: those the asking had, searched by halving, and those
/// added one by one since. Not `searched`: all of them walked, as before.
pub(super) struct Held {
    had: Sorted,
    added: Vec<(usize, usize)>,
}

impl Held {
    pub(super) fn new(had: Vec<(usize, usize)>, searched: bool) -> Held {
        if searched { Held { had: Sorted::new(had), added: Vec::new() } } else { Held { had: Sorted::default(), added: had } }
    }

    pub(super) fn holds(&self, first: usize, last: usize) -> bool {
        self.had.holds(first, last) || self.added.iter().any(|&(a, b)| a <= first && last <= b)
    }

    pub(super) fn push(&mut self, range: (usize, usize)) {
        self.added.push(range);
    }

    pub(super) fn into_vec(self) -> Vec<(usize, usize)> {
        let mut all = self.had.ranges;
        all.extend(self.added);
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small deterministic generator (no crate for it).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self, below: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % below as u64) as usize
        }
    }

    fn walk(ranges: &[(usize, usize)], first: usize, last: usize) -> bool {
        ranges.iter().any(|&(a, b)| a <= first && last <= b)
    }

    #[test]
    fn halving_answers_as_the_walk_does() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for round in 0..400 {
            let n = rng.next(40);
            let ranges: Vec<(usize, usize)> = (0..n)
                .map(|_| {
                    let a = rng.next(1000);
                    (a, a + 1 + rng.next(if round % 2 == 0 { 30 } else { 300 }))
                })
                .collect();
            let sorted = Sorted::new(ranges.clone());
            for _ in 0..200 {
                let first = rng.next(1100);
                let last = first + 1 + rng.next(60);
                assert_eq!(sorted.holds(first, last), walk(&ranges, first, last), "{ranges:?} [{first}, {last})");
            }
        }
    }

    #[test]
    fn nested_and_overlapping_ranges_are_found() {
        // A long range early, short ones inside it and after: the furthest end is the long one's.
        let s = Sorted::new(vec![(50, 60), (0, 100), (10, 20), (120, 130), (125, 140)]);
        assert!(s.holds(55, 99));
        assert!(s.holds(0, 100));
        assert!(!s.holds(0, 101));
        assert!(s.holds(126, 140));
        assert!(!s.holds(119, 125));
        assert!(!s.holds(100, 101));
        assert!(!Sorted::new(Vec::new()).holds(0, 1));
    }

    #[test]
    fn the_journal_ranges_answer_alike_searched_or_walked() {
        use super::super::Ahead;
        let mut rng = Rng(0x2545_f491_4f6c_dd1d);
        for _ in 0..200 {
            let ranges: Vec<(usize, usize)> = (0..rng.next(30))
                .map(|_| {
                    let a = rng.next(500);
                    (a, a + 1 + rng.next(80))
                })
                .collect();
            let (mut searched, mut walked) = (Ahead::new(), Ahead::new());
            searched.set_with(ranges.clone(), true);
            walked.set_with(ranges.clone(), false);
            for _ in 0..100 {
                let first = rng.next(600);
                let last = first + 1 + rng.next(40);
                assert_eq!(searched.holds(first, last), walked.holds(first, last));
                assert_eq!(searched.holds(first, last), walk(&ranges, first, last));
            }
        }
    }

    /// The journal's own check and the one without its lock, over the journal as it is set here:
    /// alike while the ranges stand, alike after a block of the range is noted, alike once the
    /// asking ends.
    #[test]
    fn a_stamp_checked_without_the_lock_answers_as_with_it() {
        use super::super::{BLOCK_SEQ, PAGE, bump_block, journal_mut, journal_still_clean, journal_still_clean_snap};
        // Far above any address a test copy uses.
        let base = 0x7000_0000_0000usize / PAGE;
        let page = |p: usize| (base + p) * PAGE;
        let locked = |a: usize, b: usize, n: u64| {
            let (first, last) = (a / PAGE, b.div_ceil(PAGE));
            let j = super::super::journal();
            j.ahead.holds(first, last) && super::super::blocks_unchanged_since(a, b, n)
        };
        journal_mut().ahead.set(vec![(base, base + 10), (base + 20, base + 40)]);
        let n = BLOCK_SEQ.load(SeqCst);
        for (a, b) in [(page(0), page(10)), (page(2) + 7, page(3)), (page(9), page(21)), (page(25), page(40)), (page(39), page(41))] {
            assert_eq!(journal_still_clean_snap(a, b, n), locked(a, b, n), "{a:#x}..{b:#x}");
            assert_eq!(journal_still_clean_snap(a, b, n), journal_still_clean(a, b, n));
        }
        assert!(journal_still_clean_snap(page(21), page(30), n));
        // A block of the range noted after the stamp: no longer clean, either way.
        bump_block(base + 25);
        assert!(!journal_still_clean_snap(page(21), page(30), n));
        assert!(!locked(page(21), page(30), n));
        assert!(journal_still_clean_snap(page(30), page(40), n));
        // The asking ends: nothing stands, the thread reads that at once.
        journal_mut().ahead.clear();
        assert!(!journal_still_clean_snap(page(30), page(40), n));
        assert!(!locked(page(30), page(40), n));
    }

    #[test]
    fn held_finds_what_it_had_and_what_was_added() {
        for searched in [false, true] {
            let mut held = Held::new(vec![(100, 200), (0, 10)], searched);
            assert!(held.holds(150, 160));
            assert!(!held.holds(300, 310));
            held.push((300, 320));
            assert!(held.holds(300, 310));
            let mut all = held.into_vec();
            all.sort_unstable();
            assert_eq!(all, [(0, 10), (100, 200), (300, 320)]);
        }
    }

    #[test]
    fn a_thread_reads_the_ranges_again_only_when_their_number_moved() {
        use std::cell::Cell;
        // (Whatever this thread read before.)
        changed();
        let reads = Cell::new(0);
        let snap = Arc::new(Sorted::new(vec![(0, 10)]));
        let read = || {
            reads.set(reads.get() + 1);
            (GEN.load(SeqCst), Some(snap.clone()))
        };
        assert!(holds_now(2, 5, read));
        assert!(holds_now(2, 5, read));
        assert!(!holds_now(20, 25, read));
        assert_eq!(reads.get(), 1);
        changed();
        let emptied = || {
            reads.set(reads.get() + 1);
            (GEN.load(SeqCst), None)
        };
        // The number moved: read again, and the ranges are gone.
        assert!(!holds_now(2, 5, emptied));
        assert_eq!(reads.get(), 2);
    }
}
