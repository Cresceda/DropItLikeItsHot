//! A list's dynamic slots taken 32 at a time and handed to its small tables
//! from there (`DILIH_DYNAMIC_SLAB=1`; off by default: a search under the
//! heap's slot lock for every table, as before).
//!
//! Why: every table a list makes afresh, and every root view it binds as a
//! one-slot table, asked the heap for its slots ([`HostHeap::dynamic`]):
//! the heap's one slot lock and a search of its slot marks, for each of the
//! 10,000 and more tables a frame, from 8 to 12 translating threads at once.
//! A table of fewer than 32 slots now takes them from a run of 32 the list
//! took before, without the lock; the run is held by the list and given back
//! whole with its other slots when its submission has run.
//!
//! What differs: which slots a table is made in, and that a list holds up to
//! 31 slots it never made a table in until it is done (at most a few
//! thousand of the 262,144 with every list in the air holding a part-used
//! run). A table of 32 slots or more, or one asked for when no run of 32 is
//! free, takes its own slots as before. The slots stay the list's alone
//! until given back, as before, so nothing else can make or read them.
//!
//! [`HostHeap::dynamic`]: crate::descriptor::host::HostHeap::dynamic

/// Whether small tables take their slots from a run the list holds
/// (`DILIH_DYNAMIC_SLAB=1`).
pub(super) fn dynamic_slab() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_DYNAMIC_SLAB").is_some_and(|v| v == "1"))
}

/// The run of dynamic slots a list hands its small tables from.
#[derive(Default)]
pub(super) struct Slab {
    /// The title heap the run is of (0: none).
    heap: usize,
    /// Its next slot, and how many are left from there.
    next: u32,
    left: u32,
    /// Slots asked for since the list began, from a run or not (for the
    /// check that a bind taken as the same took none).
    pub(super) takes: u64,
}

impl Slab {
    /// The slots of a run.
    pub(super) const SIZE: u32 = 32;

    /// `n` consecutive dynamic slots of the title heap `heap` for a table:
    /// the first's index. With `on`, a table of fewer than [`Slab::SIZE`]
    /// takes them from the run (a new run asked of `quick` when the run has
    /// too few left); else, or when no run is to be had, `slow` is asked for
    /// `n`. What is taken from the heap is put in `held` (title heap, first,
    /// count) for the list to give back.
    pub(super) fn take(
        &mut self,
        on: bool,
        heap: usize,
        n: u32,
        quick: impl FnOnce(u32) -> Option<u32>,
        slow: impl FnOnce(u32) -> Option<u32>,
        held: &mut Vec<(usize, u32, u32)>,
    ) -> Option<u32> {
        self.takes += 1;
        if on && n > 0 && n < Self::SIZE {
            if self.heap == heap && self.left >= n {
                let first = self.next;
                self.next += n;
                self.left -= n;
                return Some(first);
            }
            if let Some(first) = quick(Self::SIZE) {
                held.push((heap, first, Self::SIZE));
                self.heap = heap;
                self.next = first + n;
                self.left = Self::SIZE - n;
                return Some(first);
            }
        }
        let first = slow(n)?;
        held.push((heap, first, n));
        Some(first)
    }
}

#[cfg(test)]
mod tests {
    use super::Slab;
    use std::cell::RefCell;

    /// A heap of dynamic slots that hands out runs in order.
    struct Heap {
        next: RefCell<u32>,
        end: u32,
    }

    impl Heap {
        fn take(&self, n: u32) -> Option<u32> {
            let mut next = self.next.borrow_mut();
            (*next + n <= self.end).then(|| {
                *next += n;
                *next - n
            })
        }
    }

    /// Small tables share a run, never overlap, stay inside what the list
    /// holds; a big one, another heap's, or one past a full heap takes its
    /// own; with the switch off every table takes its own.
    #[test]
    fn tables_from_a_run_stay_inside_it_and_apart() {
        let heap = Heap { next: RefCell::new(1000), end: 1000 + 70 };
        let mut slab = Slab::default();
        let mut held = Vec::new();
        let mut tables: Vec<(usize, u32, u32)> = Vec::new();
        for &(h, n) in &[(7usize, 5u32), (7, 20), (7, 7), (7, 1), (7, 40), (9, 3), (7, 2), (9, 30), (9, 1)] {
            let first = slab.take(true, h, n, |k| heap.take(k), |k| heap.take(k), &mut held);
            if let Some(first) = first {
                tables.push((h, first, n));
            }
        }
        assert_eq!(slab.takes, 9);
        // 7: a run 1000..1032 (5, 20, 7) and, used up, the next (1, then 2
        // after the others); 40 does not fit at all; 9: no room for a run,
        // so 3 and 1 take their own, and 30 finds no room.
        assert_eq!(held, vec![(7, 1000, 32), (7, 1032, 32), (9, 1064, 3), (9, 1067, 1)]);
        assert_eq!(
            tables,
            vec![(7, 1000, 5), (7, 1005, 20), (7, 1025, 7), (7, 1032, 1), (9, 1064, 3), (7, 1033, 2), (9, 1067, 1)]
        );
        for (i, a) in tables.iter().enumerate() {
            assert!(held.iter().any(|h| h.0 == a.0 && h.1 <= a.1 && a.1 + a.2 <= h.1 + h.2), "{a:?} outside what is held");
            for b in &tables[i + 1..] {
                assert!(a.1 + a.2 <= b.1 || b.1 + b.2 <= a.1, "{a:?} and {b:?} overlap");
            }
        }

        let heap = Heap { next: RefCell::new(0), end: 100 };
        let (mut slab, mut held) = (Slab::default(), Vec::new());
        assert_eq!(slab.take(false, 7, 3, |k| heap.take(k), |k| heap.take(k), &mut held), Some(0));
        assert_eq!(slab.take(false, 7, 3, |k| heap.take(k), |k| heap.take(k), &mut held), Some(3));
        assert_eq!(held, vec![(7, 0, 3), (7, 3, 3)]);
    }
}
