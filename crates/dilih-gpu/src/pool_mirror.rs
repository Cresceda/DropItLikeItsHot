//! (`DILIH_POOL_MIRROR=1`; off by default) The title's write-combined pool mirrored on the card:
//! kept by region, not by copy.
//!
//! Why. Refreshes of host copies cost 10-12 ms a frame (`Shadow::update`, `update_free`,
//! `copy_stale`), about 11,000 a frame, nine in ten copying nothing: the cost is the bookkeeping
//! per use, not the bytes (about 30 MB a frame, ~3 ms to move). VIctory-SandBar mirrors its pool
//! the same way (`VICTORY_POOL_MIRROR`; preparing a submission 36-43 -> 30.6 ms there).
//!
//! What. Title memory the title asked for write-combined (the console's 0x400: its CPU writes it
//! and does not read it; `crate::shadow::title_memory_write_combined`) inside a write-watched
//! `XMemVirtualAlloc` reservation of [`min_region`] or more is a *region*. Its title memory stays
//! in the PC's memory. On the card it has one mirror: a reserved buffer per 1 GiB window of the
//! region ([`plan::WINDOW`]), made when a use first asks for it, whose offset `x` is title address
//! `window base + x`. Its 64 KiB tiles get memory (heaps of 64 MiB, counted in the video-memory
//! book as hot: `crate::host::vidbook::Pool::Mirror`) when a buffer or window over them is made.
//! Buffers and windows of [`min_use`] or more over a region are copies placed in the mirror
//! (`crate::shadow`'s `Shadow::tiled_image`), so binding and views work on them unchanged and no
//! refresh, snapshot or copy-back is done for them one by one.
//!
//! Per submission (`crate::host`'s submit, [`before_execute`]):
//! - one sweep: the ranges its lists use over the regions (`HostList::defer_tiled_use`), joined,
//!   are asked of the write watch's journal at once (`crate::watch::ask_ahead`, `writes`; shared
//!   with every other reader: the kernel's dirty bits are never skipped, only batched). Pages
//!   written since a tile was last swept are hashed by 64-byte chunk on the wide threads, and
//!   the chunks whose hash differs from what was last sent go up. A range the kernel cannot
//!   answer for is hashed whole.
//! - one batched upload: those chunks are read from title memory into upload memory (a 64 MiB
//!   ring, or a buffer of the submission's own when it does not fit: the CPU never waits for the
//!   card here) and copied into the mirror by one list of ours that runs first in the
//!   submission, on the host's queue: behind every earlier flight, ahead of every list of this
//!   one, ordered by the queue and its fence (no waits on flights).
//! - new tiles are mapped on the host's queue by the thread that sends the submission, right
//!   before its lists ([`map_pending`]): never from the title's recording threads beside the
//!   queue's other calls (that lost the device in VIctory-SandBar).
//!
//! No copy-back: what shaders write stays in the mirror (as `DILIH_WC_NO_BACK` leaves it). The
//! title's CPU writes go up by chunk, so a chunk the CPU did not change keeps what shaders wrote
//! beside it; a gap between two runs is only sent along where shaders were never declared to
//! write ([`plan::coalesce`]). What this risks: the title's CPU reading what shaders wrote in the
//! pool reads older bytes (small buffers, under [`min_use`], keep their copies and copy-back for
//! that: exposure-like results went stale with `DILIH_WC_NO_BACK` on every copy); a texture or a
//! copy over the same bytes made outside the mirror reads title memory, not the mirror.
//!
//! Verify: `DILIH_MIRROR_CHECK=1` samples pages of the mirror against title memory every 2 s
//! and logs a mismatch the write watch cannot explain (`crate::mirrorcheck`).
//!
//! Refused (counted; a copy as before): uses under [`min_use`], across a 1 GiB window's edge,
//! past `DILIH_POOL_MIRROR_MB` of tiles, past nine tenths of the card's budget, or with no
//! reserved buffer or heap to be had.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

pub(crate) mod plan;

use crate::tiled::{BLANK_CHUNK, BLANK_PAGE, CHUNK, CHUNKS, PAGE, PAGES_PER_TILE, TILE, TileMap};
use plan::WINDOW;

/// Tiles of a heap (64 MiB).
const HEAP_TILES: u32 = 1024;
/// Bytes of the upload ring.
const RING: usize = 64 << 20;
/// The widest gap between two runs sent as one ([`plan::coalesce`]).
const MAX_GAP: usize = 512;
/// Uses of one region closer than this are asked about as one span ([`plan::spans`]).
const ASK_GAP: usize = 1 << 20;

/// Whether the pool is mirrored (`DILIH_POOL_MIRROR=1`). Read once: buffers are placed in the
/// mirror for the rest of the run.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_POOL_MIRROR").is_some_and(|v| v == "1"))
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default)
}

/// The most bytes of tiles given memory (`DILIH_POOL_MIRROR_MB`, 3072).
fn most_bytes() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| (env_u64("DILIH_POOL_MIRROR_MB", 3072) << 20) as usize)
}

/// The least use placed in the mirror (`DILIH_POOL_MIRROR_MIN_KB`, 1024: as the launcher's
/// `DILIH_WC_NO_BACK_MIN_KB`, which keeps smaller buffers copying back so that the results the
/// title reads back, skinning and visibility, do not go stale).
fn min_use() -> u64 {
    static V: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *V.get_or_init(|| env_u64("DILIH_POOL_MIRROR_MIN_KB", 1024) << 10)
}

