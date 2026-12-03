//! Which title buffer holds a range, found in an index of the buffers
//! (`DILIH_FIND_INDEX=1`; off by default, the walk through the map, as before;
//! `=verify`: the walk's answer is used, the index asked too, and any answer
//! that differs is counted and the first are logged).
//!
//! Off by default since AO21 (the three draw shortcuts off) brought the deck's
//! balusters back to shaded wood that AO19b / AO20 drew flat and dark; no
//! answer that differs was found by reading (the test compares the two), so
//! `verify` is there to tell in a run.
//!
//! Why: a view's range is looked up by walking the map of title buffers
//! down from its address, up to 64 of them, to the first that reaches the
//! range's end. Buffers lie inside buffers (big ones with many small ones in
//! them), and a range outside every buffer (a window's) holds nowhere, so
//! such an ask walks all 64 every time: those answers are never remembered
//! ([`super::found`] keeps the copies found). Each step is a node of a tree
//! of some 4,000 buffers, on every translating thread, for each view a draw
//! names that the thread has not just asked about.
//!
//! The index is the map's keys in order, beside a tree of the greatest end
//! over them, so the last buffer at or below an address that reaches an end
//! is a dozen steps. It is made at the first ask after a buffer came or went
//! (by whichever thread asks first; the others take it), under the map's
//! lock the lookups hold.
//!
//! Why it answers as the walk does: the walk takes the last of the 64
//! buffers at or below the address (in the map's order) whose end reaches
//! the range's. The index finds the last of all those at or below the
//! address, and that one is the walk's when it is among the 64, and else
//! the walk finds none ([`BufferIndex::holder`]; a test compares the two over
//! nested buffers, buffers sharing a start, and runs of more than 64).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use super::Entry;

/// How far the walk goes: buffers at or below the address.
const WALK: usize = 64;

/// `DILIH_FIND_INDEX`: 0 the walk (default), 1 the index, 2 verify.
fn find_index() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| crate::switch::off_on_verify("DILIH_FIND_INDEX"))
}

/// (`verify`) Answers the index gave that the walk did not.
static DIFFERED: AtomicU64 = AtomicU64::new(0);

/// Changes to the map's buffers (one came, went, or was named again with
/// another length): counted under the map's write lock ([`keys_changed`]).
static KEYS: AtomicU64 = AtomicU64::new(0);

/// The index of the map as last made, for the threads that come after.
static SHARED: Mutex<Option<Arc<BufferIndex>>> = Mutex::new(None);

thread_local! {
    /// The index this thread asks.
    static HERE: RefCell<Option<Arc<BufferIndex>>> = const { RefCell::new(None) };
}

/// A buffer came, went or was named again: called with the map's write lock
/// held.
pub(super) fn keys_changed() {
    KEYS.fetch_add(1, Relaxed);
}

/// The walk: the first of the [`WALK`] buffers at or below `address`,
/// highest first, that ends at or after `end`.
pub(super) fn walk(map: &BTreeMap<(u64, usize), Entry>, address: u64, end: u64) -> Option<(u64, usize)> {
    map.range(..=(address, usize::MAX)).rev().take(WALK).find(|(_, e)| e.end >= end).map(|(k, _)| *k)
}

/// The buffer holding `[address, end)` as [`walk`] finds it, by the index
/// unless that is switched off. `map` is [`super::BUFFERS`]'s, its lock
/// (read or write) held by the caller.
pub(super) fn holder(map: &BTreeMap<(u64, usize), Entry>, address: u64, end: u64) -> Option<(u64, usize)> {
    match find_index() {
        0 => walk(map, address, end),
        1 => indexed(map, address, end),
        _ => {
            let (walked, indexed) = (walk(map, address, end), indexed(map, address, end));
            if walked != indexed {
                let n = DIFFERED.fetch_add(1, Relaxed) + 1;
                if n <= 20 || n.is_power_of_two() {
                    tracing::warn!(
                        "DILIH_FIND_INDEX=verify: the index gave {indexed:x?} for {address:#x}..{end:#x}, the walk {walked:x?} ({n} so far; {} buffers)",
                        map.len()
                    );
                }
            }
            walked
        }
    }
}

/// [`holder`] by the index.
fn indexed(map: &BTreeMap<(u64, usize), Entry>, address: u64, end: u64) -> Option<(u64, usize)> {
    // (Stable while the caller holds the map's lock: it changes under the
    // write lock only.)
    let keys = KEYS.load(Relaxed);
    HERE.with_borrow_mut(|here| {
        if here.as_ref().is_none_or(|index| index.keys != keys) {
            *here = Some(shared(map, keys));
        }
        here.as_ref().and_then(|index| index.holder(address, end))
    })
}

/// The index of `map` at `keys` changes, made now if nobody made it yet.
fn shared(map: &BTreeMap<(u64, usize), Entry>, keys: u64) -> Arc<BufferIndex> {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    match &*shared {
        Some(index) if index.keys == keys => index.clone(),
        _ => {
            let index = Arc::new(BufferIndex::of(map, keys));
            *shared = Some(index.clone());
            index
        }
    }
}

