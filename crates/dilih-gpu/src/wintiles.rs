//! (`DILIH_WINDOWS_TILED=1`, off by default; read once) Windows of title memory on the card
//! tile by tile.
//!
//! Ported from blackbebec's sparse windows (fxceless/blackbebec, GPL-3.0-or-later,
//! `crates/blackbebe-gpu/src/sparse.rs`, commits b715714 and e9282a8; see CREDITS.md). There a
//! world of 3.0-3.1 GB of windows had 1.14-1.16 GB of bytes any ask can reach: the title maps
//! this memory 64 KiB at a time and most of a window's 4 MiB cell is never mapped or asked.
//!
//! A window (`shadow.rs` `loose`) gets two sides, as a window on the card always had
//! (`DILIH_CARD_WINDOWS_MB`): the card's side is a reserved buffer of the window's size (no
//! memory, the same address arithmetic), the CPU's side plain memory of the process
//! (`shadow::plain`: pages only where refreshes wrote, pageable, not memory shared with the
//! card). Refreshes and sends are those of every two-sided copy.
//!
//! A 64 KiB tile of the reserved buffer gets a tile of one of our heaps ([`HEAP_TILES`] tiles
//! each) when a send first brings it bytes that are not zero ([`step`], called by
//! `Host::card_take` before the bytes are taken). The tile then goes up whole from the CPU's
//! side: a tile given back by a dead window holds that window's bytes. A tile without memory
//! reads zeros, which is what the CPU's side holds there; writes to it are dropped
//! (tiled resources tier 2). Tiles go back only with their window, after the submissions
//! running then have finished (`crate::host::retire`).
//!
//! Order on the card: the mapping calls are made on the host's queue by the thread that takes
//! the sends, before it records them; the list that copies them is executed on that queue
//! after, and the submission's lists after that.
//!
//! Stores. A store into a tile without memory is lost: blackbebec's first proof run lost
//! stores into windows written by declarations that stay on the card (card 114-200 ms a frame
//! against 30-50). Here a window shaders are declared to write in any way
//! (`Shadow::writing`, `Shadow::gpu_writes`, including `DILIH_WC_NO_BACK`'s, and
//! `Shadow::keep_stores`) has every tile given before the submission that declared it runs
//! ([`Tiles::want_all`]). Stores nothing declares are not seen.
//!
//! shortcut: no direct sends (blackbebec's `BLACKBEBE_WINDOWS_DIRECT`: refreshes note ranges and
//! the sends read title memory, no CPU's side at all); here the CPU's side stays, in plain
//! memory. Upgrade if plain sides' working set shows on the memory line.
//! shortcut: a tile a send brings back to all zeros keeps its memory; heaps are never let go.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;

use crate::shadow::Shadow;

/// The card's tile.
pub(crate) const TILE: usize = crate::tiled::TILE;

/// Tiles in one heap of the pool: 64 MiB.
const HEAP_TILES: u32 = 1024;

/// The switch: 0 off; 1 every window tile by tile (before the BAR, whose room is then not
/// kept); 2 only the windows the BAR turns down, which went whole to the PC's memory. Needs
/// the sends through send buffers that plain CPU sides need (`DILIH_SEND_OWN`, on by default).
fn mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let asked = match std::env::var("DILIH_WINDOWS_TILED").as_deref().map(str::trim) {
            Ok("1") => 1,
            Ok("2") => 2,
            _ => 0,
        };
        if asked != 0 && !crate::host::sends_own() {
            tracing::warn!("DILIH_WINDOWS_TILED: off, it needs DILIH_SEND_OWN (windows as before)");
            return 0;
        }
        if asked != 0 {
            tracing::info!(mode = asked, "windows of title memory on the card tile by tile (DILIH_WINDOWS_TILED; 1 all, 2 those the BAR turns down)");
        }
        asked
    })
}

/// Whether windows are made tile by tile at all.
pub(crate) fn on() -> bool {
    mode() != 0
}

/// Whether every window is (`DILIH_WINDOWS_TILED=1`), ahead of the BAR.
pub(crate) fn before_bar() -> bool {
    mode() == 1
}

/// Now: tiled windows alive, their reserved bytes, their tiles with memory, the pool's heaps'
/// bytes. Since the start: tiles given, tiles late, windows written. Since the last line:
/// tiles given, mapping calls, nanoseconds of [`step`], bytes of whole tiles sent.
static STATS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
const ALIVE: usize = 0;
const RESERVED: usize = 1;
const MAPPED: usize = 2;
const HEAP_BYTES: usize = 3;
const GIVEN: usize = 4;
const LATE: usize = 5;
const WRITTEN: usize = 6;
const GIVEN_NOW: usize = 7;
const CALLS_NOW: usize = 8;
const NS_NOW: usize = 9;
const WHOLE_NOW: usize = 10;

