//! A block of the hooked view heap in no view of the title's, kept as "none"
//! in the stubs' own entry (`DILIH_HEAP_WAY_NONE`; off unless `1` or
//! `verify`).
//!
//! A hooked store reads its block's entry in the cells' deltas: 0, ask; 1,
//! no view of ours, store at the title's address; else what to add for our
//! view. [`super::way`] never wrote 1, so a store into a block in no view
//! asked every time: through the stubs' slow path (`dilih_loader::heap_sites`,
//! `slow`: seven registers and all sixteen vector registers saved and put
//! back around the call), `resolve`, `way` and the memo
//! ([`super::noway`]). With the graphics heap as private write-watched memory
//! (`DILIH_HEAP_TWIN`, on by default) the view heap lies in it, in no view, so
//! that is every store: 0 ways found and some 123,000 asks a frame in run AO81
//! (measured, the hooks' line); `way` 0.91 ms a frame of the title's threads
//! by its own time, the slow path's share of their 4.8 ms in no module not
//! known (profile AO81).
//!
//! With `=1` a block found in no view ([`crate::inplace::NoPage::Uncovered`])
//! gets 1 in its entry, and the stubs store at the title's address with no
//! call. What changes is only whether they ask: the answer was 1 already, and
//! a store at the title's address is the title's own store, so no byte can go
//! anywhere else. (Were the entry wrong, a view of ours there, the store
//! would fault on a guarded block and be taken as a write no hook took,
//! [`super::guard_fault`]: on the hooks' line.)
//!
//! When the 1 goes: as the memo's answer, when the views' record changes at
//! the block ([`super::views_shown`]: its count moves, then 1 is taken back
//! to 0) and when what its addresses show goes ([`super::views_gone`], 0). A
//! 1 written after such a change began is taken back by the one who wrote it:
//! it reads the block's count again after the 1 is in (all `SeqCst`, so the
//! count moved before that read, and the writer sees it, or after it, and the
//! change's own clearing comes after the 1).
//!
//! `=verify`: the entry stays 0 and the stubs ask every time, the memo not
//! used; a shadow keeps what the entry would say, and each ask compares it
//! with the views' record ([`check`]). The line's "held" and "with a way" must
//! be 0 before `=1`.

use std::sync::atomic::{
    AtomicPtr, AtomicU8, AtomicU64,
    Ordering::{Acquire, Relaxed, Release, SeqCst},
};

pub(super) const OFF: u8 = 0;
pub(super) const ON: u8 = 1;
pub(super) const VERIFY: u8 = 2;

/// Not read yet.
const UNREAD: u8 = u8::MAX;
static MODE: AtomicU8 = AtomicU8::new(UNREAD);

/// The switch: [`OFF`], [`ON`] or [`VERIFY`], read once.
#[inline]
pub(super) fn mode() -> u8 {
    let m = MODE.load(Relaxed);
    if m != UNREAD {
        return m;
    }
    let m = parse(std::env::var("DILIH_HEAP_WAY_NONE").ok().as_deref());
    MODE.store(m, Relaxed);
    m
}

fn parse(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("1") => ON,
        Some(v) if v.eq_ignore_ascii_case("verify") => VERIFY,
        _ => OFF,
    }
}

#[cfg(test)]
pub(super) fn set_mode(m: u8) {
    MODE.store(m, Relaxed);
}

/// (`=verify`) Per block: 1 if the entry would say "none".
static SHADOW: AtomicPtr<AtomicU8> = AtomicPtr::new(std::ptr::null_mut());

/// Since the last line: blocks kept as none, taken back (a view told there),
/// 1s taken back by their writer (a change came meanwhile); asks compared
/// (`=verify`), of them kept none while a view held the page, and with a way
/// of ours.
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const KEPT: usize = 0;
const CLEARED: usize = 1;
const UNDONE: usize = 2;
const ASKS: usize = 3;
const HELD: usize = 4;
const WAYS: usize = 5;

/// A shadow for a heap of `blocks` blocks (one more, as the deltas'). Never
/// freed, as the cells' tables.
pub(super) fn made(blocks: usize) {
    let t: &'static [AtomicU8] = Box::leak((0..=blocks).map(|_| AtomicU8::new(0)).collect());
    SHADOW.store(t.as_ptr().cast_mut(), Release);
}

/// The cell `block` of the stubs' deltas, or of the shadow (`=verify`).
fn entry_u64(block: usize) -> Option<&'static AtomicU64> {
    let deltas = super::CELLS.deltas.load(Acquire);
    // SAFETY: the deltas are leaked, as long as the heap's blocks and one;
    // the caller's block lies in the heap.
    (!deltas.is_null()).then(|| unsafe { &*deltas.add(block) })
}

fn shadow(block: usize) -> Option<&'static AtomicU8> {
    let t = SHADOW.load(Acquire);
    // SAFETY: as the deltas.
    (!t.is_null()).then(|| unsafe { &*t.add(block) })
}