/// The buffers in the map's order with a tree of their ends over them.
struct BufferIndex {
    /// The map's keys, in its order.
    order: Vec<(u64, usize)>,
    /// Leaves from `size` on: each buffer's end, by its place in `order` (0
    /// past the last); above them the greater of the two below.
    ends: Vec<u64>,
    /// The leaves' count: a power of two, at least one.
    size: usize,
    /// [`KEYS`] when it was made.
    keys: u64,
}

impl BufferIndex {
    fn of(map: &BTreeMap<(u64, usize), Entry>, keys: u64) -> BufferIndex {
        let size = map.len().next_power_of_two().max(1);
        let mut ends = vec![0u64; 2 * size];
        let mut order = Vec::with_capacity(map.len());
        for (at, (key, entry)) in map.iter().enumerate() {
            order.push(*key);
            ends[size + at] = entry.end;
        }
        for node in (1..size).rev() {
            ends[node] = ends[2 * node].max(ends[2 * node + 1]);
        }
        BufferIndex { order, ends, size, keys }
    }

    /// As [`walk`]: the last buffer in the map's order at or below
    /// `address` that ends at or after `end`, if it is one of the last
    /// [`WALK`] at or below `address`.
    fn holder(&self, address: u64, end: u64) -> Option<(u64, usize)> {
        let below = self.order.partition_point(|key| *key <= (address, usize::MAX));
        let at = self.last_reaching(below.checked_sub(1)?, end)?;
        (below - at <= WALK).then(|| self.order[at])
    }

    /// The last place at or before `from` whose end is at or after `end`.
    fn last_reaching(&self, from: usize, end: u64) -> Option<usize> {
        let mut node = self.size + from;
        if self.ends[node] < end {
            // Up, until the left of the way come holds one.
            loop {
                if node == 1 {
                    return None;
                }
                if node & 1 == 1 && self.ends[node - 1] >= end {
                    node -= 1;
                    break;
                }
                node >>= 1;
            }
            // Down to the last of them.
            while node < self.size {
                node = if self.ends[2 * node + 1] >= end { 2 * node + 1 } else { 2 * node };
            }
        }
        Some(node - self.size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(end: u64) -> Entry {
        Entry { end, shadow: None }
    }

    /// The index answers as the walk does: buffers inside buffers (more than
    /// 64 inside one, so the walk's bound decides), buffers sharing a start,
    /// ranges outside every buffer and across a buffer's end, an empty map,
    /// and after buffers came and went.
    #[test]
    fn the_index_finds_what_the_walk_finds() {
        let mut map: BTreeMap<(u64, usize), Entry> = BTreeMap::new();
        assert_eq!(BufferIndex::of(&map, 0).holder(0x1000, 0x1040), None);
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let base = 0x7d00_0000_0000_u64;
        let mut live: Vec<(u64, usize)> = Vec::new();
        let (mut held, mut beyond) = (0usize, 0usize);
        for round in 0..40 {
            for _ in 0..60 {
                let id = 1 + (next() % 50) as usize;
                let start = base + (next() % 4096) * 64;
                // (Later rounds: big buffers few, so asks inside one find
                // it only past the walk's bound.)
                let big = if round < 20 { 10 } else { 400 };
                let len = match next() % big {
                    0 => 128 << 10,
                    1 => 4 << 10,
                    _ => 64 + (next() % 8) * 64,
                };
                map.insert((start, id), entry(start + len));
                live.push((start, id));
            }
            for _ in 0..(round % 3) * 20 {
                let key = live.swap_remove((next() % live.len() as u64) as usize);
                map.remove(&key);
            }
            let index = BufferIndex::of(&map, round);
            for _ in 0..2000 {
                let address = base - 512 + next() % (4096 * 64 + (160 << 10));
                let end = address + 1 + next() % 300;
                let found = index.holder(address, end);
                assert_eq!(found, walk(&map, address, end), "round {round}: {address:#x}..{end:#x}");
                held += usize::from(found.is_some());
                // A holder past the walk's bound, which the index must not give.
                if found.is_none() && map.range(..=(address, usize::MAX)).any(|(_, e)| e.end >= end) {
                    beyond += 1;
                }
            }
        }
        // Every kind of answer was asked for, many times each.
        assert!(held > 8_000 && 40 * 2000 - held > 2_000, "{held}");
        assert!(beyond > 0, "{beyond}");
    }

    /// The bound exactly: a big buffer with 63 small ones inside above its
    /// start is found from past them, with 64 it is not.
    #[test]
    fn the_walks_bound_holds_exactly() {
        for (smalls, found) in [(63u64, true), (64, false)] {
            let mut map: BTreeMap<(u64, usize), Entry> = BTreeMap::new();
            map.insert((0x1000, 1), entry(0x1000 + 0x10000));
            for i in 0..smalls {
                map.insert((0x1100 + i * 0x100, 2), entry(0x1100 + i * 0x100 + 0x40));
            }
            let index = BufferIndex::of(&map, 0);
            let (address, end) = (0x1100 + smalls * 0x100 + 0x80, 0x1100 + smalls * 0x100 + 0x90);
            assert_eq!(walk(&map, address, end).is_some(), found);
            assert_eq!(index.holder(address, end), walk(&map, address, end), "{smalls}");
        }
    }
}
