//! Blocks of the hooked view heap known to be in no view of the title's
//! (`DILIH_HEAP_WAY_MEMO`, on unless `0`).
//!
//! A hooked store whose block has no way to our view known (its delta 0)
//! calls [`super::resolve`]. Where the heap lies in memory no view of the
//! title's holds, there is none to find, nothing is noted, and every store
//! asked again: 163,000 a frame in run AO73, none found, each taking the
//! mapping lock for reading ([`crate::watch::title_memory_reading`]: with
//! `DILIH_MAP_LOCK_FINE=1` one mutex for all, taken twice) and the views'
//! lock with a search of their map ([`crate::inplace::beside_page`]): some
//! 20 ms a frame of the title's threads, most of it waiting for each other.
//!
//! What the answer depends on: a page is in no view while the last view that
//! begins at or below it does not hold it ([`crate::inplace::NoPage::Uncovered`]).
//! That changes only when a view that holds it is told
//! ([`crate::inplace::title_memory_view`]) or when that last view goes and
//! one below it held the page (views told overlapping:
//! [`crate::inplace::exposed`]); both call [`super::views_shown`] for those
//! addresses under the views' lock, which counts the blocks' changes here.
//! A block found uncovered keeps the count it had before it was asked; it is
//! answered from that while the count is the same and no change of mapping
//! is under way ([`crate::watch::changes`] even and the same before and
//! after): the answer the lock and the search would give at that moment,
//! since no change of mapping is under way and the views' record says the
//! same of the page. (The store is made after the answer either way: before,
//! too, the reading lock was let go when `resolve` returned.) Anything else
//! (a change under way, a block in a view, a count moved) asks as before.

use std::sync::atomic::{
    AtomicPtr, AtomicU64,
    Ordering::{Acquire, Release, SeqCst},
};

/// Whether the memo is used.
pub(super) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_HEAP_WAY_MEMO"))
}

/// Per block of the hooked heap: how often the views' record changed there.
static COUNTS: AtomicPtr<AtomicU64> = AtomicPtr::new(std::ptr::null_mut());
/// Per block: 1 + the count at which it was found in no view (0: not found).
static UNCOVERED: AtomicPtr<AtomicU64> = AtomicPtr::new(std::ptr::null_mut());

/// Tables for a heap of `blocks` blocks (one more: as the deltas'), before
/// the cells say its length. Never freed, as the cells' tables.
pub(super) fn made(blocks: usize) {
    let table = || -> *mut AtomicU64 {
        let t: &'static [AtomicU64] = Box::leak((0..=blocks).map(|_| AtomicU64::new(0)).collect());
        t.as_ptr().cast_mut()
    };
    COUNTS.store(table(), Release);
    UNCOVERED.store(table(), Release);
}

/// Block `block` of the heap (inside its length) is known to be in no view now.
#[inline]
pub(super) fn known(block: usize) -> bool {
    let (counts, uncovered) = (COUNTS.load(Acquire), UNCOVERED.load(Acquire));
    if counts.is_null() || !on() {
        return false;
    }
    let before = crate::watch::changes();
    if !before.is_multiple_of(2) {
        return false;
    }
    // SAFETY: tables as long as the heap's blocks (and one), leaked.
    let (count, found) = unsafe { ((*counts.add(block)).load(Acquire), (*uncovered.add(block)).load(Acquire)) };
    found == count.wrapping_add(1) && crate::watch::changes() == before
}

/// The count of `block`, to be read before its views are asked.
#[inline]
pub(super) fn count(block: usize) -> u64 {
    let counts = COUNTS.load(Acquire);
    if counts.is_null() {
        return u64::MAX;
    }
    // SAFETY: as in `known`. (`SeqCst`: `super::keepnone` reads it again
    // after its store of a 1.)
    unsafe { (*counts.add(block)).load(SeqCst) }
}

/// `block` was found in no view, asked after its count was `count`.
#[inline]
pub(super) fn found_uncovered(block: usize, count: u64) {
    let uncovered = UNCOVERED.load(Acquire);
    if uncovered.is_null() || count == u64::MAX {
        return;
    }
    // SAFETY: as in `known`.
    unsafe { (*uncovered.add(block)).store(count.wrapping_add(1), Release) };
}

