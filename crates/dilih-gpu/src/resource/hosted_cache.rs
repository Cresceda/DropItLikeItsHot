//! (`DILIH_HOSTED_LEAN`) Which host copy a title texture has, in a table of
//! the asking thread's own.
//!
//! The recording threads ask "which host copy is this texture's?" for the
//! memo of table entries and for every state change a list records
//! (`crate::host::HostList::transition`). Each ask took the texture's lock
//! and cloned and dropped its copy's reference count: lines that all threads
//! pass between them, since every draw reads the same few textures (AO136:
//! `resource::hosted` 3.2 ms a frame, 39 % of it the count, 38 % the lock).
//!
//! An answer is kept with [`super::changes`] read before the lock was taken
//! (every change of any host copy counts there, after it is made, under the
//! texture's lock), and handed out while that count is the same: no copy
//! changed since, so this one is still the texture's. It is handed out only
//! to an ask in the same moment (`crate::host::moment`) as the texture's
//! last use, so the use is noted already and nothing here writes: what lets
//! idle copies go reads that note under the lock, and an ask the moment
//! after takes the lock and notes it as before.

/// Places in the table (direct mapped).
const SLOTS: usize = 1024;

#[derive(Clone, Copy, Default)]
struct Slot {
    this: usize,
    /// [`super::changes`] before the answer was looked up.
    changes: u64,
    /// The host copy's address (`Arc::as_ptr`); 0: nothing here.
    copy: usize,
}

thread_local! {
    static TABLE: std::cell::RefCell<Vec<Slot>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn place(this: usize) -> usize {
    ((this as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 50) as usize % SLOTS
}

/// The host copy of `this` this thread found, if no host copy changed since.
#[inline]
pub(super) fn get(this: usize) -> Option<usize> {
    let changes = super::changes();
    TABLE.with_borrow(|t| {
        let s = t.get(place(this))?;
        (s.this == this && s.copy != 0 && s.changes == changes).then_some(s.copy)
    })
}

/// `copy` was `this`'s host copy, looked up after [`super::changes`] read
/// `changes`.
pub(super) fn put(this: usize, changes: u64, copy: usize) {
    TABLE.with_borrow_mut(|t| {
        if t.is_empty() {
            t.resize(SLOTS, Slot::default());
        }
        t[place(this)] = Slot { this, changes, copy };
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer stands while no host copy changed, and only for its texture.
    #[test]
    fn an_answer_goes_with_any_change() {
        let this = 0x5_0000_1230;
        let before = super::super::changes();
        put(this, before, 0xabc0);
        // (Other tests may change copies meanwhile: then a miss, never another answer.)
        assert!(matches!(get(this), Some(0xabc0) | None));
        assert_eq!(get(this + 8), None);
        super::super::made::changed();
        assert_eq!(get(this), None);
    }
}
