//! A list's dynamic slots given back under one hold of the heap's slot lock
//! (`DILIH_RELEASE_BATCH=1`; off by default, a hold per range, as before).
//!
//! Off by default since AO21 (the three draw shortcuts off) brought the deck's
//! balusters back to shaded wood; the batch gives back what the ranges one by
//! one do (tested), so only the timing differs. No verify mode: nothing it
//! answers differs to compare.
//!
//! Why: a list gives back every table it made when its submission has run
//! (`crate::draw::State::tables_done`), each range on its own: the title
//! heaps' lock and the heap's dynamic-slot lock taken once per range, 13,000
//! and more a frame, while the threads translating lists take the same slot
//! lock for every table they make ([`HostHeap::dynamic`]). Now a list's
//! ranges go back by heap, the heaps' lock taken once and the slot lock once
//! per heap.
//!
//! Why that is the same: the slots given back, the free count and the
//! too-long mark end as the ranges given back one by one leave them
//! ([`give_back`], tested against that); nothing else is done under the lock
//! (what a slot keeps is let go of when the slot is made again, not here).

use super::HostHeap;

/// Whether a list's dynamic slots go back under one hold of the lock
/// (`DILIH_RELEASE_BATCH=1`; unset: a hold per range, as before).
pub(crate) fn release_batch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("DILIH_RELEASE_BATCH"))
}

/// Marks the slots of `ranges` (first, count; heap indices, slots from
/// `count` on dynamic) free in `taken` (the `dynamic` slots' marks), as
/// [`HostHeap::release`] does for each range in turn. Returns how many were
/// taken and are free now, and whether any range lay in the dynamic slots
/// (which marks the too-long search answer stale).
fn give_back(taken: &mut [bool], count: u32, dynamic: u32, ranges: impl IntoIterator<Item = (u32, u32)>) -> (u32, bool) {
    let (mut given, mut any) = (0u32, false);
    for (first, n) in ranges {
        let Some(at) = first.checked_sub(count) else {
            continue;
        };
        let end = at.saturating_add(n).min(dynamic) as usize;
        if let Some(slots) = taken.get_mut(at as usize..end) {
            given += slots.iter().filter(|taken| **taken).count() as u32;
            any = true;
            slots.fill(false);
        }
    }
    (given, any)
}

impl HostHeap {
    /// Gives back the dynamic slot ranges `ranges` (first, count: indices
    /// [`HostHeap::dynamic`] returned) under one hold of the lock, as
    /// [`HostHeap::release`] for each.
    pub(crate) fn release_all(&self, ranges: impl IntoIterator<Item = (u32, u32)>) {
        use std::sync::atomic::Ordering::Relaxed;
        let mut guard = self.next.lock().unwrap_or_else(|e| e.into_inner());
        let (given, any) = give_back(&mut guard.1, self.count, self.dynamic, ranges);
        if any {
            self.free.fetch_add(given, Relaxed);
            self.too_long.store(u32::MAX, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::give_back;

    /// One range at a time, as `HostHeap::release` gives it back.
    fn one_by_one(taken: &mut [bool], count: u32, dynamic: u32, ranges: &[(u32, u32)]) -> (u32, bool) {
        let (mut given, mut any) = (0, false);
        for &(first, n) in ranges {
            let Some(at) = first.checked_sub(count) else { continue };
            let end = (at + n).min(dynamic) as usize;
            if let Some(slots) = taken.get_mut(at as usize..end) {
                given += slots.iter().filter(|t| **t).count() as u32;
                any = true;
                slots.fill(false);
            }
        }
        (given, any)
    }

    /// Ranges given back together leave the slots, the count given and the
    /// stale mark as the same ranges given back one by one: overlapping and
    /// repeated ranges, ranges below the dynamic slots, past their end and
    /// across it, and empty ones.
    #[test]
    fn a_batch_gives_back_what_the_ranges_one_by_one_give_back() {
        const COUNT: u32 = 100;
        const DYNAMIC: u32 = 300;
        let mut seed = 0x2545_F491_4F6C_DD1D_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..500 {
            let start: Vec<bool> = (0..DYNAMIC).map(|_| next() % 3 != 0).collect();
            let ranges: Vec<(u32, u32)> = (0..(next() % 12))
                .map(|_| {
                    let first = (next() % u64::from(COUNT + DYNAMIC + 40)) as u32;
                    (first, (next() % 40) as u32)
                })
                .collect();
            let (mut a, mut b) = (start.clone(), start);
            let batch = give_back(&mut a, COUNT, DYNAMIC, ranges.iter().copied());
            let single = one_by_one(&mut b, COUNT, DYNAMIC, &ranges);
            assert_eq!(batch, single, "round {round}: {ranges:?}");
            assert_eq!(a, b, "round {round}: {ranges:?}");
        }
    }

    #[test]
    fn nothing_in_the_dynamic_slots_leaves_the_mark() {
        let mut taken = vec![true; 8];
        assert_eq!(give_back(&mut taken, 16, 8, [(3, 4), (2, 1)]), (0, false));
        assert_eq!(give_back(&mut taken, 16, 8, []), (0, false));
        assert!(taken.iter().all(|t| *t));
        assert_eq!(give_back(&mut taken, 16, 8, [(18, 2), (19, 2), (23, 9)]), (4, true));
        assert_eq!(taken, [true, true, false, false, false, true, true, false]);
    }
}