/// The views' record changed for blocks `[first, last)` of the heap.
pub(super) fn changed(first: usize, last: usize) {
    let counts = COUNTS.load(Acquire);
    if counts.is_null() {
        return;
    }
    for block in first..last {
        // SAFETY: as in `known`; the caller cuts the range to the heap.
        unsafe { (*counts.add(block)).fetch_add(1, SeqCst) };
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Adopted, ONE};
    use super::super::{BLOCK, SLOT, way};
    use super::known;
    use crate::inplace::{NoPage, beside_page_or_why, title_memory_view, views_gone};

    const K64: usize = 64 << 10;
    /// A section no view of ours is made of (`crate::inplace::beside` finds none).
    const SECTION: usize = 0x5eed_0001;

    fn uncovered(page: usize) -> bool {
        beside_page_or_why(page) == Err(NoPage::Uncovered)
    }

    /// A block found in no view is answered so until a view that holds it
    /// is told, or one goes that let a lower one (told overlapping) hold it.
    #[test]
    fn a_block_in_no_view_is_asked_again_once_a_view_holds_it() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let heap = 0x7ff4_1000_0000_usize;
        let _adopted = Adopted::new(heap, 8 * BLOCK / SLOT);
        assert_eq!(way(0), 1);
        assert!(known(0) && !known(1));
        assert_eq!(way(1), 1);
        assert!(known(1));
        // A view at block 0: asked again there, not at block 1.
        title_memory_view(heap, K64, SECTION, 0);
        assert!(!known(0) && known(1));
        // In a view, but no view of ours of its section: no way, not known.
        assert_eq!(way(0), 1);
        assert!(!known(0) && !uncovered(heap));
        views_gone(heap, K64);
        assert_eq!(way(0), 1);
        assert!(known(0));
        // Views told overlapping: a big one, then a small one inside it.
        title_memory_view(heap - K64, 4 * K64, SECTION, 0);
        title_memory_view(heap + K64, K64, SECTION, 0x10_0000);
        assert!(!known(0) && !known(1) && !known(2));
        // Block 2's view is the small one, which does not hold it.
        assert_eq!(way(2), 1);
        assert!(known(2) && uncovered(heap + 2 * K64));
        // The small one goes: the big one holds blocks 1 and 2 again.
        views_gone(heap + K64, K64);
        assert!(!known(1) && !known(2));
        assert!(!uncovered(heap + 2 * K64));
        views_gone(heap - K64, 8 * K64);
    }

    /// Views told and taken away at random, overlapping or not, over the
    /// heap: a block answered as in no view is in none, every time.
    #[test]
    fn what_is_known_of_blocks_in_no_view_holds_whatever_the_views_do() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let heap = 0x7ff4_2000_0000_usize;
        let blocks = 12;
        let _adopted = Adopted::new(heap, blocks * BLOCK / SLOT);
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let (low, span) = (heap - 4 * K64, (blocks + 8) * K64);
        let mut answered = 0;
        for step in 0..4000 {
            match next(4) {
                0 => {
                    // Sometimes not on 64 KiB: the page is held but not as a page.
                    let at = low + next(span / K64) * K64 + if next(8) == 0 { 4096 } else { 0 };
                    title_memory_view(at, (1 + next(4)) * K64, SECTION + next(3), (step * K64) as u64);
                }
                1 => views_gone(low + next(span / 4096) * 4096, (1 + next(6)) * K64 / 2),
                _ => {
                    let block = next(blocks);
                    assert_eq!(way(block), 1);
                }
            }
            for block in 0..blocks {
                if known(block) {
                    answered += 1;
                    assert!(uncovered(heap + block * BLOCK), "step {step}: block {block} known in no view, but a view holds it");
                }
            }
        }
        assert!(answered > 1000, "{answered}");
        views_gone(low, span + 8 * K64);
    }

    /// The way of a block of the hooked heap that no view holds, asked from
    /// `threads` threads at once, as the title's threads ask it at each
    /// store: before (the mapping lock, `DILIH_MAP_LOCK_FINE=1`'s or the
    /// whole one, and the views' search, every time) and now. SYNTHETIC: a
    /// heap of 64 blocks and 256 views below it of fake addresses; ns a call
    /// as each thread sees it (wall time over its calls), on whatever else
    /// this PC is doing.
    #[test]
    fn contention_of_asking_for_a_way_synthetic() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let heap = 0x7ff4_4000_0000_usize;
        let blocks = 64;
        let _adopted = Adopted::new(heap, blocks * BLOCK / SLOT);
        let below = heap - 1024 * K64;
        for k in 0..256 {
            title_memory_view(below + 2 * k * K64, K64, SECTION, (k * K64) as u64);
        }
        fn before(block: usize, fine: bool) -> u64 {
            let page = super::super::heap().0 + block * BLOCK;
            let _reading = if fine {
                Ok(crate::watch::fine::read(0, usize::MAX))
            } else {
                Err(crate::watch::title_memory_reading())
            };
            match crate::inplace::beside_page(page) {
                Some((ours, _)) => ours.wrapping_sub(page) as u64,
                None => 1,
            }
        }
        let calls = 40_000;
        let time = |threads: usize, f: &(dyn Fn(usize) -> u64 + Sync)| -> f64 {
            let started = std::time::Instant::now();
            std::thread::scope(|s| {
                for t in 0..threads {
                    s.spawn(move || {
                        for i in 0..calls {
                            assert_eq!(f((i * 7 + t * 13) % blocks), 1);
                        }
                    });
                }
            });
            // (Each thread's calls take this long one after another: the wall
            // time over one thread's calls.)
            started.elapsed().as_nanos() as f64 / calls as f64
        };
        for threads in [1, 4, 8] {
            let fine = time(threads, &|b| before(b, true));
            let whole = time(threads, &|b| before(b, false));
            let now = time(threads, &way);
            println!(
                "SYNTHETIC way to our view of a block in no view, {threads} threads: before {fine:.0} ns a call per thread \
                 (DILIH_MAP_LOCK_FINE=1 lock), {whole:.0} ns (whole lock); now {now:.0} ns"
            );
        }
        views_gone(below, 1024 * K64);
    }
}