/// `block` was found in no view, asked after its count (`super::noway::count`)
/// was `count`: kept as none, unless the count moved meanwhile.
pub(super) fn found_uncovered(block: usize, count: u64) {
    if count == u64::MAX {
        return;
    }
    match mode() {
        ON => {
            let Some(entry) = entry_u64(block) else {
                return;
            };
            // (A way of ours found meanwhile by another thread stays.)
            if entry.compare_exchange(0, 1, SeqCst, SeqCst).is_err() {
                return;
            }
            if super::noway::count(block) != count {
                if entry.compare_exchange(1, 0, SeqCst, SeqCst).is_ok() {
                    COUNTS[UNDONE].fetch_add(1, Relaxed);
                }
                return;
            }
            COUNTS[KEPT].fetch_add(1, Relaxed);
        }
        VERIFY => {
            let Some(entry) = shadow(block) else {
                return;
            };
            entry.store(1, SeqCst);
            if super::noway::count(block) != count {
                entry.store(0, SeqCst);
                COUNTS[UNDONE].fetch_add(1, Relaxed);
                return;
            }
            COUNTS[KEPT].fetch_add(1, Relaxed);
        }
        _ => {}
    }
}

/// The views' record changed for blocks `[first, last)` (after their counts
/// moved): what was kept as none there is asked again.
pub(super) fn shown(first: usize, last: usize) {
    match mode() {
        ON => {
            for block in first..last {
                if let Some(entry) = entry_u64(block)
                    && entry.compare_exchange(1, 0, SeqCst, SeqCst).is_ok()
                {
                    COUNTS[CLEARED].fetch_add(1, Relaxed);
                }
            }
        }
        VERIFY => gone(first, last),
        _ => {}
    }
}

/// What the addresses of blocks `[first, last)` show went (`=verify`: the
/// shadow forgets, as the deltas do in [`super::views_gone`]).
pub(super) fn gone(first: usize, last: usize) {
    if mode() != VERIFY {
        return;
    }
    for block in first..last {
        if let Some(entry) = shadow(block)
            && entry.swap(0, SeqCst) != 0
        {
            COUNTS[CLEARED].fetch_add(1, Relaxed);
        }
    }
}

/// (`=verify`) What the views' record says of `block`'s page now, against
/// what the entry would: kept none while the record holds the page (`held`),
/// and while it gives a way of ours (`way`).
pub(super) fn check(block: usize, held: bool, way: bool) {
    if mode() != VERIFY {
        return;
    }
    COUNTS[ASKS].fetch_add(1, Relaxed);
    if shadow(block).is_some_and(|e| e.load(SeqCst) == 1) {
        if held {
            COUNTS[HELD].fetch_add(1, Relaxed);
        }
        if way {
            COUNTS[WAYS].fetch_add(1, Relaxed);
        }
    }
}

/// With the hooks' line: what was kept, per frame over `frames`.
pub(super) fn line(frames: f64) {
    let m = mode();
    if m == OFF {
        return;
    }
    let c: [f64; 6] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed) as f64 / frames);
    let name = if m == ON { "1" } else { "verify" };
    tracing::info!(
        "heap hooks, blocks in no view kept as none in the stubs' entry (DILIH_HEAP_WAY_NONE={name}) per frame: {:.2} kept, \
         {:.2} asked again (a view told there), {:.2} taken back at once (a change came meanwhile); verify: {:.0} asks compared, \
         kept none while a view held the page {:.2} (must be 0), of them with a way of ours {:.2} (must be 0)",
        c[KEPT],
        c[CLEARED],
        c[UNDONE],
        c[ASKS],
        c[HELD],
        c[WAYS]
    );
}

