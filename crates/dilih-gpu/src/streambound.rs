//! (`DILIH_STREAM_BOUND`, live; off by default) Vertex streams up to the next texture in use.
//!
//! A root shader resource view gives no length, so the window of title memory outside buffers
//! it reads is the rest of its 4 MiB cell (with `DILIH_WINDOW_TAILS`, the cell's tail from the
//! view's 256 KiB step on). Mesh programs read their vertex streams through such views, and the
//! title streams a model's vertices in right below its textures: in SandBar's measurement half
//! of 8,107 stream addresses lay 85 KB or less below the next texture, 692 MB in all against
//! 2.8 GB of whole windows. With the switch such a view is an ask with a length: up to the next
//! texture in use that starts in its cell, 64 KiB at least, never past the cell. With no texture
//! there, or inside a title buffer (whose copy is the buffer's whatever the length), it asks as
//! before. It pays only on a grid finer than the cell (`DILIH_WINDOW_KB` below 4096, as the
//! launcher runs): on the 4 MiB grid an ask with a length names its whole cell all the same.
//!
//! - `1`: bounded. `verify`: counted as `1` would bound, windows as before (a dry run for the
//!   line; nothing tells which bytes a mesh program really reads, so no compare of reads).
//! - The index of textures in use is filled only while the switch is on (a texture made while
//!   it was off ends no stream: a longer window, as before) and emptied whenever a texture or
//!   its memory goes, on or off, so no entry outlives what it names.
//!
//! The risk: a stream that really reaches past a texture's start (memory the title reuses for
//! vertices while the texture lives on, a change the index does not hear of) gets a window that
//! ends early, and the shader reads zeros past it: collapsed or exploded meshes. A run with it
//! on watches characters and vehicles.
//!
//! Live: read per root view looked up; each ask stands alone, and a list's root view slots are
//! made anew at each list reset. Port of VIctory-SandBar e4142045 (SandBar-developer) by way
//! of readmet3xt-lab/foxhound 0aab0c5, 9210cdf, ee4c714 (`VICTORY_STREAM_BOUND`), GPL-3.0;
//! rewritten.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use crate::live::Switch;

/// 0 off, 1 bounded, 2 verify (counted, not applied).
pub(crate) static STREAM_BOUND: Switch = Switch::new("DILIH_STREAM_BOUND", mode);

fn mode(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        Some("1") => 1,
        Some("verify") => 2,
        _ => 0,
    }
}

/// The cell an ask without a length reads to the end of (`shadow::WINDOW`).
const CELL: u64 = 4 << 20;
/// The least a bounded stream reaches.
const LEAST: u64 = 64 << 10;

/// The textures in use (a staging made, not released): `(start of memory, resource)`, and each
/// resource's start. Read on every bounded root view by all recording threads, written only
/// when a texture comes or goes.
struct Index {
    by_start: BTreeSet<(usize, usize)>,
    start_of: BTreeMap<usize, usize>,
}

static INDEX: RwLock<Index> = RwLock::new(Index { by_start: BTreeSet::new(), start_of: BTreeMap::new() });
/// Entries in [`INDEX`]: the removals skip its lock while it is empty (always, never switched on).
static ENTRIES: AtomicUsize = AtomicUsize::new(0);

/// Per frame line: streams asked, bounded by a texture, bytes of reach cut.
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn write() -> std::sync::RwLockWriteGuard<'static, Index> {
    INDEX.write().unwrap_or_else(|e| e.into_inner())
}

/// A texture's staging was made: its memory starts at `start`.
pub(crate) fn texture_made(resource: usize, start: usize) {
    if !STREAM_BOUND.on() {
        return;
    }
    let mut index = write();
    let Index { by_start, start_of } = &mut *index;
    if let Some(old) = start_of.insert(resource, start) {
        by_start.remove(&(old, resource));
    }
    by_start.insert((start, resource));
    ENTRIES.store(by_start.len(), Ordering::Relaxed);
}