fn add(i: usize, n: u64) {
    STATS[i].fetch_add(n, Ordering::Relaxed);
}

/// The heaps tiles come from: tile `id` is tile `id % HEAP_TILES` of heap `id / HEAP_TILES`.
struct Pool {
    heaps: Vec<ID3D12Heap>,
    /// Tiles of the newest heap not handed out yet, from here on.
    fresh: u32,
    /// Tiles given back.
    free: Vec<u32>,
}

// SAFETY: heaps of the device, named only in device and queue calls, which any thread may make.
unsafe impl Send for Pool {}

static POOL: Mutex<Pool> = Mutex::new(Pool { heaps: Vec::new(), fresh: HEAP_TILES, free: Vec::new() });

/// Up to `count` tiles of the pool; fewer when the card makes no more heaps.
fn take(count: usize) -> Vec<u32> {
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<u32> = Vec::with_capacity(count);
    while out.len() < count {
        if let Some(id) = pool.free.pop() {
            out.push(id);
            continue;
        }
        if pool.fresh == HEAP_TILES {
            let Some(heap) = new_heap() else { break };
            pool.heaps.push(heap);
            pool.fresh = 0;
        }
        let heap = pool.heaps.len() as u32 - 1;
        out.push(heap * HEAP_TILES + pool.fresh);
        pool.fresh += 1;
    }
    out
}

fn new_heap() -> Option<ID3D12Heap> {
    let device = crate::host::host()?.device.clone();
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: u64::from(HEAP_TILES) * TILE as u64,
        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_DENY_RT_DS_TEXTURES | D3D12_HEAP_FLAG_DENY_NON_RT_DS_TEXTURES,
    };
    let mut made: Option<ID3D12Heap> = None;
    // SAFETY: plain creation; the out pointer is ours.
    if let Err(e) = unsafe { device.CreateHeap::<ID3D12Heap>(&raw const desc, &raw mut made) } {
        tracing::warn!(error = %e, "DILIH_WINDOWS_TILED: no heap for more tiles (their bytes wait)");
        return None;
    }
    let heap = made?;
    crate::host::name(&heap, || "windows tile by tile, a heap of tiles".into());
    crate::host::vidbook::made_as(&device, &heap, crate::host::vidbook::Pool::CardBuffers);
    add(HEAP_BYTES, desc.SizeInBytes);
    Some(heap)
}

/// Tiles of dead windows, back to the pool when dropped ([`crate::host::retire`]).
struct Reclaim(Vec<u32>);

impl Drop for Reclaim {
    fn drop(&mut self) {
        POOL.lock().unwrap_or_else(|e| e.into_inner()).free.append(&mut self.0);
    }
}

/// The reserved buffer of a window of `len` bytes, and its tiles' book; none without a host,
/// on a card below tiled resources tier 2, or if the card refuses.
pub(crate) fn window(len: u64) -> Option<(ID3D12Resource, Tiles)> {
    let device = crate::host::host()?.device.clone();
    static TIER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let tier = *TIER.get_or_init(|| {
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        // SAFETY: writes `options` of the given size.
        let asked = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32) };
        let ok = asked.is_ok() && options.TiledResourcesTier.0 >= D3D12_TILED_RESOURCES_TIER_2.0;
        if !ok {
            tracing::warn!(tier = options.TiledResourcesTier.0, "DILIH_WINDOWS_TILED: the card's tiled resources tier is below 2 (windows as before)");
        }
        ok
    });
    if !tier {
        return None;
    }
    let width = (len as usize).max(1).next_multiple_of(TILE) as u64;
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a reserved buffer of ours.
    let made = unsafe {
        device.CreateReservedResource(
            &crate::tiled::buffer_desc(width, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut buffer,
        )
    };
    if let Err(e) = made {
        tracing::warn!(error = %e, len, "DILIH_WINDOWS_TILED: no reserved buffer for a window (as before)");
        return None;
    }
    Some((buffer?, Tiles::new(len as usize)))
}

/// The tiles of one window.
pub(crate) struct Tiles {
    /// Per tile of the buffer: 0 without memory, else 1 + its pool tile.
    slots: Mutex<Vec<u32>>,
    /// The window's bytes (the CPU's side's).
    bytes: usize,
    /// Shaders may write it: every tile is to have memory.
    all: AtomicBool,
}

