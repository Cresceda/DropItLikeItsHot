//! (`DILIH_VIEW_CACHE`) The views records name, in a table of the asking
//! thread's own.
//!
//! [`super::view_at`] takes the table of views' lock for reading at every
//! ask: all recording threads do so for every slot they make and for many
//! they check, and the title's threads take it to write when they make views
//! (AO136: 2.8 ms a frame of the list threads, half of it the lock's counter,
//! whose line the threads pass between them).
//!
//! What a record names does not change while it names anything:
//! - an entry of the table at a generation (kind 0) names the same view until
//!   the entry is forgotten (`super::forget`, which moves its generation on;
//!   only then is the entry made again for another view);
//! - a view of placed memory names an address and a shape, and shapes are
//!   only ever added.
//!
//! So an answer is kept with the count of forgets of its entry's group
//! ([`FORGOT`], one of [`GROUPS`] by the entry's number), read before the
//! table is: while the count is the same, no forget touched the entry since
//! the answer was read, and the answer stands. A forget counts after it moved
//! the generation, under the table's lock; whoever read the count before it
//! then either read the new generation (no view: nothing kept) or keeps an
//! answer whose count is old. Answers of placed views need no count.

use std::sync::atomic::{AtomicU64, Ordering};

use super::View;

/// Groups of entries with a count of forgets each.
const GROUPS: usize = 4096;

/// Per group of entries (`i % GROUPS`), how often an entry of it was forgotten.
static FORGOT: [AtomicU64; GROUPS] = [const { AtomicU64::new(0) }; GROUPS];

/// Places in a thread's table (direct mapped).
const SLOTS: usize = 1024;

/// An answer that needs no count.
const ALWAYS: u64 = u64::MAX;

struct Slot {
    words: (u32, u32),
    /// [`FORGOT`] of the entry's group when the answer was read ([`ALWAYS`]
    /// for a placed view); 0 with nothing here.
    count: u64,
    view: View,
}

thread_local! {
    static TABLE: std::cell::RefCell<Vec<Slot>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn place(i: u32, generation: u32) -> usize {
    let h = (u64::from(generation) << 32 | u64::from(i)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (h >> 50) as usize % SLOTS
}

/// Entry `i` was forgotten (called under the table's write lock, after its
/// generation moved on).
pub(super) fn forgot(i: u32) {
    FORGOT[i as usize % GROUPS].fetch_add(1, Ordering::Release);
}

/// The count to keep an answer of record words (`i`, `generation`) with, read
/// before the table is.
#[inline]
pub(super) fn count_before(i: u32, placed: bool) -> u64 {
    if placed { ALWAYS } else { FORGOT[i as usize % GROUPS].load(Ordering::Acquire) + 1 }
}

/// What this thread read for (`i`, `generation`), if it still stands.
#[inline]
pub(super) fn get(i: u32, generation: u32) -> Option<View> {
    TABLE.with_borrow(|t| {
        let s = t.get(place(i, generation))?;
        if s.words != (i, generation) || s.count == 0 {
            return None;
        }
        (s.count == ALWAYS || s.count == FORGOT[i as usize % GROUPS].load(Ordering::Acquire) + 1).then(|| s.view.clone())
    })
}

/// Keeps `view`, read for (`i`, `generation`) with `count` ([`count_before`]).
pub(super) fn put(i: u32, generation: u32, count: u64, view: &View) {
    TABLE.with_borrow_mut(|t| {
        if t.is_empty() {
            t.resize_with(SLOTS, || Slot { words: (0, 0), count: 0, view: View::Constant(0, 0) });
        }
        t[place(i, generation)] = Slot { words: (i, generation), count, view: view.clone() };
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer stands until its entry (or one of its group) is forgotten;
    /// a placed view's stands for good; another generation is not found.
    #[test]
    fn an_answer_goes_with_a_forget_of_its_entry() {
        let (i, g) = (77_001, 5);
        let view = View::Constant(0x1000, 256);
        assert!(get(i, g).is_none());
        let count = count_before(i, false);
        put(i, g, count, &view);
        assert_eq!(get(i, g), Some(view.clone()));
        assert!(get(i, g + 1).is_none());
        forgot(i + GROUPS as u32);
        assert!(get(i, g).is_none());
        put(i, g, count_before(i, false), &view);
        assert_eq!(get(i, g), Some(view.clone()));
        let placed = View::Constant(0x2000, 512);
        put(9, 1 << 31, count_before(9, true), &placed);
        forgot(9);
        assert_eq!(get(9, 1 << 31), Some(placed));
    }
}
