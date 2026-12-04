//! A list's own tables keep their memory from one recording to the next
//! (`DILIH_LIST_REUSE=1`; live, off unless `1`).
//!
//! Why: every recording of a title list begins with a reset that dropped the
//! list's draw state (`crate::draw::State`) and its submission-time work
//! (`crate::host::HostList`'s deferred steps) whole and made new, empty ones.
//! Their maps and vectors then grew again from nothing while the recording
//! was translated: the table memo, the fresh tables, the root views, the
//! refreshed ranges, the steps. AO187's CPU sample (2026-12-04, 225 lists a
//! frame on six `dilih-list` threads) has about 3.7 ms a frame of the
//! translating threads' 115.8 in exactly that growth (`reserve_rehash` 2.6,
//! `grow_one` 1.1) and more in the frees at the reset.
//!
//! With the switch a reset empties those containers and keeps their memory.
//! An emptied map or vector answers every question as a new one does: no
//! code walks one of them in its own order (they are looked up by key, or
//! walked in the order things were pushed), so what is recorded into the
//! host list is the same work, call for call. A container that grew past
//! its limit here is let go of as before, so that one very long recording
//! does not leave its size with the list for good.
//!
//! Live: the switch is read once per reset, between recordings. A list
//! reset while it was off has new containers; one reset while it was on has
//! emptied ones. Both are empty, so a change in the middle of a frame is no
//! harm.

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Read per reset of a list (see the module's text).
/// On by default since run AO188 (2026-12-04, 1440p, DLSS Quality, live A/B, 6 rounds): fps 17.2 -> 17.7,
/// median frame -2.2 ms, frames over 100 ms 4 -> 2 (each better in 5 of 6 rounds); the CPU a call did not
/// move measurably (2.79 / 2.83 us), so part of the gain may be the views. Output identical; picture clean.
static REUSE: crate::live::Switch = crate::live::Switch::new("DILIH_LIST_REUSE", crate::live::unless_zero);

/// Whether a reset keeps the list's containers.
#[inline]
pub(crate) fn on() -> bool {
    REUSE.on()
}

/// `DILIH_LIST_REUSE_MOST=<entries>` (live; unset, 0 or under a container's own limit: that
/// limit, 4,096, as before): the room past which a reset lets go of a container.
/// Why: AO207's CPU sample still has 2.1 ms a frame of the translating threads' 122.4 in
/// the table memo's growth (`reserve_rehash`, half of it in Windows' heap) with only 2.8
/// containers a frame let go of: the few long recordings grow theirs from nothing every
/// frame, past 4,096 entries of 112 bytes. Only memory is kept, as below 4,096.
static MOST: crate::live::Switch = crate::live::Switch::new("DILIH_LIST_REUSE_MOST", crate::live::number);

/// The limit a reset lets go of a container past, for one whose own is `own`.
#[inline]
pub(crate) fn most(own: usize) -> usize {
    own.max(usize::try_from(MOST.get()).unwrap_or(usize::MAX))
}

/// Since the last line: resets that kept their containers, containers let go
/// of as too large, spare vectors handed to a fresh table, and KiB of table memo
/// and fresh tables kept at those resets.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
pub(crate) const KEPT_KIB: usize = 3;

#[inline]
pub(crate) fn kept_bytes(bytes: usize) {
    COUNTS[KEPT_KIB].fetch_add(bytes as u64 >> 10, Relaxed);
}
pub(crate) const RESETS: usize = 0;
pub(crate) const TOO_LARGE: usize = 1;
pub(crate) const SPARES: usize = 2;

#[inline]
pub(crate) fn count(i: usize) {
    COUNTS[i].fetch_add(1, Relaxed);
}

/// Empties `map` and keeps its memory, unless it has room for more than
/// `most` entries: then it is a new one.
pub(crate) fn empty_map<K, V, S: BuildHasher + Default>(map: &mut HashMap<K, V, S>, most: usize) {
    if map.capacity() > most {
        count(TOO_LARGE);
        *map = HashMap::default();
    } else {
        map.clear();
    }
}

/// [`empty_map`] for a set.
pub(crate) fn empty_set<K, S: BuildHasher + Default>(set: &mut HashSet<K, S>, most: usize) {
    if set.capacity() > most {
        count(TOO_LARGE);
        *set = HashSet::default();
    } else {
        set.clear();
    }
}

/// [`empty_map`] for a vector.
pub(crate) fn empty_vec<T>(vec: &mut Vec<T>, most: usize) {
    if vec.capacity() > most {
        count(TOO_LARGE);
        *vec = Vec::new();
    } else {
        vec.clear();
    }
}

/// For the frame lines (beside `list::thin`'s).
pub(crate) fn line(frames: f64) {
    let [resets, large, spares, kib] =
        [RESETS, TOO_LARGE, SPARES, KEPT_KIB].map(|i| COUNTS[i].swap(0, Relaxed) as f64 / frames.max(1.0));
    if !on() && resets == 0.0 {
        return;
    }
    tracing::info!(
        target: "dilih_gpu::list::thin",
        "list containers kept over resets, per frame (DILIH_LIST_REUSE={}: live): {resets:.1} resets kept their tables' memory, \
         {large:.2} containers let go of as too large (past {} entries, DILIH_LIST_REUSE_MOST: live),          {spares:.0} fresh tables took a spare readers' list; the lists reset held {:.1} MB of table memo and fresh tables",
        u8::from(on()),
        most(4096),
        kib / 1024.0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An emptied container is empty and keeps its room; one over its limit
    /// is new.
    #[test]
    fn emptied_containers_keep_their_room_up_to_a_limit() {
        let mut map: HashMap<u64, u64> = (0..100).map(|i| (i, i)).collect();
        let room = map.capacity();
        empty_map(&mut map, 1024);
        assert!(map.is_empty() && map.capacity() == room && !map.contains_key(&3));
        map.extend((0..100).map(|i| (i, i)));
        empty_map(&mut map, 50);
        assert!(map.is_empty() && map.capacity() == 0);

        let mut set: HashSet<u64> = (0..100).collect();
        let room = set.capacity();
        empty_set(&mut set, 1024);
        assert!(set.is_empty() && set.capacity() == room);
        set.extend(0..100);
        empty_set(&mut set, 50);
        assert!(set.is_empty() && set.capacity() == 0);

        let mut vec: Vec<u64> = (0..100).collect();
        let room = vec.capacity();
        empty_vec(&mut vec, 1024);
        assert!(vec.is_empty() && vec.capacity() == room);
        vec.extend(0..100);
        empty_vec(&mut vec, 50);
        assert!(vec.is_empty() && vec.capacity() == 0);
    }

    /// The live limit only ever raises a container's own.
    #[test]
    fn the_limit_is_the_containers_own_unless_set_higher() {
        crate::live::set_for_test("DILIH_LIST_REUSE_MOST", None);
        assert_eq!(most(4096), 4096);
        crate::live::set_for_test("DILIH_LIST_REUSE_MOST", Some("100"));
        assert_eq!(most(4096), 4096);
        crate::live::set_for_test("DILIH_LIST_REUSE_MOST", Some("32768"));
        assert_eq!(most(4096), 32768);
        crate::live::set_for_test("DILIH_LIST_REUSE_MOST", None);
    }
}
