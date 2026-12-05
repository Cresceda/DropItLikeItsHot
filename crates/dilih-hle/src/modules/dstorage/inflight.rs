//! (`DILIH_PAGER_ARENA=1`) Address destinations of storage reads in the
//! pager's arena, from their enqueue to the end of their write: the arena
//! (`crate::pager`) keeps a block such a read still writes committed until it
//! is done, as the title's pager holds a block from a read's enqueue to its
//! batch's poll. Ported from larp (a VIctory fork), crates/larp-gpu/src/pager.rs:76-82
//! and :470-509 (its `destination_in_flight` question), GPL-3.0-or-later.

use std::collections::BTreeMap;
use std::sync::Mutex;

/// Ranges in flight: start -> (length, how many reads).
static FLIGHTS: Mutex<BTreeMap<usize, (usize, u32)>> = Mutex::new(BTreeMap::new());
/// The longest range ever in flight (bounds the search back from an address).
static LONGEST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn flights() -> std::sync::MutexGuard<'static, BTreeMap<usize, (usize, u32)>> {
    FLIGHTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether a read of `[at, at + len)` is one this module follows: an address
/// destination in the arena.
pub(super) fn followed(at: usize, len: usize) -> bool {
    crate::pager::meets_arena(at, len)
}

/// A read into `[at, at + len)` was enqueued.
pub(super) fn begin(at: usize, len: usize) {
    LONGEST.fetch_max(len, std::sync::atomic::Ordering::Relaxed);
    let mut f = flights();
    let e = f.entry(at).or_insert((len, 0));
    e.0 = e.0.max(len);
    e.1 += 1;
}

/// That read wrote, failed or was dropped.
pub(super) fn end(at: usize) {
    let mut f = flights();
    if let Some(e) = f.get_mut(&at) {
        e.1 -= 1;
        if e.1 == 0 {
            f.remove(&at);
        }
    }
}

/// Whether a storage read not yet finished writes a byte of `[at, at + len)`.
pub(crate) fn destination_in_flight(at: usize, len: usize) -> bool {
    let back = at.saturating_sub(LONGEST.load(std::sync::atomic::Ordering::Relaxed));
    let end = at.saturating_add(len);
    flights().range(back..end).any(|(&s, &(l, _))| s + l > at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_in_flight_from_its_begin_to_its_last_end() {
        let at = 0x7777_0000_0000;
        assert!(!destination_in_flight(at, 0x1_0000));
        begin(at + 0x8000, 0x1_0000);
        begin(at + 0x8000, 0x100);
        assert!(destination_in_flight(at, 0x1_0000), "overlaps from below");
        assert!(destination_in_flight(at + 0x1_0000, 0x1_0000), "overlaps from above");
        assert!(!destination_in_flight(at + 0x1_8000, 0x1_0000));
        end(at + 0x8000);
        assert!(destination_in_flight(at, 0x1_0000), "one read is still there");
        end(at + 0x8000);
        assert!(!destination_in_flight(at, 0x1_0000));
    }
}