/// The least reservation that is a region (`DILIH_POOL_MIRROR_REGION_MB`, 64).
fn min_region() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| (env_u64("DILIH_POOL_MIRROR_REGION_MB", 64) << 20) as usize)
}

// ---------------------------------------------------------------------------------------------
// Counters for the ten-second line.

mod at {
    pub const PLACED: usize = 0;
    pub const SMALL: usize = 1;
    pub const ACROSS: usize = 2;
    pub const FULL: usize = 3;
    pub const CARD_FULL: usize = 4;
    pub const NO_DEVICE: usize = 5;
    pub const LOST: usize = 6;
    pub const UNWATCHED: usize = 7;
    pub const UP_BYTES: usize = 8;
    pub const COPIES: usize = 9;
    pub const HASHED: usize = 10;
    pub const SWEEP_US: usize = 11;
    pub const HASH_US: usize = 12;
    pub const UP_US: usize = 13;
    pub const OWN_BUFFERS: usize = 14;
    pub const MAPS: usize = 15;
    pub const SPANS: usize = 16;
    pub const SUBMISSIONS: usize = 17;
    pub const LEAKED: usize = 18;
    pub const SPAN_BYTES: usize = 19;
    pub const PLACED_CHUNKS: usize = 20;
    pub const DECLARED: usize = 21;
}
const N_STATS: usize = 22;
static STATS: [AtomicU64; N_STATS] = [const { AtomicU64::new(0) }; N_STATS];

