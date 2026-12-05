//! (`DILIH_TABLE_MEMO_DIRECT=1`, live; off unless `1`) The table memo (`DILIH_TABLE_MEMO`) kept
//! in a fixed table of the translating thread's, a slot per entry's hash, in place of each
//! list's growing map.
//!
//! After Darner (tyr0nsur/Darner, `draw.rs` `SameEntryCache`: 512 slots a thread, keyed by the
//! list's epoch).
//!
//! **Why.** Each list's `entry_memo` map grows from nothing in every long recording (up to 65,536
//! entries) and is probed 140,000-170,000 times a frame: AO207 on the translating threads,
//! `reserve_rehash` 2.11 ms a frame, `get_mut` 2.18, `insert` 0.63.
//!
//! **Exact.** A list's epoch comes from one counter for all lists (`host::next_epoch`) and is new
//! at every change, so an entry kept with epoch `e` can only be found by the list that has `e`
//! now, with nothing changed since: the map's own condition for a hit, which still asks
//! `Remembered::stands` after. Two entries with one slot: the later stays, the earlier is a miss
//! next time and its whole path is done, as for any entry not remembered. So only the share of
//! hits can change, never what a hit or a miss does. `SLOTS` is 4,096: a draw's tables hold a
//! few hundred entries, and the map's hits are entries met again within a list's draws.

use super::{EntryKey, Remembered};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_TABLE_MEMO_DIRECT", crate::live::one);

/// Slots a thread.
const SLOTS: usize = 4096;

/// Since the last line: looks, hits, entries that took a slot another live entry held.
static N: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

thread_local! {
    static TABLE: std::cell::RefCell<Vec<Option<(EntryKey, Remembered)>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether the memo is kept here (read per entry).
pub(super) fn on() -> bool {
    SWITCH.on()
}

fn slot_of(key: &EntryKey) -> usize {
    use std::hash::BuildHasher;
    let h = std::hash::BuildHasherDefault::<crate::host::AddressHash>::default().hash_one(key);
    (h.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize & (SLOTS - 1)
}

/// `f` with the entry kept for `key` if any (it may be of an older epoch: the caller checks).
pub(super) fn with<R>(key: &EntryKey, f: impl FnOnce(Option<&mut Remembered>) -> R) -> R {
    N[0].fetch_add(1, Relaxed);
    TABLE.with_borrow_mut(|t| {
        let found = t.get_mut(slot_of(key)).and_then(Option::as_mut).filter(|(k, _)| k == key).map(|(_, r)| r);
        if found.is_some() {
            N[1].fetch_add(1, Relaxed);
        }
        f(found)
    })
}

/// Keeps `r` for `key`, in place of what its slot held.
pub(super) fn insert(key: EntryKey, r: Remembered) {
    TABLE.with_borrow_mut(|t| {
        if t.is_empty() {
            t.resize(SLOTS, None);
        }
        let slot = &mut t[slot_of(&key)];
        if slot.as_ref().is_some_and(|(k, _)| *k != key) {
            N[2].fetch_add(1, Relaxed);
        }
        *slot = Some((key, r));
    });
}

/// Forgets the entry kept for `key`, if its slot holds it.
pub(super) fn remove(key: &EntryKey) {
    TABLE.with_borrow_mut(|t| {
        if let Some(slot) = t.get_mut(slot_of(key))
            && slot.as_ref().is_some_and(|(k, _)| k == key)
        {
            *slot = None;
        }
    });
}

fn line_text(n: [u64; 3], on: bool) -> Option<String> {
    let [looks, found, displaced] = n;
    (looks > 0).then(|| {
        format!(
            "table memo kept in a fixed table a thread (DILIH_TABLE_MEMO_DIRECT={}, after Darner; {SLOTS} slots): {looks} looks, \
             {found} found the key ({:.1} %), {displaced} entries took a slot another held",
            u8::from(on),
            found as f64 * 100.0 / looks as f64
        )
    })
}

/// With the five-second lines.
pub(crate) fn line() {
    if let Some(text) = line_text(N.each_ref().map(|n| n.swap(0, Relaxed)), on()) {
        tracing::info!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ResourceType, Seen};
    use super::*;

    fn key(handle: u64) -> EntryKey {
        EntryKey(handle, [handle, 1, 2, 3], ResourceType::Srv, false, 0)
    }

    fn remembered(epoch: u64) -> Remembered {
        Remembered { epoch, depth: false, seen: Seen::Nothing, stamp: Default::default() }
    }

    #[test]
    fn a_kept_entry_is_found_by_its_key_alone_and_a_slot_holds_the_later() {
        for h in 0..10_000u64 {
            insert(key(h * 32), remembered(h));
        }
        // The last of each slot is found with its epoch; nothing is found under another key.
        let mut found = 0;
        for h in 0..10_000u64 {
            with(&key(h * 32), |r| {
                if let Some(r) = r {
                    assert_eq!(r.epoch, h);
                    found += 1;
                }
            });
        }
        assert!(found > SLOTS / 2 && found <= SLOTS, "{found}");
        assert!(with(&key(3), |r| r.is_none()));
        // A removed entry is gone; removing a key its slot does not hold leaves the slot.
        remove(&key(9_999 * 32));
        assert!(with(&key(9_999 * 32), |r| r.is_none()));
        insert(key(5), remembered(77));
        remove(&key(6));
        assert!(with(&key(5), |r| r.is_some_and(|r| r.epoch == 77)) || slot_of(&key(5)) == slot_of(&key(6)));
    }

    #[test]
    fn the_line_gives_the_share_found() {
        assert!(line_text([0; 3], true).is_none());
        let text = line_text([200, 150, 3], true).unwrap();
        assert!(text.contains("=1, after Darner"), "{text}");
        assert!(text.contains("200 looks, 150 found the key (75.0 %), 3 entries took"), "{text}");
    }
}
