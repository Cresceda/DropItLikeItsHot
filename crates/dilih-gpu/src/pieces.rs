//! (`DILIH_STREAM_PIECES=count|1`) Streamed buffers' host copies sized to the
//! buffer, not 4 MiB windows over pool memory.
//!
//! After larp (a VIctory fork), crates/larp-gpu/src/pieces.rs:1-80 and
//! apps/larp/src/pieces.rs:1-40, GPL-3.0-or-later: there a buffer object whose
//! memory lies in the streaming arena gets a piece of the layer's own buffers,
//! named by an address of the layer's that the title is made to bind. Here the
//! title keeps binding its own addresses; what is ported is the idea that the
//! card holds a streamed buffer's bytes, sized to the buffer, from its
//! creation to its release (rewritten: no title code is changed).
//!
//! - `dilih_hle::piecehooks` tells [`created`] of every buffer object the
//!   title's `gbuf_create_resource` gives memory in the pager's windows (its
//!   bytes at the address the GPU is given), and [`ended`] of its
//!   `gbuf_release`; the pager's release of the memory ends every piece on it
//!   ([`released`], from the unmapping and decommit notes).
//! - A sized ask of title memory outside title buffers (vertex and index
//!   buffer views, buffer views with a size) that lies in a piece gets a
//!   window of the piece's range, on 4 KiB ([`window_for`]), in place of the
//!   4 MiB window around it (`crate::shadow::loose`). Asks without a size
//!   (root views) keep the 4 MiB grid. Overlapping windows already live side
//!   by side (finer grids, tails).
//! - `count`: pieces are followed and asks counted, windows made as before:
//!   the line says how many asks a piece would serve and what the pieces hold.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

/// 0 off, 1 count, 2 on (read once).
fn mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("DILIH_STREAM_PIECES").ok().as_deref().map(str::trim) {
        Some("count") => 1,
        Some("1") => 2,
        _ => 0,
    })
}

/// Whether pieces are followed (`count` or `1`).
pub fn on() -> bool {
    mode() != 0
}

/// The grid a piece's window is cut on: its start down, its end up. Keeps a
/// title address's alignment in the window up to 4 KiB.
const GRID: u64 = 4096;

#[derive(Default)]
struct Pieces {
    /// Ranges (start, end) at GPU addresses, with how many objects hold each.
    ranges: BTreeMap<(u64, u64), u32>,
    /// Each object's range, and the objects by their range's start.
    objects: HashMap<usize, (u64, u64)>,
    by_start: BTreeMap<(u64, usize), u64>,
    /// The longest range (bounds the search back from an address).
    longest: u64,
}

static PIECES: Mutex<Option<Pieces>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut Pieces) -> T) -> T {
    let mut g = PIECES.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Pieces::default))
}

fn drop_object(p: &mut Pieces, object: usize) -> bool {
    let Some(key) = p.objects.remove(&object) else { return false };
    p.by_start.remove(&(key.0, object));
    drop_range(p, key);
    true
}

fn drop_range(p: &mut Pieces, key: (u64, u64)) {
    if let Some(n) = p.ranges.get_mut(&key) {
        *n -= 1;
        if *n == 0 {
            p.ranges.remove(&key);
        }
    }
}

// Counts: objects made, ended, ended by a release of memory; sized asks served by a piece, not.
const MADE: usize = 0;
const ENDED: usize = 1;
const RELEASED: usize = 2;
const SERVED: usize = 3;
const NOT: usize = 4;
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// The title made `object` a buffer of `[at, at + len)` (GPU addresses) in streamed memory.
pub fn created(object: usize, at: u64, len: u64) {
    if !on() || len == 0 {
        return;
    }
    let key = (at / GRID * GRID, at.saturating_add(len).div_ceil(GRID) * GRID);
    with(|p| {
        drop_object(p, object);
        p.objects.insert(object, key);
        p.by_start.insert((key.0, object), key.1);
        *p.ranges.entry(key).or_insert(0) += 1;
        p.longest = p.longest.max(key.1 - key.0);
    });
    COUNTS[MADE].fetch_add(1, Relaxed);
}

/// The title released `object` (`gbuf_release`).
pub fn ended(object: usize) {
    if !on() {
        return;
    }
    if with(|p| drop_object(p, object)) {
        COUNTS[ENDED].fetch_add(1, Relaxed);
    }
}

/// The memory `[at, at + len)` went back: every piece on it ends.
pub(crate) fn released(at: usize, len: usize) {
    if !on() || len == 0 {
        return;
    }
    let (from, to) = (at as u64, at.saturating_add(len) as u64);
    with(|p| {
        if p.ranges.is_empty() {
            return;
        }
        let gone: Vec<usize> =
            p.by_start.range((from.saturating_sub(p.longest), 0)..(to, 0)).filter(|&(_, &e)| e > from).map(|(&(_, o), _)| o).collect();
        for o in gone {
            if drop_object(p, o) {
                COUNTS[RELEASED].fetch_add(1, Relaxed);
            }
        }
    });
}

/// The smallest piece holding `[address, end)`.
fn holding(p: &Pieces, address: u64, end: u64) -> Option<(u64, u64)> {
    p.ranges
        .range((address.saturating_sub(p.longest), 0)..=(address, u64::MAX))
        .map(|(&k, _)| k)
        .filter(|&(s, e)| s <= address && end <= e)
        .min_by_key(|&(s, e)| e - s)
}

/// (`=1`) The window `(start, len)` for a sized ask of `[address, end)` that a
/// piece holds; `None` (the usual window) otherwise, and always with `count`.
pub(crate) fn window_for(address: u64, end: u64) -> Option<(u64, u64)> {
    if !on() {
        return None;
    }
    let found = with(|p| holding(p, address, end));
    COUNTS[if found.is_some() { SERVED } else { NOT }].fetch_add(1, Relaxed);
    if mode() == 2 { found.map(|(s, e)| (s, e - s)) } else { None }
}

/// The line over the last `secs` seconds (nothing with the switch off).
pub fn line(secs: f64) {
    if !on() {
        return;
    }
    let c: [f64; 5] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed) as f64 / secs);
    let (objects, n, bytes) = with(|p| (p.objects.len(), p.ranges.len(), p.ranges.keys().map(|(s, e)| e - s).sum::<u64>()));
    tracing::info!(
        "DILIH_STREAM_PIECES={}, a second: {:.1} streamed buffers made, {:.1} released by the title, {:.1} ended with their memory; \
         sized asks outside title buffers {:.1} in a piece, {:.1} not; now {objects} buffers on {n} pieces, {} MB",
        if mode() == 2 { "1" } else { "count" },
        c[MADE],
        c[ENDED],
        c[RELEASED],
        c[SERVED],
        c[NOT],
        bytes >> 20,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_smallest_piece_holding_an_ask_is_found() {
        let mut p = Pieces::default();
        for key in [(0x10000, 0x20000), (0x12000, 0x13000), (0x30000, 0x31000)] {
            p.ranges.insert(key, 1);
            p.longest = p.longest.max(key.1 - key.0);
        }
        assert_eq!(holding(&p, 0x12100, 0x12200), Some((0x12000, 0x13000)));
        assert_eq!(holding(&p, 0x11000, 0x12800), Some((0x10000, 0x20000)));
        assert_eq!(holding(&p, 0x1F000, 0x21000), None, "past the piece's end");
        assert_eq!(holding(&p, 0x30800, 0x30900), Some((0x30000, 0x31000)));
        assert_eq!(holding(&p, 0x2F000, 0x2F100), None);
    }
}