impl Tiles {
    fn new(bytes: usize) -> Tiles {
        let count = bytes.max(1).div_ceil(TILE);
        add(ALIVE, 1);
        add(RESERVED, (count * TILE) as u64);
        Tiles { slots: Mutex::new(vec![0; count]), bytes, all: AtomicBool::new(false) }
    }

    /// Shaders may write the window: whether this is news (the caller then marks a byte of it
    /// changed, so that the next [`step`] sees it and gives every tile memory).
    pub(crate) fn want_all(&self) -> bool {
        let news = !self.all.swap(true, Ordering::AcqRel);
        if news {
            add(WRITTEN, 1);
        }
        news
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        let slots = self.slots.get_mut().unwrap_or_else(|e| e.into_inner());
        let held: Vec<u32> = slots.iter().filter(|&&s| s != 0).map(|&s| s - 1).collect();
        STATS[ALIVE].fetch_sub(1, Ordering::Relaxed);
        STATS[RESERVED].fetch_sub((slots.len() * TILE) as u64, Ordering::Relaxed);
        STATS[MAPPED].fetch_sub(held.len() as u64, Ordering::Relaxed);
        if !held.is_empty() {
            // (Lists running now may still read the window.)
            crate::host::retire(Reclaim(held));
        }
    }
}

/// The tiles of a window of `bytes` bytes that need memory for a send of `ranges` (offsets, in
/// order and joined), in order: with `all`, every tile without memory; else each tile without
/// memory (`has`) where a piece of a range holds a byte that is not zero (`zeros(from, to)`: all
/// zero there).
pub(crate) fn wanted(ranges: &[(usize, usize)], bytes: usize, all: bool, has: impl Fn(usize) -> bool, zeros: impl Fn(usize, usize) -> bool) -> Vec<usize> {
    let count = bytes.max(1).div_ceil(TILE);
    if all {
        return (0..count).filter(|&t| !has(t)).collect();
    }
    let mut out: Vec<usize> = Vec::new();
    for &(a, b) in ranges {
        let b = b.min(bytes);
        let mut at = a;
        while at < b {
            let tile = at / TILE;
            let end = ((tile + 1) * TILE).min(b);
            if out.last() != Some(&tile) && !has(tile) && !zeros(at, end) {
                out.push(tile);
            }
            at = end;
        }
    }
    out
}

