//! What the write watch saw written in the hooked view heap that no hook
//! noted (`DILIH_HEAP_HOOKS_MISSED=1`; off unless set). A diagnostic: what a
//! round reads, and so the picture, stays as it was.
//!
//! The hooks were made for a heap in view memory, guarded: a write no hook
//! took faults there and is traced ([`super::guard_fault`]). With the graphics
//! heap as private write-watched memory (`DILIH_HEAP_TWIN`, on by default) the
//! view heap lies in it and nothing guards it: [`super::reguard`] finds every
//! block open at every round (608 blocks, some 18 rounds a frame: the 11,000
//! "blocks guarded again" a frame of run AO81, of which none is guarded), and
//! notes every slot of each 4 KiB part the kernel's write watch says was
//! written. That is the only thing that would see a write no hook took, and
//! it is most of what a round reads: some 180,000 slots a frame (AO81, the
//! hooks' line), where the hooks' own notes are not counted apart.
//!
//! With the switch, those slots are noted as [`WATCHED`] where no other note
//! is (a hook's note, which the stubs write over it, wins); the round reads
//! them as before; and of the records it finds changed, those only the watch
//! noted are counted. Such a record was written by something no hook took, or
//! by a hooked store whose note came after the round took its page (a store
//! and its note are a few instructions apart; a hooked `memcpy` notes after
//! its whole copy): few. If that stays near 0 over a run that walks, drives
//! and loads, the watch's slots could be left unread and a round would read
//! the hooks' slots only (not made: this says whether it would be safe).

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};

/// A slot's note: noted by the write watch alone ([`super::reguard`]).
pub(super) const WATCHED: u8 = 4;

const UNREAD: u8 = u8::MAX;
static MODE: AtomicU8 = AtomicU8::new(UNREAD);

/// Whether the switch is on, read once.
#[inline]
pub(super) fn on() -> bool {
    let m = MODE.load(Relaxed);
    if m != UNREAD {
        return m == 1;
    }
    let m = u8::from(std::env::var("DILIH_HEAP_HOOKS_MISSED").is_ok_and(|v| v.trim() == "1"));
    MODE.store(m, Relaxed);
    m == 1
}

#[cfg(test)]
pub(super) fn set(on: bool) {
    MODE.store(u8::from(on), Relaxed);
}

/// Since the last line: record slots taken that a hook, our own writers or a
/// change by others noted; that the watch alone noted; records found changed
/// in hooked rounds; of them, those the watch alone noted.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const NOTED: usize = 0;
const WATCH_ONLY: usize = 1;
const CHANGED: usize = 2;
const MISSED: usize = 3;

/// A taking ([`super::take_split`]): `noted` record slots noted otherwise,
/// `watched` by the watch alone.
pub(super) fn taken(noted: u64, watched: u64) {
    if on() {
        COUNTS[NOTED].fetch_add(noted, Relaxed);
        COUNTS[WATCH_ONLY].fetch_add(watched, Relaxed);
    }
}

/// A round of the sync found `changed` records not as last seen, `missed` of
/// them in slots the watch alone noted.
pub(super) fn found(changed: u64, missed: u64) {
    COUNTS[CHANGED].fetch_add(changed, Relaxed);
    COUNTS[MISSED].fetch_add(missed, Relaxed);
}

/// With the hooks' line: per frame over `frames`.
pub(super) fn line(frames: f64) {
    if !on() {
        return;
    }
    let c: [f64; 4] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed) as f64 / frames);
    tracing::info!(
        "heap hooks, what the write watch saw that no hook noted (DILIH_HEAP_HOOKS_MISSED=1) per frame: record slots taken {:.0} noted \
         by hooks or our writers, {:.0} by the watch alone (read as before); records found changed {:.1}, of them {:.2} in slots the \
         watch alone noted (writes no hook took, or a hook's note late for its round: near 0 before the watch's slots may go unread)",
        c[NOTED],
        c[WATCH_ONLY],
        c[CHANGED],
        c[MISSED]
    );
}

#[cfg(test)]
pub(super) fn counts() -> [u64; 4] {
    std::array::from_fn(|i| COUNTS[i].load(Relaxed))
}

#[cfg(test)]
mod tests {
    use super::super::tests::ONE;
    use super::super::{BLOCK, OTHER, RECORD, SLOT, adopt_now, let_go, note, reguard, take_split};
    use super::{counts, set};

    struct On;
    impl Drop for On {
        fn drop(&mut self) {
            set(false);
        }
    }

    fn adopted(start: usize, count: usize) {
        assert!(adopt_now(start, count));
        // (The first round reads everything.)
        let mut scratch = Vec::new();
        take_split(start as u64, Some(&mut scratch));
    }

    /// The watch's slots are noted apart where nothing else is, read as
    /// before, and named; a hook's note wins over the watch's, before or
    /// after it.
    #[test]
    fn the_watchs_slots_are_read_and_named() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let _on = On;
        set(true);
        let start = 0x7_4000_0000usize;
        adopted(start, 2 * BLOCK / SLOT);
        let before = counts();
        // A hooked store at slot 3, a slot of no record at 5.
        note(start + 3 * SLOT, SLOT, RECORD);
        note(start + 5 * SLOT, SLOT, OTHER);
        // The watch says 4 KiB at slots 0..128 were written.
        reguard(start as u64, |from, _| vec![(from, from + 4096)]);
        // A hooked store after the watch's note: the hook's.
        note(start + 7 * SLOT, SLOT, RECORD);
        let mut watched = Vec::new();
        let runs = take_split(start as u64, Some(&mut watched));
        // Every record slot of the part is read: 0..5 and 6..128.
        assert_eq!(runs.unwrap(), [(0, 5), (6, 122)]);
        // Named as the watch's alone: all but 3, 5 and 7.
        assert_eq!(watched.len(), 128 - 3);
        assert!(!watched.contains(&3) && !watched.contains(&5) && !watched.contains(&7));
        assert!(watched.windows(2).all(|w| w[0] < w[1]));
        let after = counts();
        assert_eq!(after[0] - before[0], 2);
        assert_eq!(after[1] - before[1], 125);
        let_go(start as u64);
    }

    /// Off: the watch's slots are records, as before, and nothing is named.
    #[test]
    fn off_notes_the_watchs_slots_as_records() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        set(false);
        let start = 0x7_5000_0000usize;
        adopted(start, BLOCK / SLOT);
        reguard(start as u64, |from, _| vec![(from, from + 64)]);
        let mut watched = Vec::new();
        assert_eq!(take_split(start as u64, Some(&mut watched)).unwrap(), [(0, 2)]);
        assert!(watched.is_empty());
        let_go(start as u64);
    }
}