fn add(i: usize, n: u64) {
    STATS[i].fetch_add(n, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------------------------
// Regions.

/// Write-watched `XMemVirtualAlloc` reservations of [`min_region`] or more: base -> bytes.
static RESERVED: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

/// The runtime reserved `[base, base + len)` for the title with write watching (from
/// `crate::tiled::reserved`). One that overlaps older ones replaces them, and their mirrors
/// are forgotten.
pub(crate) fn reserved(base: usize, len: usize) {
    if !on() || len < min_region() || !base.is_multiple_of(TILE) {
        return;
    }
    let len = len.next_multiple_of(TILE);
    let end = base.saturating_add(len);
    let gone: Vec<(usize, usize)> = {
        let mut r = RESERVED.lock().unwrap_or_else(|e| e.into_inner());
        let gone: Vec<(usize, usize)> = r.range(..end).filter(|&(&b, &l)| b + l > base).map(|(&b, &l)| (b, l)).collect();
        for (b, _) in &gone {
            r.remove(b);
        }
        r.insert(base, len);
        gone
    };
    if !gone.is_empty()
        && let Some(s) = lock_state().as_mut()
    {
        for (b, l) in gone {
            s.forget(b, l);
        }
    }
}

/// The reservation holding all of `[start, end)`, as (base, bytes).
fn reservation(start: usize, end: usize) -> Option<(usize, usize)> {
    let r = RESERVED.lock().unwrap_or_else(|e| e.into_inner());
    let (&b, &l) = r.range(..=start).next_back()?;
    (end <= b + l).then_some((b, l))
}

/// Whether `[start, end)` is the mirror's to keep (in a region: write-combined, in a
/// write-watched reservation of [`min_region`] or more), whether or not it was placed there.
pub(crate) fn owns(start: usize, end: usize) -> bool {
    on() && end > start && reservation(start, end).is_some() && crate::shadow::is_write_combined(start as u64, (end - start) as u64)
}

// ---------------------------------------------------------------------------------------------
// State.

/// One tile of a mirror that has memory.
struct Tile {
    /// bit `i`: 4 KiB page `i` could not be read when last looked at
    holes: u16,
    /// the write watch's asking the tile was last swept after (0: never)
    seen: u64,
    /// per 4 KiB page: hashes of the 64-byte chunks last sent (`None`: zeros, as made)
    sent: [Option<Box<[u64; CHUNKS]>>; PAGES_PER_TILE],
}

/// A window's reserved buffer.
struct Window {
    res: ID3D12Resource,
    gpu: u64,
}

/// A region's mirror: its bytes and its windows, each made when first asked for.
struct Region {
    len: usize,
    windows: Vec<Option<Window>>,
}

/// A list of ours for the host's queue, and the host fence value past which it may be reset.
struct UpList {
    alloc: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    done: u64,
}

struct State {
    dev: ID3D12Device,
    regions: BTreeMap<usize, Region>,
    /// tile address -> what is known of it (every region's; regions never overlap)
    tiles: TileMap<Tile>,
    heaps: Vec<ID3D12Heap>,
    /// the next unused tile of the newest heap, if it has one left
    fresh: Option<(u32, u32)>,
    /// tiles given memory and not yet mapped: (tile address, heap, tile in heap)
    pending: Vec<(usize, u32, u32)>,
    ring: Option<(ID3D12Resource, *mut u8)>,
    ring_write: u64,
    ring_free: u64,
    /// (host fence value, ring position the card is done with past it)
    inflight: VecDeque<(u64, u64)>,
    lists: Vec<UpList>,
    /// buffers of ours the card may still read until the host fence passes the value
    retire: Vec<(u64, ID3D12Resource)>,
    host_fence: Option<ID3D12Fence>,
    /// what shaders were ever declared to write in the regions (not sent over by a gap)
    gpu_written: BTreeMap<usize, usize>,
    /// the newest asking of the write watch a sweep went by
    last_asking: u64,
    check: crate::mirrorcheck::Checker,
    /// frame and time of the last line, and the counters then
    line: (u64, u64, [u64; N_STATS]),
}

// SAFETY: D3D12 objects are free-threaded; the ring's mapping is used only under the lock.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Whether making the state failed for good: not tried again.
static BROKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// One submission's sweep and upload at a time (the state's lock is let go while hashing).
static SUBMITTING: Mutex<()> = Mutex::new(());

fn lock_state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn ensure_state(g: &mut Option<State>) -> Option<&mut State> {
    if g.is_none() {
        if BROKEN.load(Ordering::Relaxed) {
            return None;
        }
        let dev = crate::host::host()?.device.clone();
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        // SAFETY: writes `options` of the given size.
        let asked = unsafe { dev.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32) };
        // Tiles with no memory must read as zeros: tier 2.
        if asked.is_err() || options.TiledResourcesTier.0 < D3D12_TILED_RESOURCES_TIER_2.0 {
            BROKEN.store(true, Ordering::Relaxed);
            tracing::warn!(tier = options.TiledResourcesTier.0, "DILIH_POOL_MIRROR: the card's tiled resources tier is below 2: no mirror (copies as before)");
            return None;
        }
        tracing::info!(
            most_mb = most_bytes() >> 20,
            min_kb = min_use() >> 10,
            "DILIH_POOL_MIRROR: the write-combined pool is mirrored on the card, a reserved buffer per 1 GiB window, kept by one sweep and one upload per submission"
        );
        *g = Some(State {
            dev,
            regions: BTreeMap::new(),
            tiles: TileMap::default(),
            heaps: Vec::new(),
            fresh: None,
            pending: Vec::new(),
            ring: None,
            ring_write: 0,
            ring_free: 0,
            inflight: VecDeque::new(),
            lists: Vec::new(),
            retire: Vec::new(),
            host_fence: None,
            gpu_written: BTreeMap::new(),
            last_asking: 0,
            check: crate::mirrorcheck::Checker::new("the pool mirror (DILIH_POOL_MIRROR)"),
            line: (crate::frame::current(), crate::host::now_ms(), [0; N_STATS]),
        });
    }
    g.as_mut()
}

// ---------------------------------------------------------------------------------------------
// Placing uses.

/// Title memory `[start, start + len)` in the mirror, if it lies in a region and is taken;
/// `None` leaves the caller to make a copy, as before (counted by reason when in a region).
pub(crate) fn place_for(start: u64, len: u64) -> Option<crate::tiled::Placed> {
    if !on() {
        return None;
    }
    let (start, end) = (start as usize, (start + len.max(1)) as usize);
    let (base, bytes) = reservation(start, end)?;
    if !crate::shadow::is_write_combined(start as u64, (end - start) as u64) {
        return None;
    }
    if len < min_use() {
        add(at::SMALL, 1);
        return None;
    }
    let Some((w, offset)) = plan::window_of(base, start, end) else {
        add(at::ACROSS, 1);
        return None;
    };
    let mut g = lock_state();
    let Some(s) = ensure_state(&mut g) else {
        add(at::NO_DEVICE, 1);
        return None;
    };
    // The tiles that need memory: those not given it yet, but for tiles none of whose pages is
    // committed (they read zeros; given memory when a sweep finds them written).
    let need: Vec<(usize, u16)> = (start & !(TILE - 1)..end)
        .step_by(TILE)
        .filter(|t| !s.tiles.contains_key(t))
        .map(|t| (t, crate::tiled::unreadable_pages(t)))
        .filter(|&(_, holes)| holes != u16::MAX)
        .collect();
    if let Err(why) = s.room_for(need.len()) {
        add(why, 1);
        return None;
    }
    let window = s.window(base, bytes, w)?;
    for (t, holes) in need {
        if !s.give(t, holes) {
            // (Checked above: only if the heap could not be made.)
            break;
        }
    }
    add(at::PLACED, 1);
    Some(crate::tiled::Placed { buffer: window.0, gpu: window.1 + offset, bias: offset })
}

impl State {
    /// Whether `n` more tiles may be given memory: `Err` with the counter of the reason if not.
    fn room_for(&self, n: usize) -> Result<(), usize> {
        if n == 0 {
            return Ok(());
        }
        if (self.tiles.len() + n) * TILE > most_bytes() {
            return Err(at::FULL);
        }
        let left = self.fresh.map_or(0, |(_, t)| (HEAP_TILES - t) as usize);
        if n > left {
            let more = ((n - left).div_ceil(HEAP_TILES as usize) * HEAP_TILES as usize * TILE) as u64;
            if let Some([budget, used, ..]) = crate::host::host().and_then(|h| h.video_memory())
                && !plan::card_room(used, budget, more)
            {
                return Err(at::CARD_FULL);
            }
        }
        Ok(())
    }

    /// Window `w` of the region at `base` (`bytes` long), made now if it is not yet: its buffer
    /// and card address.
    fn window(&mut self, base: usize, bytes: usize, w: usize) -> Option<(ID3D12Resource, u64)> {
        let region = self.regions.entry(base).or_insert_with(|| {
            tracing::info!(base = format_args!("{base:#x}"), bytes, "DILIH_POOL_MIRROR: a region of the write-combined pool");
            Region { len: bytes, windows: (0..bytes.div_ceil(WINDOW)).map(|_| None).collect() }
        });
        let slot = region.windows.get_mut(w)?;
        if slot.is_none() {
            let size = plan::window_bytes(region.len, w) as u64;
            let mut res: Option<ID3D12Resource> = None;
            // SAFETY: plain creation of a reserved buffer of ours.
            let made = unsafe {
                self.dev.CreateReservedResource(
                    &crate::tiled::buffer_desc(size, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut res,
                )
            };
            let Some(res) = res.filter(|_| made.is_ok()) else {
                tracing::warn!(base = format_args!("{base:#x}"), window = w, error = ?made.err(), "DILIH_POOL_MIRROR: no reserved buffer for a window");
                add(at::NO_DEVICE, 1);
                return None;
            };
            let at = base + w * WINDOW;
            crate::host::name(&res, || format!("pool mirror {at:#x}+{size:#x}"));
            // SAFETY: a live buffer.
            let gpu = unsafe { res.GetGPUVirtualAddress() };
            *slot = Some(Window { res, gpu });
        }
        slot.as_ref().map(|w| (w.res.clone(), w.gpu))
    }

    /// The region holding title address `a`: (base, region).
    fn region_of(&self, a: usize) -> Option<(usize, &Region)> {
        let (&b, r) = self.regions.range(..=a).next_back()?;
        (a < b + r.len).then_some((b, r))
    }

    /// Tile `t` given memory (zeros, as a new heap's), to be mapped at the next send
    /// ([`map_pending`]); false if no heap could be made.
    fn give(&mut self, t: usize, holes: u16) -> bool {
        let Some((heap, at)) = self.next_tile() else { return false };
        self.tiles.insert(t, Tile { holes, seen: 0, sent: std::array::from_fn(|_| None) });
        self.pending.push((t, heap, at));
        true
    }

    /// The next unused tile of the newest heap, or the first of a new one. Tiles are never given
    /// back (a forgotten region's stay unused), so each is new and zero.
    fn next_tile(&mut self) -> Option<(u32, u32)> {
        if let Some((heap, t)) = self.fresh {
            self.fresh = (t + 1 < HEAP_TILES).then_some((heap, t + 1));
            return Some((heap, t));
        }
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: u64::from(HEAP_TILES) * TILE as u64,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_DENY_RT_DS_TEXTURES | D3D12_HEAP_FLAG_DENY_NON_RT_DS_TEXTURES,
        };
        let mut made: Option<ID3D12Heap> = None;
        // SAFETY: plain creation; the out pointer is ours.
        if let Err(e) = unsafe { self.dev.CreateHeap::<ID3D12Heap>(&raw const desc, &raw mut made) } {
            tracing::warn!(error = %e, "DILIH_POOL_MIRROR: no video memory for more tiles");
            return None;
        }
        let heap = made?;
        // Counted with our video memory and held on the card first: the mirror is the card's
        // only copy of what it holds, read every frame (`crate::host::vidbook`).
        crate::host::vidbook::made_as(&self.dev, &heap, crate::host::vidbook::Pool::Mirror);
        self.heaps.push(heap);
        let index = self.heaps.len() as u32 - 1;
        self.fresh = (HEAP_TILES > 1).then_some((index, 1));
        Some((index, 0))
    }

    /// A reservation the title gave up: its mirror forgotten. Its tiles are not given back
    /// (lists in the air may still read them): leaked, counted.
    fn forget(&mut self, base: usize, len: usize) {
        let end = base + len;
        let gone: Vec<usize> = self.regions.range(base..end).map(|(&b, _)| b).collect();
        for b in gone {
            self.regions.remove(&b);
        }
        let tiles: Vec<usize> = self.tiles.keys().copied().filter(|&t| t >= base && t < end).collect();
        add(at::LEAKED, tiles.len() as u64);
        for t in tiles {
            self.tiles.remove(&t);
        }
        self.pending.retain(|&(t, _, _)| t < base || t >= end);
        let kept: Vec<(usize, usize)> = self.gpu_written.iter().map(|(&a, &b)| (a, b)).filter(|&(a, b)| b <= base || a >= end).collect();
        self.gpu_written = kept.into_iter().collect();
    }

    /// The host fence's finished value, and what of ours the card is done with freed.
    fn reclaim(&mut self) -> u64 {
        // SAFETY: a plain query.
        let done = self.host_fence.as_ref().map_or(0, |f| unsafe { f.GetCompletedValue() });
        while let Some(&(v, end)) = self.inflight.front()
            && v <= done
        {
            self.ring_free = end;
            self.inflight.pop_front();
        }
        self.retire.retain(|(v, _)| *v > done);
        done
    }

    // -----------------------------------------------------------------------------------------
    // The sweep.

    /// The 4 KiB pages of `spans` the title wrote since their tiles were last swept, by the
    /// write watch's journal; every page of the tiles of a span it cannot answer for.
    fn sweep(&mut self, spans: &[(usize, usize)]) -> Vec<usize> {
        crate::watch::ask_ahead(spans);
        // (tile, its journal page, the asking it was swept after before this one)
        let mut stale: Vec<(usize, usize, u64)> = Vec::new();
        let mut whole: Vec<usize> = Vec::new();
        for &(lo, hi) in spans {
            add(at::SPAN_BYTES, (hi - lo) as u64);
            let Some((now, written)) = crate::watch::writes(lo, hi, false) else {
                add(at::UNWATCHED, 1);
                whole.extend((lo & !(TILE - 1)..hi).step_by(TILE).filter(|t| self.tiles.contains_key(t)));
                continue;
            };
            self.last_asking = self.last_asking.max(now);
            for (p, asking) in written {
                let t = p * crate::watch::PAGE;
                if t + TILE <= lo || t >= hi {
                    continue;
                }
                if !self.tiles.contains_key(&t) {
                    // Committed since its use was placed: memory now.
                    self.give_late(t);
                }
                let Some(tile) = self.tiles.get_mut(&t) else { continue };
                if asking <= tile.seen {
                    continue;
                }
                stale.push((t, p, tile.seen));
                tile.seen = now.max(asking);
            }
        }
        crate::watch::ask_ahead_done();
        // Of each stale tile, the 4 KiB pages the journal says were written after it was last
        // swept; all sixteen for one never swept, or where the journal does not know.
        let known: Vec<(usize, u64)> = stale.iter().filter(|s| s.2 != 0).map(|&(_, p, seen)| (p, seen)).collect();
        let mut parts = crate::watch::parts_written(&known).into_iter();
        let mut pages: Vec<usize> = Vec::new();
        for (t, _, seen) in stale {
            let mask = if seen == 0 { u16::MAX } else { parts.next().filter(|&m| m != 0).unwrap_or(u16::MAX) };
            pages.extend((0..PAGES_PER_TILE).filter(|k| mask & (1 << k) != 0).map(|k| t + k * PAGE));
        }
        for t in whole {
            pages.extend((0..PAGES_PER_TILE).map(|k| t + k * PAGE));
        }
        pages.sort_unstable();
        pages.dedup();
        pages
    }

    /// Tile `t`, in a use's span but given no memory when the use was placed (nothing of it was
    /// committed then), given memory now that the title wrote it.
    fn give_late(&mut self, t: usize) {
        let Some((b, region)) = self.region_of(t) else { return };
        let (w, _) = plan::tile_place(b, t);
        if region.windows.get(w).is_none_or(Option::is_none) {
            return;
        }
        let holes = crate::tiled::unreadable_pages(t);
        if holes == u16::MAX {
            return;
        }
        if self.room_for(1).is_err() || !self.give(t, holes) {
            // Its bytes cannot reach the card: the uses over it read zeros there.
            add(at::LOST, 1);
        }
    }

    /// The hashes of `pages` compared with what was sent: the chunks that differ, as runs to
    /// send, and what was sent brought up to date.
    fn apply_hashes(&mut self, pages: &[usize], hashes: &[Option<[u64; CHUNKS]>]) -> Vec<(usize, usize)> {
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for (&pg, h) in pages.iter().zip(hashes) {
            let t = pg & !(TILE - 1);
            let k = (pg - t) / PAGE;
            let Some(tile) = self.tiles.get_mut(&t) else { continue };
            add(at::HASHED, 1);
            let Some(h) = h else {
                tile.holes |= 1 << k;
                continue;
            };
            tile.holes &= !(1 << k);
            let slot = &mut tile.sent[k];
            if slot.is_none() {
                if h.iter().all(|&x| x == BLANK_CHUNK) {
                    continue;
                }
                *slot = Some(Box::new(BLANK_PAGE));
            }
            let Some(sent) = slot.as_deref_mut() else { continue };
            for c in 0..CHUNKS {
                if h[c] != sent[c] {
                    sent[c] = h[c];
                    crate::tiled::extend_runs(&mut runs, pg + c * CHUNK, CHUNK);
                }
            }
        }
        runs
    }

    // -----------------------------------------------------------------------------------------
    // The upload.

    /// A list of ours for the host's queue, reset and open, retired past host fence value `done`.
    fn take_list(&mut self, finished: u64, done: u64) -> Option<ID3D12GraphicsCommandList> {
        let i = match self.lists.iter().position(|l| l.done <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain creation of our own objects.
                let made = unsafe {
                    (|| -> windows::core::Result<UpList> {
                        let alloc: ID3D12CommandAllocator = self.dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList = self.dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)?;
                        list.Close()?;
                        Ok(UpList { alloc, list, done: 0 })
                    })()
                };
                let made = made.ok()?;
                crate::host::name(&made.list, || "pool mirror: the submission's upload".into());
                self.lists.push(made);
                self.lists.len() - 1
            }
        };
        let l = &mut self.lists[i];
        l.done = done;
        // SAFETY: the card is done with the list and its allocator (its value has passed).
        unsafe {
            l.alloc.Reset().ok()?;
            l.list.Reset(&l.alloc, None).ok()?;
        }
        Some(l.list.clone())
    }

    /// Upload memory for `total` bytes of the submission that finishes at host fence value
    /// `done`: the ring if they fit, else a buffer of their own retired past `done`.
    /// (buffer, its mapping at the bytes' start, their offset in the buffer)
    fn staging(&mut self, total: usize, done: u64) -> Option<(ID3D12Resource, *mut u8, u64)> {
        if self.ring.is_none() {
            let (r, p) = self.upload_buffer(RING)?;
            crate::host::name(&r, || "pool mirror: upload ring".into());
            self.ring = Some((r, p));
        }
        if let Some(at) = plan::ring_fit(self.ring_write, self.ring_free, total, RING) {
            let (r, p) = self.ring.clone()?;
            self.ring_write = at + total as u64;
            self.inflight.push_back((done, self.ring_write));
            let off = at % RING as u64;
            // SAFETY: inside the ring's mapping (`ring_fit` never wraps).
            return Some((r, unsafe { p.add(off as usize) }, off));
        }
        add(at::OWN_BUFFERS, 1);
        let (r, p) = self.upload_buffer(total.next_multiple_of(1 << 20))?;
        crate::host::name(&r, || "pool mirror: one submission's upload".into());
        self.retire.push((done, r.clone()));
        Some((r, p, 0))
    }

    fn upload_buffer(&self, bytes: usize) -> Option<(ID3D12Resource, *mut u8)> {
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: plain creation and mapping of an upload buffer of ours.
        unsafe {
            self.dev
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &crate::tiled::buffer_desc(bytes as u64, D3D12_RESOURCE_FLAG_NONE),
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut r,
                )
                .ok()?;
            let r = r?;
            crate::host::vidbook::book(&self.dev, &r, crate::host::vidbook::Kind::PoolMirror);
            let mut p = std::ptr::null_mut();
            r.Map(0, None, Some(&mut p)).ok()?;
            Some((r, p.cast()))
        }
    }

    /// The submission's upload list: `runs` read from title memory and copied into the mirror,
    /// then, with the check due, samples of `spans` copied out of it. `None`: nothing to do.
    fn record(&mut self, runs: &[(usize, usize)], spans: &[(usize, usize)], finished: u64, done: u64) -> Option<ID3D12CommandList> {
        // The pieces: (window buffer, offset in it, title address, bytes).
        let mut pieces: Vec<(ID3D12Resource, u64, usize, usize)> = Vec::with_capacity(runs.len());
        for &(a, n) in runs {
            let Some((b, region)) = self.region_of(a) else { continue };
            for (w, off, at, len) in plan::cut_at_windows(b, a, n.min(b + region.len - a)) {
                if let Some(Some(win)) = region.windows.get(w) {
                    pieces.push((win.res.clone(), off, at, len));
                }
            }
        }
        let total: usize = pieces.iter().map(|p| p.3).sum();
        let sampling = self.check.due();
        if total == 0 && !sampling {
            return None;
        }
        // Upload memory first: once the list is open, every way out closes it.
        let staging = if total > 0 { Some(self.staging(total, done)?) } else { None };
        let list = self.take_list(finished, done)?;
        // (window buffer, sampled) of every window touched, in order.
        let mut touched: Vec<(ID3D12Resource, bool)> = Vec::new();
        if let Some((staging, data, base)) = staging {
            let mut off = 0usize;
            for (win, woff, at, len) in &pieces {
                // SAFETY: inside the staging (`total` bytes from `data`).
                let dst = unsafe { std::slice::from_raw_parts_mut(data.add(off), *len) };
                if !crate::host::read_into(*at as *const u8, dst) {
                    // A page went away since it was swept: zeros, as the card reads unmapped.
                    dst.fill(0);
                }
                // SAFETY: an open list of ours; live buffers; inside both.
                unsafe { list.CopyBufferRegion(win, *woff, &staging, base + off as u64, *len as u64) };
                if !touched.iter().any(|(w, _)| w.as_raw() == win.as_raw()) {
                    touched.push((win.clone(), false));
                }
                off += len;
            }
            add(at::UP_BYTES, total as u64);
            add(at::COPIES, pieces.len() as u64);
        }
        if sampling {
            let samples = self.samples(spans);
            let mut ready: Vec<D3D12_RESOURCE_BARRIER> = Vec::new();
            for (_, buffer, _) in &samples {
                match touched.iter_mut().find(|(w, _)| w.as_raw() == buffer.as_raw()) {
                    Some((w, sampled)) if !*sampled => {
                        ready.push(crate::host::transition(w, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE));
                        *sampled = true;
                    }
                    Some(_) => {}
                    // Not written in this list: promoted to a copy source by its first copy.
                    None => touched.push((buffer.clone(), true)),
                }
            }
            if !ready.is_empty() {
                // SAFETY: an open list of ours; live buffers in the states named.
                unsafe { list.ResourceBarrier(&ready) };
            }
            if let Some(fence) = self.host_fence.clone() {
                let asking = self.last_asking;
                self.check.record(&self.dev, &list, &samples, &fence, done, asking);
            }
        }
        // Every window back to the common state, as every buffer is at the start of an
        // `ExecuteCommandLists` call: the lists behind ours use the mirror by implicit promotion.
        let back: Vec<D3D12_RESOURCE_BARRIER> = touched
            .iter()
            .map(|(w, sampled)| {
                let from = if *sampled { D3D12_RESOURCE_STATE_COPY_SOURCE } else { D3D12_RESOURCE_STATE_COPY_DEST };
                crate::host::transition(w, from, D3D12_RESOURCE_STATE_COMMON)
            })
            .collect();
        // SAFETY: an open list of ours; live buffers in the states named.
        unsafe {
            if !back.is_empty() {
                list.ResourceBarrier(&back);
            }
            list.Close().ok()?;
        }
        list.cast().ok()
    }

    /// Pages of `spans` the mirror holds and shaders were never declared to write, for the
    /// check: (title page, window buffer, offset there).
    fn samples(&mut self, spans: &[(usize, usize)]) -> Vec<(usize, ID3D12Resource, u64)> {
        let (tiles, written) = (&self.tiles, &self.gpu_written);
        let picks = self.check.pick(spans, |p| {
            let t = p & !(TILE - 1);
            tiles.get(&t).is_some_and(|tile| tile.holes & (1 << ((p - t) / PAGE)) == 0) && !plan::meets(written, p, p + PAGE)
        });
        picks
            .into_iter()
            .filter_map(|p| {
                let (b, region) = self.region_of(p)?;
                let (w, off) = plan::window_of(b, p, p + PAGE)?;
                let win = region.windows.get(w)?.as_ref()?;
                Some((p, win.res.clone(), off))
            })
            .collect()
    }

    /// The ten-second line.
    fn say(&mut self) {
        let now = crate::host::now_ms();
        if now < self.line.1 + 10_000 {
            return;
        }
        let frame = crate::frame::current();
        let frames = frame.saturating_sub(self.line.0).max(1) as f64;
        let s: [u64; N_STATS] = std::array::from_fn(|i| STATS[i].load(Ordering::Relaxed));
        let d: [u64; N_STATS] = std::array::from_fn(|i| s[i].saturating_sub(self.line.2[i]));
        let per = |i: usize| d[i] as f64 / frames;
        let windows = self.regions.values().map(|r| r.windows.iter().filter(|w| w.is_some()).count()).sum::<usize>();
        tracing::info!(
            "pool mirror (DILIH_POOL_MIRROR): {} regions ({} MB), {} windows, {} MB of tiles in {} heaps ({} MB of heaps), {} mapping calls in all; \
             per frame: {:.1} submissions, {:.1} spans swept over {:.1} MB, {:.0} pages hashed, {:.2} MB sent in {:.0} copies, \
             {:.2} ms sweeping, {:.2} ms hashing, {:.2} ms sending, {:.2} buffers of a submission's own; {:.1} MB declared written by shaders; \
             uses placed {} in all; turned down: {} under DILIH_POOL_MIRROR_MIN_KB, {} across a 1 GiB window, {} over DILIH_POOL_MIRROR_MB, \
             {} past nine tenths of the card's budget, {} no device or buffer; {} tiles written with no memory to be had, {} spans not write-watched, \
             {} tiles leaked, {:.0} chunks of copies at their place not sent{}",
            self.regions.len(),
            self.regions.values().map(|r| r.len).sum::<usize>() >> 20,
            windows,
            (self.tiles.len() * TILE) >> 20,
            self.heaps.len(),
            (self.heaps.len() * HEAP_TILES as usize * TILE) >> 20,
            s[at::MAPS],
            per(at::SUBMISSIONS),
            per(at::SPANS),
            per(at::SPAN_BYTES) / (1 << 20) as f64,
            per(at::HASHED),
            per(at::UP_BYTES) / (1 << 20) as f64,
            per(at::COPIES),
            per(at::SWEEP_US) / 1000.0,
            per(at::HASH_US) / 1000.0,
            per(at::UP_US) / 1000.0,
            per(at::OWN_BUFFERS),
            per(at::DECLARED) / (1 << 20) as f64,
            s[at::PLACED],
            s[at::SMALL],
            s[at::ACROSS],
            s[at::FULL],
            s[at::CARD_FULL],
            s[at::NO_DEVICE],
            s[at::LOST],
            s[at::UNWATCHED],
            s[at::LEAKED],
            per(at::PLACED_CHUNKS),
            self.check.line(),
        );
        self.line = (frame, now, s);
    }
}