/// `ranges` (in order) with the whole of each of `tiles` (cut to `bytes`), in order and joined.
pub(crate) fn with_tiles(ranges: &[(usize, usize)], tiles: &[usize], bytes: usize) -> Vec<(usize, usize)> {
    let mut all: Vec<(usize, usize)> = ranges.to_vec();
    all.extend(tiles.iter().map(|&t| (t * TILE, ((t + 1) * TILE).min(bytes))));
    all.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(all.len());
    for (a, b) in all {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// The mapping calls for `pairs` ((tile of the buffer, pool tile)): per heap, runs in which both
/// go up by one, as heap -> [(first buffer tile, first heap tile, tiles)].
pub(crate) fn runs(pairs: &[(usize, u32)]) -> BTreeMap<u32, Vec<(u32, u32, u32)>> {
    let at: Vec<(usize, (u32, u32))> = pairs.iter().map(|&(t, id)| (t * TILE, (id / HEAP_TILES, id % HEAP_TILES))).collect();
    crate::tiled::mapping_runs(0, &at)
}

/// `pairs` mapped in `buffer` on `queue`, one call per heap.
fn map(queue: &ID3D12CommandQueue, buffer: &ID3D12Resource, pairs: &[(usize, u32)]) {
    let runs = runs(pairs);
    let heaps: Vec<(ID3D12Heap, Vec<(u32, u32, u32)>)> = {
        let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        runs.into_iter().filter_map(|(h, r)| Some((pool.heaps.get(h as usize)?.clone(), r))).collect()
    };
    for (heap, runs) in heaps {
        let starts: Vec<D3D12_TILED_RESOURCE_COORDINATE> = runs.iter().map(|&(x, _, _)| D3D12_TILED_RESOURCE_COORDINATE { X: x, ..Default::default() }).collect();
        let sizes: Vec<D3D12_TILE_REGION_SIZE> = runs.iter().map(|&(_, _, n)| D3D12_TILE_REGION_SIZE { NumTiles: n, UseBox: false.into(), ..Default::default() }).collect();
        let firsts: Vec<u32> = runs.iter().map(|&(_, t, _)| t).collect();
        let counts: Vec<u32> = runs.iter().map(|&(_, _, n)| n).collect();
        let flags = vec![D3D12_TILE_RANGE_FLAG_NONE; runs.len()];
        // SAFETY: a live reserved buffer and heap of the queue's device; five arrays of
        // `runs.len()` entries that live through the call.
        unsafe {
            queue.UpdateTileMappings(
                buffer,
                starts.len() as u32,
                Some(starts.as_ptr()),
                Some(sizes.as_ptr()),
                &heap,
                flags.len() as u32,
                Some(flags.as_ptr()),
                Some(firsts.as_ptr()),
                Some(counts.as_ptr()),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
        add(CALLS_NOW, 1);
    }
}

/// Whether `len` bytes at `at` are all zero.
///
/// # Safety
/// `len` readable bytes at `at`.
unsafe fn all_zero(at: *const u8, len: usize) -> bool {
    // SAFETY: the caller's.
    let bytes = unsafe { std::slice::from_raw_parts(at, len) };
    // SAFETY: any bytes are valid words.
    let (head, words, tail) = unsafe { bytes.align_to::<u64>() };
    head.iter().all(|&b| b == 0) && words.iter().all(|&w| w == 0) && tail.iter().all(|&b| b == 0)
}

/// Before the sends `dirty` are taken (`Host::card_take`, the thread that prepares, holding the
/// queue's order where there is one): of each tiled window, the tiles its send needs get memory,
/// mapped on `queue` now, and go up whole (its ranges grow by them). A tile no heap could be had
/// for is late: its bytes are marked changed again for the next submission.
pub(crate) fn step(queue: &ID3D12CommandQueue, dirty: &mut [(std::sync::Arc<Shadow>, Vec<(usize, usize)>)]) {
    if !on() {
        return;
    }
    let began = std::time::Instant::now();
    for (shadow, ranges) in dirty.iter_mut() {
        let Some(tiles) = shadow.wintiles() else { continue };
        let data = shadow.card_data();
        let mut slots = tiles.slots.lock().unwrap_or_else(|e| e.into_inner());
        let want = wanted(ranges, tiles.bytes, tiles.all.load(Ordering::Acquire), |t| slots[t] != 0, |a, b| {
            // SAFETY: offsets inside the CPU side (`bytes` long), which the refreshes of this
            // submission are done writing; the sends read it the same way right after.
            unsafe { all_zero(data.add(a), b - a) }
        });
        if want.is_empty() {
            continue;
        }
        let got = take(want.len());
        for &tile in &want[got.len()..] {
            add(LATE, 1);
            shadow.resend(tile * TILE, ((tile + 1) * TILE).min(tiles.bytes));
        }
        let given = &want[..got.len()];
        if given.is_empty() {
            continue;
        }
        let pairs: Vec<(usize, u32)> = given.iter().copied().zip(got.iter().copied()).collect();
        map(queue, &shadow.buffer, &pairs);
        for &(tile, id) in &pairs {
            slots[tile] = id + 1;
        }
        *ranges = with_tiles(ranges, given, tiles.bytes);
        let n = given.len() as u64;
        add(MAPPED, n);
        add(GIVEN, n);
        add(GIVEN_NOW, n);
        add(WHOLE_NOW, n * TILE as u64);
    }
    add(NS_NOW, began.elapsed().as_nanos() as u64);
}

/// The line of every 5 s; nothing while no window was made this way.
pub(crate) fn line() {
    let s: [u64; 11] = std::array::from_fn(|i| STATS[i].load(Ordering::Relaxed));
    if s[ALIVE] == 0 && s[GIVEN] == 0 {
        return;
    }
    let [given, calls, ns, whole] = [GIVEN_NOW, CALLS_NOW, NS_NOW, WHOLE_NOW].map(|i| STATS[i].swap(0, Ordering::Relaxed));
    let free = POOL.lock().unwrap_or_else(|e| e.into_inner()).free.len();
    let mb = |b: u64| b as f64 / (1u64 << 20) as f64;
    let mapped = s[MAPPED] * TILE as u64;
    tracing::info!(
        "windows tile by tile (DILIH_WINDOWS_TILED): {} windows, tiles mapped {} of {} reserved ({:.0} of {:.0} MB, {:.0} MB saved against committed); \
         heaps {:.0} MB, {} tiles free in them; since the last line: {} tiles given in {} mapping calls, {:.1} MB of whole tiles sent, \
         submit thread {:.2} ms in tile work; since the start: {} tiles given, {} mapped late (no heap: their bytes waited a submission), \
         {} windows shaders write (all their tiles mapped)",
        s[ALIVE],
        s[MAPPED],
        s[RESERVED] / TILE as u64,
        mb(mapped),
        mb(s[RESERVED]),
        mb(s[RESERVED].saturating_sub(mapped)),
        mb(s[HEAP_BYTES]),
        free,
        given,
        calls,
        mb(whole),
        ns as f64 / 1e6,
        s[GIVEN],
        s[LATE],
        s[WRITTEN],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tiles_with_bytes_that_are_not_zero_are_wanted() {
        let bytes = 4 * TILE;
        // Non-zero bytes only in tile 2, at 2 * TILE + 100.
        let zeros = |a: usize, b: usize| !(a..b).contains(&(2 * TILE + 100));
        let ranges = [(10, TILE + 10), (2 * TILE, 2 * TILE + 200)];
        assert_eq!(wanted(&ranges, bytes, false, |_| false, zeros), vec![2]);
        // A tile with memory is not wanted again.
        assert!(wanted(&ranges, bytes, false, |t| t == 2, zeros).is_empty());
        // Every byte not zero: each tile the ranges touch, once.
        assert_eq!(wanted(&ranges, bytes, false, |_| false, |_, _| false), vec![0, 1, 2]);
        // A range past the window is cut to it.
        assert_eq!(wanted(&[(3 * TILE, 9 * TILE)], bytes, false, |_| false, |_, _| false), vec![3]);
    }

    #[test]
    fn a_tile_is_wanted_once_whatever_piece_holds_its_bytes() {
        // Two ranges in tile 0: the first all zeros, the second not.
        let zeros = |a: usize, _b: usize| a < 1000;
        assert_eq!(wanted(&[(0, 100), (2000, 3000), (TILE, TILE + 4)], 2 * TILE, false, |_| false, zeros), vec![0, 1]);
    }

    #[test]
    fn a_written_window_wants_every_tile_without_memory() {
        let bytes = 3 * TILE + 5;
        assert_eq!(wanted(&[], bytes, true, |t| t == 1, |_, _| true), vec![0, 2, 3]);
    }

    #[test]
    fn given_tiles_go_up_whole_joined_with_the_ranges() {
        let bytes = 3 * TILE + 100;
        let ranges = [(5, 10), (TILE + 7, TILE + 9), (2 * TILE + 1, 2 * TILE + 3)];
        // Tiles 0 and 1 whole, joined into one run; tile 2's range kept; the last tile cut to the window.
        assert_eq!(with_tiles(&ranges, &[0, 1], bytes), vec![(0, 2 * TILE), (2 * TILE + 1, 2 * TILE + 3)]);
        assert_eq!(with_tiles(&[], &[3], bytes), vec![(3 * TILE, 3 * TILE + 100)]);
        // A range across a given tile's end is joined with it.
        assert_eq!(with_tiles(&[(TILE - 4, TILE + 4)], &[0], bytes), vec![(0, TILE + 4)]);
    }

    #[test]
    fn adjacent_tiles_in_one_heap_map_in_one_run() {
        let h = HEAP_TILES;
        // Buffer tiles 0, 1, 2 on heap tiles 5, 6, 7: one run. Buffer tile 4 on heap tile 8: a
        // new run (the buffer's tiles skip). Buffer tile 5 on heap 1's tile 0: another heap.
        let pairs = [(1, 6), (0, 5), (2, 7), (4, 8), (5, h)];
        let runs = runs(&pairs);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[&0], vec![(0, 5, 3), (4, 8, 1)]);
        assert_eq!(runs[&1], vec![(5, 0, 1)]);
        // Heap tiles that do not follow on each other: one run each.
        assert_eq!(super::runs(&[(0, 9), (1, 3)])[&0], vec![(0, 9, 1), (1, 3, 1)]);
    }

    #[test]
    fn all_zero_looks_at_every_byte() {
        let mut bytes = [0u8; 77];
        // SAFETY: inside `bytes`.
        assert!(unsafe { all_zero(bytes.as_ptr().add(1), 76) });
        bytes[76] = 1;
        // SAFETY: as above.
        assert!(!unsafe { all_zero(bytes.as_ptr().add(1), 76) });
        // SAFETY: as above.
        assert!(unsafe { all_zero(bytes.as_ptr(), 76) });
    }
}