#[cfg(test)]
pub(super) fn counts() -> [u64; 6] {
    std::array::from_fn(|i| COUNTS[i].load(Relaxed))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Adopted, ONE};
    use super::super::{BLOCK, CELLS, SLOT, views_gone as hooks_views_gone, views_shown, way};
    use super::{OFF, ON, VERIFY, counts, parse, set_mode, shadow};
    use crate::inplace::{title_memory_view, views_gone};
    use std::sync::atomic::Ordering::{Acquire, SeqCst};

    const K64: usize = 64 << 10;
    const SECTION: usize = 0x5eed_0002;

    fn entry(block: usize) -> u64 {
        let deltas = CELLS.deltas.load(Acquire);
        // SAFETY: the adopted heap's deltas, block inside it.
        unsafe { (*deltas.add(block)).load(SeqCst) }
    }

    fn zero(blocks: usize) {
        let deltas = CELLS.deltas.load(Acquire);
        for block in 0..=blocks {
            // SAFETY: as above.
            unsafe { (*deltas.add(block)).store(0, SeqCst) };
        }
    }

    /// The mode is put back whatever the test does.
    struct Mode;
    impl Mode {
        fn set(m: u8) -> Mode {
            set_mode(m);
            Mode
        }
    }
    impl Drop for Mode {
        fn drop(&mut self) {
            set_mode(OFF);
        }
    }

    #[test]
    fn the_switch_reads_1_and_verify_only() {
        assert_eq!(parse(None), OFF);
        assert_eq!(parse(Some("0")), OFF);
        assert_eq!(parse(Some("1")), ON);
        assert_eq!(parse(Some(" verify ")), VERIFY);
        assert_eq!(parse(Some("VERIFY")), VERIFY);
        assert_eq!(parse(Some("2")), OFF);
    }

    /// Off: the entry stays 0 and every store asks, as before.
    #[test]
    fn off_keeps_nothing() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let _mode = Mode::set(OFF);
        let heap = 0x7ff4_5000_0000_usize;
        let _adopted = Adopted::new(heap, 4 * BLOCK / SLOT);
        zero(4);
        assert_eq!(way(1), 1);
        assert_eq!(entry(1), 0);
    }

    /// On: a block in no view gets 1, so the stubs ask no more; a view told
    /// there takes it back, and the next ask (in a view, no view of ours of
    /// its section) leaves it 0; the view gone, it is kept again.
    #[test]
    fn a_block_in_no_view_is_kept_none_until_a_view_is_told_there() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let _mode = Mode::set(ON);
        let heap = 0x7ff4_5100_0000_usize;
        let _adopted = Adopted::new(heap, 4 * BLOCK / SLOT);
        zero(4);
        assert_eq!(way(0), 1);
        assert_eq!((entry(0), entry(1)), (1, 0));
        assert_eq!(way(1), 1);
        assert_eq!(entry(1), 1);
        title_memory_view(heap, K64, SECTION, 0);
        assert_eq!((entry(0), entry(1)), (0, 1));
        // Held by a view, but no view of ours: no way, and not kept.
        assert_eq!(way(0), 1);
        assert_eq!(entry(0), 0);
        views_gone(heap, K64);
        assert_eq!(way(0), 1);
        assert_eq!(entry(0), 1);
    }

    /// A change of the views' record between the ask and the 1: the 1 is
    /// taken back by its writer.
    #[test]
    fn a_change_during_the_ask_takes_the_1_back() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let _mode = Mode::set(ON);
        let heap = 0x7ff4_5200_0000_usize;
        let _adopted = Adopted::new(heap, 4 * BLOCK / SLOT);
        zero(4);
        let before = counts()[2];
        let count = super::super::noway::count(2);
        // The record changes at block 2 after the count was read.
        views_shown(heap + 2 * BLOCK, K64);
        super::found_uncovered(2, count);
        assert_eq!(entry(2), 0);
        assert_eq!(counts()[2], before + 1);
        // A real way found meanwhile is left as it is.
        let deltas = CELLS.deltas.load(Acquire);
        // SAFETY: as above.
        unsafe { (*deltas.add(3)).store(0x1234_0000, SeqCst) };
        super::found_uncovered(3, super::super::noway::count(3));
        assert_eq!(entry(3), 0x1234_0000);
        hooks_views_gone(heap + 3 * BLOCK, K64);
        assert_eq!(entry(3), 0);
    }

    /// Verify: the entry stays 0, the shadow keeps what it would say, and an
    /// ask that finds the page held while the shadow says none is counted.
    #[test]
    fn verify_keeps_a_shadow_and_counts_what_it_got_wrong() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let _mode = Mode::set(VERIFY);
        let heap = 0x7ff4_5300_0000_usize;
        let _adopted = Adopted::new(heap, 4 * BLOCK / SLOT);
        zero(4);
        let held = counts()[4];
        assert_eq!(way(0), 1);
        assert_eq!(entry(0), 0);
        assert_eq!(shadow(0).unwrap().load(SeqCst), 1);
        // Asked again: the memo is not used, the record still says no view.
        assert_eq!(way(0), 1);
        assert_eq!(counts()[4], held);
        // A view told there takes the shadow back: nothing wrong.
        title_memory_view(heap, K64, SECTION, 0);
        assert_eq!(shadow(0).unwrap().load(SeqCst), 0);
        assert_eq!(way(0), 1);
        assert_eq!(counts()[4], held);
        // A shadow wrongly kept (as a bug would): counted.
        shadow(0).unwrap().store(1, SeqCst);
        assert_eq!(way(0), 1);
        assert_eq!(counts()[4], held + 1);
        views_gone(heap, K64);
        assert_eq!(shadow(0).unwrap().load(SeqCst), 0);
    }

    /// Views told and taken away at random over the heap, as in the memo's
    /// test: a block whose entry says none is in no view, every time.
    #[test]
    fn a_kept_none_holds_whatever_the_views_do() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let _mode = Mode::set(ON);
        let heap = 0x7ff4_5400_0000_usize;
        let blocks = 12;
        let _adopted = Adopted::new(heap, blocks * BLOCK / SLOT);
        zero(blocks);
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let (low, span) = (heap - 4 * K64, (blocks + 8) * K64);
        let mut kept = 0;
        for step in 0..4000 {
            match next(4) {
                0 => {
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
                if entry(block) == 1 {
                    kept += 1;
                    assert_eq!(
                        crate::inplace::beside_page_or_why(heap + block * BLOCK),
                        Err(crate::inplace::NoPage::Uncovered),
                        "step {step}: block {block} kept none, but a view holds it"
                    );
                }
            }
        }
        assert!(kept > 1000, "{kept}");
        views_gone(low, span + 8 * K64);
    }
}