/// The title released a texture.
pub(crate) fn texture_gone(resource: usize) {
    if ENTRIES.load(Ordering::Relaxed) == 0 {
        return;
    }
    let mut index = write();
    let Index { by_start, start_of } = &mut *index;
    if let Some(start) = start_of.remove(&resource) {
        by_start.remove(&(start, resource));
    }
    ENTRIES.store(by_start.len(), Ordering::Relaxed);
}

/// Whether the index holds anything (the caller of [`memory_gone`] finds a whole allocation's
/// end only then).
pub(crate) fn kept() -> bool {
    ENTRIES.load(Ordering::Relaxed) != 0
}

/// The title freed, decommitted, remapped or unmapped `[at, at + len)`: textures whose memory
/// starts there end no stream, though their resources may live on (one placed there later is
/// added when its staging is made).
pub(crate) fn memory_gone(at: usize, len: usize) {
    if len == 0 || !kept() {
        return;
    }
    let end = at.saturating_add(len);
    let mut index = write();
    let Index { by_start, start_of } = &mut *index;
    let gone: Vec<(usize, usize)> = by_start.range((at, 0)..(end, 0)).copied().collect();
    for entry in gone {
        by_start.remove(&entry);
        start_of.remove(&entry.1);
    }
    ENTRIES.store(by_start.len(), Ordering::Relaxed);
}

/// The start of the first texture in `set` above `address` and below `limit` (one starting at
/// `address` itself, memory both streamed and sampled, ends nothing).
fn next_after(set: &BTreeSet<(usize, usize)>, address: usize, limit: usize) -> Option<usize> {
    let from = address.checked_add(1)?;
    set.range((from, 0)..).next().map(|&(start, _)| start).filter(|&start| start < limit)
}

fn next_texture_after(address: u64, limit: u64) -> Option<u64> {
    let index = INDEX.read().unwrap_or_else(|e| e.into_inner());
    next_after(&index.by_start, address as usize, limit as usize).map(|n| n as u64)
}

/// The length of a stream at `address`: to the next texture `next(address, cell end)` finds,
/// [`LEAST`] at least and not past the cell's end; `None` with none there.
fn stream_len(address: u64, next: impl Fn(u64, u64) -> Option<u64>) -> Option<u64> {
    let limit = (address & !(CELL - 1)).checked_add(CELL)?;
    let next = next(address, limit)?;
    Some((next - address).max(LEAST).min(limit - address))
}

/// The host copy a root shader resource view at `address` reads (`draw.rs` `root_view` and
/// the root views made table slots): [`crate::shadow::find`] with the stream's length when the
/// switch bounds it, else without one (or with `DILIH_ROOT_REACH`'s, near the cell's end).
pub(crate) fn find(address: u64) -> Option<Arc<crate::shadow::Shadow>> {
    let mode = STREAM_BOUND.get();
    if mode == 0 || !crate::shadow::fine_grid() {
        return crate::shadow::find(address, crate::rootreach::len(address));
    }
    COUNTS[0].fetch_add(1, Ordering::Relaxed);
    // (Inside a title buffer the copy is the buffer's whatever the length; a length past its
    // end would find a window instead.)
    let bound = stream_len(address, next_texture_after).filter(|_| crate::shadow::in_buffer(address, 1).is_none());
    let Some(len) = bound else {
        return crate::shadow::find(address, crate::rootreach::len(address));
    };
    COUNTS[1].fetch_add(1, Ordering::Relaxed);
    let reach = (address & !(CELL - 1)) + CELL - address;
    COUNTS[2].fetch_add(reach - len, Ordering::Relaxed);
    crate::shadow::find(address, if mode == 1 { len } else { 1 })
}

