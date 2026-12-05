//! (`DILIH_MAP_ONCE`) The texture pass's notes of a page-mapping copy recorded at its end.
//!
//! Every range a mapping change tells the GPU side of goes into the list the next texture pass
//! takes ([`super::remapped`]), under that list's lock, which DirectStorage's workers take for
//! every request they write. A copy of many ranges took it once a range (once a page in the
//! title's batches). Inside [`gathered`] the ranges are kept on the thread and go into the list
//! at its end, in order, under one taking of the lock. The caller runs [`gathered`] while it
//! still holds the change of mapping (`crate::Remapping`), so whenever the change is let go the
//! list holds every range it changed, as before. After readmet3xt-lab/foxhound 9d16e4d
//! (`VICTORY_MAP_ONCE`), itself after trustno1-coder/VIctory-NVIDIA 59605c93.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

thread_local! {
    /// The ranges kept while this thread is in [`gathered`]; `None` outside it.
    static KEPT: RefCell<Option<Vec<(usize, usize)>>> = const { RefCell::new(None) };
}

/// Since the last [`take_counts`]: ranges recorded at a gathering's end, and takes of the
/// list's lock they cost.
static COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Runs `f`, whose notes of changed title memory on this thread go into the texture pass's list
/// at its end (or a panic), under one taking of its lock. Inside another: as that one.
pub fn gathered<R>(f: impl FnOnce() -> R) -> R {
    /// At the end: what was kept, into the list.
    struct Flush;
    impl Drop for Flush {
        fn drop(&mut self) {
            if let Some(kept) = KEPT.with_borrow_mut(Option::take) {
                let (ranges, takes) = super::record_ranges(&kept);
                COUNTS[0].fetch_add(ranges, Relaxed);
                COUNTS[1].fetch_add(takes, Relaxed);
            }
        }
    }
    if KEPT.with_borrow(Option::is_some) {
        return f();
    }
    KEPT.with_borrow_mut(|kept| *kept = Some(Vec::new()));
    let _flush = Flush;
    f()
}

/// Kept for the end of this thread's [`gathered`], if it is in one.
pub(super) fn keep(at: usize, len: usize) -> bool {
    KEPT.with_borrow_mut(|kept| kept.as_mut().map(|kept| kept.push((at, len))).is_some())
}

/// Since the last call: ranges the gathered notes recorded, and the takes of the list's lock
/// they cost (one a range when not gathered).
pub fn take_counts() -> [u64; 2] {
    std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_only_inside_and_flushed_at_the_end() {
        assert!(!keep(0, 1), "outside: not kept");
        let inner = gathered(|| {
            assert!(keep(0x1000, 0x1000));
            // Nested: the same gathering.
            gathered(|| assert!(keep(0x2000, 0x1000)));
            KEPT.with_borrow(|k| k.as_ref().map(Vec::len))
        });
        assert_eq!(inner, Some(2), "the nested one kept into the outer");
        assert!(KEPT.with_borrow(Option::is_none), "nothing left kept after the end");
        assert!(!keep(0, 1));
    }

    #[test]
    fn flushed_on_a_panic() {
        let r = std::panic::catch_unwind(|| {
            gathered(|| {
                keep(0x1000, 0x1000);
                panic!("in a gathering");
            })
        });
        assert!(r.is_err());
        assert!(KEPT.with_borrow(Option::is_none));
    }
}