// ---------------------------------------------------------------------------------------------
// Hooks for `crate::host` and `crate::tiled`.

/// Right before the host's queue is given a submission's lists, on the thread that gives them:
/// the tiles given memory since the last time mapped, one call per window and heap. They are
/// on the queue before the upload list of any submission that copies into them.
pub(crate) fn map_pending(queue: &ID3D12CommandQueue) {
    if !on() {
        return;
    }
    let mut g = lock_state();
    let Some(s) = g.as_mut() else { return };
    if s.pending.is_empty() {
        return;
    }
    let pending = std::mem::take(&mut s.pending);
    // (region base, window) -> (tile address, (heap, tile in heap))
    let mut by: BTreeMap<(usize, usize), Vec<(usize, (u32, u32))>> = BTreeMap::new();
    for (t, heap, at) in pending {
        if let Some((b, _)) = s.region_of(t) {
            by.entry((b, plan::tile_place(b, t).0)).or_default().push((t, (heap, at)));
        }
    }
    let mut calls = 0u64;
    for ((b, w), tiles) in by {
        let Some(Some(win)) = s.regions.get(&b).and_then(|r| r.windows.get(w)) else { continue };
        for (heap, runs) in crate::tiled::mapping_runs(b + w * WINDOW, &tiles) {
            let Some(heap) = s.heaps.get(heap as usize) else { continue };
            let starts: Vec<D3D12_TILED_RESOURCE_COORDINATE> =
                runs.iter().map(|&(x, _, _)| D3D12_TILED_RESOURCE_COORDINATE { X: x, ..Default::default() }).collect();
            let sizes: Vec<D3D12_TILE_REGION_SIZE> =
                runs.iter().map(|&(_, _, n)| D3D12_TILE_REGION_SIZE { NumTiles: n, UseBox: false.into(), ..Default::default() }).collect();
            let firsts: Vec<u32> = runs.iter().map(|&(_, t, _)| t).collect();
            let counts: Vec<u32> = runs.iter().map(|&(_, _, n)| n).collect();
            let flags = vec![D3D12_TILE_RANGE_FLAG_NONE; runs.len()];
            // SAFETY: a live reserved buffer and heap of ours; five arrays of `runs.len()` entries
            // that live through the call, inside the window (tiles of it) and the heap; the
            // thread that sends to the queue, right before it sends.
            unsafe {
                queue.UpdateTileMappings(
                    &win.res,
                    starts.len() as u32,
                    Some(starts.as_ptr()),
                    Some(sizes.as_ptr()),
                    heap,
                    flags.len() as u32,
                    Some(flags.as_ptr()),
                    Some(firsts.as_ptr()),
                    Some(counts.as_ptr()),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
            }
            calls += 1;
        }
    }
    add(at::MAPS, calls);
    // SAFETY: a plain query of the device.
    if let Err(e) = unsafe { s.dev.GetDeviceRemovedReason() } {
        tracing::error!(%e, calls, "DILIH_POOL_MIRROR: the device is removed right after mapping the mirror's tiles");
    }
}

/// Before the host's queue runs a submission (on the thread that prepares it): the sweep and
/// the upload. `behind`: the host's fence and the last value given on it (the submission's
/// own signal is a higher one, and our list runs first in it). `uses`: the ranges its lists use
/// over images of ours (start, end; joined); `writes`: the ranges its shaders were declared to
/// write there (address, bytes). The list to run first, if there is anything to send.
pub(crate) fn before_execute(behind: (&ID3D12Fence, u64), uses: &[(usize, usize)], writes: &[(usize, usize)]) -> Option<ID3D12CommandList> {
    if !on() || (uses.is_empty() && writes.is_empty()) {
        return None;
    }
    let _submitting = SUBMITTING.lock().unwrap_or_else(|e| e.into_inner());
    let started = std::time::Instant::now();
    let done = behind.1 + 1;
    let (pages, spans) = {
        let mut g = lock_state();
        let s = g.as_mut()?;
        if s.host_fence.is_none() {
            s.host_fence = Some(behind.0.clone());
        }
        let regions: BTreeMap<usize, usize> = s.regions.iter().map(|(&b, r)| (b, r.len)).collect();
        // What shaders may write in the regions: never sent over by a gap, never sampled.
        let mut declared = 0u64;
        for &(a, n) in writes {
            for (_, from, to) in plan::clip_to_regions(&[(a, a + n)], &regions) {
                plan::insert(&mut s.gpu_written, from, to);
                declared += (to - from) as u64;
            }
        }
        add(at::DECLARED, declared);
        s.check.land();
        let clipped = plan::clip_to_regions(uses, &regions);
        if clipped.is_empty() {
            return None;
        }
        add(at::SUBMISSIONS, 1);
        let spans = plan::spans(&clipped, ASK_GAP);
        add(at::SPANS, spans.len() as u64);
        (s.sweep(&spans), spans)
    };
    add(at::SWEEP_US, started.elapsed().as_micros() as u64);
    // Hashed without the state's lock (placing goes on meanwhile), on the wide threads.
    let hashing = std::time::Instant::now();
    let hashes = crate::tiled::hash_pages(&pages);
    add(at::HASH_US, hashing.elapsed().as_micros() as u64);
    let sending = std::time::Instant::now();
    let mut g = lock_state();
    let s = g.as_mut()?;
    let runs = s.apply_hashes(&pages, &hashes);
    let runs = plan::coalesce(&runs, MAX_GAP, |a, b| plan::meets(&s.gpu_written, a, b));
    let finished = s.reclaim();
    let list = s.record(&runs, &spans, finished, done);
    add(at::UP_US, sending.elapsed().as_micros() as u64);
    s.say();
    list
}

/// (`DILIH_COPIES_IN_PLACE`) A title buffer copy into `[at, at + len)` is done by the card at its
/// place in a list, and title memory took the same bytes: the chunks the range holds whole
/// count as sent, so the sweep does not send them over what the card makes of them.
pub(crate) fn placed(at: usize, len: usize) {
    if !on() || len < CHUNK || !owns(at, at + len) {
        return;
    }
    let (from, to) = (at.next_multiple_of(CHUNK), (at + len) & !(CHUNK - 1));
    if from >= to {
        return;
    }
    let mut g = lock_state();
    let Some(s) = g.as_mut() else { return };
    let mut page = [0u8; PAGE];
    let mut pg = from & !(PAGE - 1);
    while pg < to {
        let t = pg & !(TILE - 1);
        let k = (pg - t) / PAGE;
        if let Some(tile) = s.tiles.get_mut(&t)
            && tile.holes & (1 << k) == 0
            && crate::host::read_into(pg as *const u8, &mut page)
        {
            let sent = tile.sent[k].get_or_insert_with(|| Box::new(BLANK_PAGE));
            let (a, b) = (from.max(pg) - pg, to.min(pg + PAGE) - pg);
            for c in a / CHUNK..b / CHUNK {
                sent[c] = crate::tiled::fingerprint_of(&page[c * CHUNK..(c + 1) * CHUNK]);
            }
            add(at::PLACED_CHUNKS, ((b - a) / CHUNK) as u64);
        }
        pg += PAGE;
    }
}

/// The windows a set of tiles lies in (for tests of the mapping's grouping).
#[cfg(test)]
fn windows_of(base: usize, tiles: &[usize]) -> std::collections::BTreeSet<usize> {
    tiles.iter().map(|&t| plan::tile_place(base, t).0).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_map_into_their_own_window() {
        let base = 0x20_0000_0000usize;
        let tiles = [base, base + TILE, base + WINDOW - TILE, base + WINDOW, base + WINDOW + 2 * TILE];
        assert_eq!(windows_of(base, &tiles), [0, 1].into_iter().collect());
        // Runs are numbered from each window's start, as the window's buffer counts them.
        let w0: Vec<(usize, (u32, u32))> = vec![(base, (0, 5)), (base + TILE, (0, 6)), (base + WINDOW - TILE, (0, 7))];
        let runs = crate::tiled::mapping_runs(base, &w0);
        assert_eq!(runs.get(&0), Some(&vec![(0, 5, 2), ((WINDOW / TILE - 1) as u32, 7, 1)]));
        let w1: Vec<(usize, (u32, u32))> = vec![(base + WINDOW, (1, 0)), (base + WINDOW + 2 * TILE, (1, 1))];
        let runs = crate::tiled::mapping_runs(base + WINDOW, &w1);
        assert_eq!(runs.get(&1), Some(&vec![(0, 0, 1), (2, 1, 1)]));
    }
}