/// For the frame lines, while the switch is on.
pub(crate) fn line(frames: f64) {
    let v: [u64; 3] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    let mode = STREAM_BOUND.get();
    if mode == 0 {
        return;
    }
    let f = frames.max(1.0);
    tracing::info!(
        target: "dilih_gpu::host",
        "stream bound ({}) per frame: root views of streams {:.0}, bounded by a texture {:.0}, reach cut {:.1} MB; \
         textures indexed {}{}",
        if mode == 1 { "1" } else { "verify" },
        v[0] as f64 / f,
        v[1] as f64 / f,
        v[2] as f64 / f / 1e6,
        ENTRIES.load(Ordering::Relaxed),
        if crate::shadow::fine_grid() { "" } else { " (4 MiB grid: nothing bounded, DILIH_WINDOW_KB below 4096 needed)" },
    );
}

#[cfg(test)]
mod tests {
    use super::{CELL, next_after, stream_len};
    use std::collections::BTreeSet;

    /// To the next texture, 64 KiB at least, never past the cell; none there: no length.
    #[test]
    fn a_stream_reaches_to_the_next_texture() {
        let at = 5 * CELL + 0x3000;
        let limit = 6 * CELL;
        let next = |n: Option<u64>| {
            move |a: u64, l: u64| {
                assert_eq!((a, l), (at, limit));
                n
            }
        };
        assert_eq!(stream_len(at, next(Some(at + 0x2_0000))), Some(0x2_0000));
        assert_eq!(stream_len(at, next(Some(at + 0x100))), Some(64 << 10), "64 KiB at least");
        assert_eq!(stream_len(at, next(None)), None);
        let near = 6 * CELL - 0x1000;
        assert_eq!(stream_len(near, |_, l| Some(l - 0x800)), Some(0x1000), "not past the cell");
    }

    /// The next texture above an address and below a limit; one at the address itself ends nothing.
    #[test]
    fn the_next_texture_above_an_address_ends_its_stream() {
        let set: BTreeSet<(usize, usize)> = [(0x1000, 1), (0x5000, 2), (0x5000, 3), (0x9000, 4)].into();
        assert_eq!(next_after(&set, 0x2000, 0x10000), Some(0x5000));
        assert_eq!(next_after(&set, 0x1000, 0x10000), Some(0x5000));
        assert_eq!(next_after(&set, 0x5000, 0x10000), Some(0x9000));
        assert_eq!(next_after(&set, 0x5000, 0x9000), None, "not at the limit");
        assert_eq!(next_after(&set, 0x9000, usize::MAX), None);
        assert_eq!(next_after(&set, usize::MAX, usize::MAX), None);
    }

    /// Textures leave the index with their resource or their memory; the switch off adds nothing.
    #[test]
    fn the_index_forgets_what_goes() {
        use super::{ENTRIES, INDEX, kept, memory_gone, texture_gone};
        use std::sync::atomic::Ordering;
        let add = |resource: usize, start: usize| {
            let mut index = super::write();
            index.start_of.insert(resource, start);
            index.by_start.insert((start, resource));
            ENTRIES.store(index.by_start.len(), Ordering::Relaxed);
        };
        // Addresses no other test indexes (the index is the process's).
        let base = 0x7f00_0000_0000usize;
        add(0xA1, base + 0x1000);
        add(0xA2, base + 0x8000);
        add(0xA3, base + 0x2_0000);
        texture_gone(0xA1);
        memory_gone(base + 0x8000, 0x1000);
        let index = INDEX.read().unwrap();
        let left: Vec<usize> = index.by_start.iter().filter(|e| e.0 >= base).map(|e| e.1).collect();
        assert_eq!(left, [0xA3]);
        assert!(!index.start_of.contains_key(&0xA2));
        drop(index);
        texture_gone(0xA3);
        assert!(!kept() || INDEX.read().unwrap().by_start.iter().all(|e| e.0 < base));
        super::texture_made(0xA4, base);
        assert!(!INDEX.read().unwrap().start_of.contains_key(&0xA4), "off by default: nothing added");
    }
}
