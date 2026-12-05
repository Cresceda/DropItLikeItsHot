//! The title's garlic memory in the card's memory (`DILIH_GARLIC_CARD=1`, read at the start; off
//! by default). First slice of a port of the contributed `cardmem.rs` (a VIctory-family fork,
//! its `VICTORY_GARLIC_CARD`; author to be named, see `CREDITS.md`), rewritten for DILIH.
//!
//! On the console, garlic memory is write-combined for the CPU and the GPU's own: the CPU writes
//! it fast, reads it slowly, and the title reads results back only through its buffer locks. The
//! engine commits one large garlic heap at its start (`XMemVirtualAlloc(0, 2,199 MB, 0x20003000,
//! 0x283, 0x2404)`, at 0xd49400000 in our runs). Without this switch that commit is write-watched
//! private memory in the PC's RAM, and every title buffer and window over it gets a host copy
//! kept current from the CPU's writes (`crate::shadow`).
//!
//! With the switch the commit lies in the card's memory instead:
//! - GPU upload heaps (resizable BAR) of [`PIECE`] bytes whose CPU views are steered to lie back
//!   to back from exactly the address the title is given (`steer`; only from an exe linked
//!   without `HIGH_ENTROPY_VA`, `scripts\garlic-exe.ps1`);
//! - one reserved buffer over the region, its 64 KiB tiles mapped onto those heaps ([`tile`]);
//! - title buffers and windows inside the region are slices of that buffer, "in place" for the
//!   rest of the layer (`crate::inplace::Placed`, handed out by `crate::port::place_for`): no
//!   copy, no write watching, no refresh or copy-back. The title's CPU writes through the BAR,
//!   shaders read and write the same bytes.
//!
//! Measured by the contributor on an RTX 5070 (12 GB): the CPU writes the BAR at 28.8 GB/s and
//! reads it at 0.01 GB/s (some 3,000 times slower than RAM). One GPU upload heap above about
//! 1,100 MB is slow for shaders (atomics 110 us instead of 7-9); 256 MB heaps under one reserved
//! buffer are not. Steering 2.2 GB from an exe without `HIGH_ENTROPY_VA` holds the address space
//! some 113 ms in all (16 ms the longest window), plus 650 ms of `Map`.
//!
//! Reads of the region on the CPU (the safety rule): the title reads it only through its buffer
//! locks (`crate::lockmeter::locked`, counted by mode here); a read of ours goes through the card
//! ([`read`]: a copy into read-back memory), as texture refreshes do. Every other CPU read of
//! ours that lands in the region is a bug, counted with its first site ([`layer_read`], from
//! `crate::safecopy::copy`).
//!
//! Fallbacks, each said once and counted on the line: the switch off (nothing here runs past one
//! atomic load), a commit under [`LEAST_COMMIT`], an exe with `HIGH_ENTROPY_VA`, no host device,
//! a card that is not NVIDIA's (the steering was measured there alone), no GPU upload heaps (no
//! resizable BAR), no tiled resources, the region not fitting under 80 % of the card's budget
//! (`crate::rebar::card_room`), a steering that missed, a tile mapping or first read that failed.
//! Then the commit is made the PC's way, as without the switch.
//!
//! Not in this slice (the contributed module has them; the integration plan is in the report on
//! branch `feat/garlic-card`): the register of GPU writes in flight that reads wait for, the book
//! of writes per page for textures over the region, fills and copies done on the card in front
//! of a submission, places under the 32-bit heap (`commit_at`; ours is the heap twin), heap views
//! of unknown reach. The texture refresh reads such textures through the card whenever it is
//! asked; what is in flight on the card is not waited for (as the CPU read before did not).

use std::panic::Location;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;
use windows_sys::Win32::System::Memory as mem;

mod read;
mod steer;
#[cfg(test)]
mod tests;

pub(crate) use read::read;
use steer::{Heap, Steered};

/// The console's page, and the host's allocation granularity.
const PAGE: usize = 64 << 10;
/// What the region's address and size are rounded to.
const GRAIN: usize = 2 << 20;
/// The least commit that is steered: the engine's garlic heap (2,199 MB) and nothing smaller.
const LEAST_COMMIT: usize = 1 << 30;
/// The size of the GPU upload heaps a region is made of (one allocation above ~1,100 MB is slow
/// for shaders); a multiple of [`GRAIN`].
const PIECE: usize = 256 << 20;
/// The card's tile.
const TILE: usize = D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES as usize;
/// The bytes at the start of each heap read through the card before the region is entered.
const FIRST_READ: usize = 256;
/// NVIDIA's PCI vendor id: the only cards the steering was measured on.
const NVIDIA: u32 = 0x10de;

/// `DILIH_GARLIC_CARD=1`, read once.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("DILIH_GARLIC_CARD").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("title garlic memory goes into the card's memory where it can (DILIH_GARLIC_CARD=1)");
        }
        on
    })
}

/// Held while a view is steered (all free address space is reserved then).
static SPACE: Mutex<()> = Mutex::new(());

/// The address-space lock, for `xmem`'s own reservations: taken there, they wait for a steering
/// instead of failing in its window. `None` with the switch off.
pub fn address_space() -> Option<MutexGuard<'static, ()>> {
    on().then(|| SPACE.lock().unwrap_or_else(|e| e.into_inner()))
}

// ---------------------------------------------------------------------------------------------
// The region.

/// The region's start and end for questions without a lock (end 0: none).
static BOUNDS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// The card's memory under the region; kept to the process's end.
static REGION: OnceLock<Region> = OnceLock::new();

struct Region {
    at: usize,
    /// (Before the heaps: let go of first.) The reserved buffer over all of the region.
    buffer: ID3D12Resource,
    /// Its GPU address: that of the region's first byte.
    gpu: u64,
    heaps: Vec<Heap>,
}

// SAFETY: D3D12 resources and heaps are free-threaded; the views are only written through.
unsafe impl Send for Region {}
// SAFETY: as above.
unsafe impl Sync for Region {}

/// `[at, at + max(len, 1))`'s end, at the address space's end at most.
fn span(at: usize, len: usize) -> usize {
    at.saturating_add(len.max(1))
}

/// Whether `[at, at + max(len, 1))` meets `[start, end)`.
fn touches_in(start: usize, end: usize, at: usize, len: usize) -> bool {
    at < end && span(at, len) > start
}

/// Whether `[at, at + max(len, 1))` lies inside `[start, end)`.
fn covers_in(start: usize, end: usize, at: usize, len: usize) -> bool {
    at >= start && span(at, len) <= end
}

/// Whether any byte of `[at, at + max(len, 1))` is in the card's memory. One atomic load with
/// the switch off or before the commit.
#[inline]
pub fn touches(at: usize, len: usize) -> bool {
    let end = BOUNDS[1].load(Ordering::Acquire);
    end != 0 && touches_in(BOUNDS[0].load(Ordering::Acquire), end, at, len)
}

/// Whether all of `[at, at + max(len, 1))` is in the card's memory.
#[inline]
pub fn covers(at: usize, len: usize) -> bool {
    let end = BOUNDS[1].load(Ordering::Acquire);
    end != 0 && covers_in(BOUNDS[0].load(Ordering::Acquire), end, at, len)
}

/// Cuts the window cell `cell` (start, length) that an ask `[address, end)` falls in at the
/// region's edges, keeping the ask's side; `None` for an ask across an edge (no window holds the
/// card's memory and other memory: they are different buffers). The cell as it is with no region.
/// (The garlic heap ends at 0xdd2b00000 and the 4 MiB cell `[0xdd2800000, 0xdd2c00000)` holds
/// both sides.)
pub(crate) fn clip(address: u64, end: u64, cell: (u64, u64)) -> Option<(u64, u64)> {
    let stop = BOUNDS[1].load(Ordering::Acquire) as u64;
    if stop == 0 {
        return Some(cell);
    }
    let start = BOUNDS[0].load(Ordering::Acquire) as u64;
    let clipped = clip_by(Some((start, stop - start)), address, end, cell);
    if clipped.is_none() {
        refused(Refused::Straddle, address, end.saturating_sub(address));
    }
    clipped
}

/// [`clip`] against `regions` (start, length).
fn clip_by(regions: impl IntoIterator<Item = (u64, u64)>, address: u64, end: u64, cell: (u64, u64)) -> Option<(u64, u64)> {
    let end = end.max(address + 1);
    let (mut from, mut to) = (cell.0, cell.0 + cell.1);
    for (start, len) in regions {
        let stop = start + len;
        if start >= to || stop <= from {
            continue;
        }
        if address >= start && end <= stop {
            (from, to) = (from.max(start), to.min(stop));
        } else if end <= start {
            to = to.min(start);
        } else if address >= stop {
            from = from.max(stop);
        } else {
            return None;
        }
    }
    (to > from).then_some((from, to - from))
}

/// Title memory `[start, start + len)` as a slice of the region's buffer, for a title buffer or
/// a window (`crate::port::place_for`); `None` where it is not all in the region (a buffer across
/// the edge is counted and keeps its copy, as before).
pub(crate) fn place_for(start: u64, len: u64) -> Option<crate::inplace::Placed> {
    let (at, n) = (start as usize, len as usize);
    if !touches(at, n) {
        return None;
    }
    if !covers(at, n) {
        refused(Refused::Straddle, start, len);
        return None;
    }
    let region = REGION.get()?;
    let bias = (at - region.at) as u64;
    PLACED[0].fetch_add(1, Ordering::Relaxed);
    PLACED[1].fetch_add(len, Ordering::Relaxed);
    Some(crate::inplace::Placed { buffer: region.buffer.clone(), heap: region.heaps[0].heap.clone(), gpu: region.gpu + bias, bias })
}

/// Since the start: title buffers and windows handed out as slices of the region, their bytes.
static PLACED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

// ---------------------------------------------------------------------------------------------
// Making the region.

fn buffer_desc(width: u64) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: width,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        // Shaders write title memory: unordered access.
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    }
}

/// Since the start: commits put in the card's memory; gone the PC's way although asked (no card,
/// no heap, no room, steering or tiling missed); left there as the exe carries `HIGH_ENTROPY_VA`;
/// smaller than [`LEAST_COMMIT`].
static COMMITS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const C_PUT: usize = 0;
const C_FELL: usize = 1;
const C_ENTROPY: usize = 2;
const C_SMALL: usize = 3;

/// Whether `said` was not set yet (and sets it).
fn once(said: &AtomicBool) -> bool {
    !said.swap(true, Ordering::Relaxed)
}

/// A commit that falls back the PC's way: counted, said once per reason.
fn fell(said: &AtomicBool, why: &str) -> Option<usize> {
    COMMITS[C_FELL].fetch_add(1, Ordering::Relaxed);
    if once(said) {
        tracing::warn!("DILIH_GARLIC_CARD=1: {why}; title garlic memory stays in the PC's memory");
    }
    None
}

/// Puts the title's garlic commit of `size` bytes, to lie in `[lowest, highest]` on `align`, into
/// the card's memory ([`steer::steer`], [`tile`]) and gives its address; `None`: nothing is left
/// of it and the caller commits the PC's way. One region per run: the engine's heap.
pub fn commit(size: usize, lowest: usize, highest: usize, align: usize) -> Option<usize> {
    if !on() || size == 0 {
        return None;
    }
    static SAID: [AtomicBool; 8] = [const { AtomicBool::new(false) }; 8];
    if size < LEAST_COMMIT {
        COMMITS[C_SMALL].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    if BOUNDS[1].load(Ordering::Acquire) != 0 {
        return fell(&SAID[0], "a second garlic commit (one region a run)");
    }
    if !steer::steerable() {
        COMMITS[C_ENTROPY].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let Some(host) = crate::host::host() else {
        return fell(&SAID[1], "no host device");
    };
    let vendor = host.card().map_or(0, |c| c.vendor);
    if vendor != NVIDIA {
        return fell(&SAID[2], &format!("the card (vendor {vendor:#x}) is not NVIDIA's, the steering was measured there alone"));
    }
    if !host.mapped_card_memory() {
        return fell(&SAID[3], "the card has no memory the CPU maps (no GPU upload heap: resizable BAR off, or the driver or Windows too old)");
    }
    if !tiled(&host.device) {
        return fell(&SAID[4], "the card maps no reserved buffer's tiles onto heaps (TiledResourcesTier 0)");
    }
    let bytes = size.next_multiple_of(GRAIN);
    let video = host.video_memory();
    if !crate::rebar::card_room(video, bytes as u64) {
        let [budget, used, ..] = video.unwrap_or_default();
        return fell(&SAID[5], &format!("{} MB would pass 80 % of the card's budget ({} of {} MB in use)", bytes >> 20, used >> 20, budget >> 20));
    }
    let steered = match steer::steer(&host.device, size, lowest, highest, align, PIECE) {
        Ok(steered) => steered,
        Err(missed) => {
            COMMITS[C_FELL].fetch_add(1, Ordering::Relaxed);
            tracing::warn!(size, "DILIH_GARLIC_CARD=1: THE CARD'S HEAPS COULD NOT BE STEERED to the title's address, all were let go and the commit goes into the PC's memory: {missed}");
            return None;
        }
    };
    finish(host, steered, size, video)
}

/// Whether `device` maps a reserved buffer's tiles onto heaps.
fn tiled(device: &ID3D12Device) -> bool {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a structure of its own size.
    let asked = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32) };
    asked.is_ok() && options.TiledResourcesTier.0 >= D3D12_TILED_RESOURCES_TIER_1.0
}

/// The tile ranges of heaps at (offset, bytes) in a region: (first tile, tiles) each.
fn tile_ranges(heaps: &[(usize, usize)]) -> Vec<(u32, u32)> {
    heaps.iter().map(|&(offset, bytes)| ((offset / TILE) as u32, bytes.div_ceil(TILE) as u32)).collect()
}

/// A reserved buffer of `bytes` whose tiles are mapped onto `heaps` in order, on the host's queue
/// (in order with every list), waited for on the CPU before anything names the buffer.
fn tile(device: &ID3D12Device, queue: &ID3D12CommandQueue, heaps: &[Heap], bytes: usize) -> windows::core::Result<ID3D12Resource> {
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: plain creation; the description outlives the call.
    unsafe { device.CreateReservedResource(&buffer_desc(bytes as u64), D3D12_RESOURCE_STATE_COMMON, None, &mut buffer)? };
    let buffer = buffer.ok_or_else(windows::core::Error::empty)?;
    let ranges = tile_ranges(&heaps.iter().map(|h| (h.offset, h.bytes)).collect::<Vec<_>>());
    for (h, &(first, tiles)) in heaps.iter().zip(&ranges) {
        let at = D3D12_TILED_RESOURCE_COORDINATE { X: first, ..Default::default() };
        let size = D3D12_TILE_REGION_SIZE { NumTiles: tiles, ..Default::default() };
        let (flags, from) = (D3D12_TILE_RANGE_FLAG_NONE, 0u32);
        // SAFETY: a live reserved buffer and heap of one device; one region of `tiles` tiles
        // from the heap's place, one range of as many from the heap's first byte.
        unsafe {
            queue.UpdateTileMappings(&buffer, 1, Some(&raw const at), Some(&raw const size), &h.heap, 1, Some(&raw const flags), Some(&raw const from), Some(&raw const tiles), D3D12_TILE_MAPPING_FLAG_NONE);
        }
    }
    read::signal_and_wait(device, queue)?;
    Ok(buffer)
}

/// Byte `i` of the mark written at the start of heap `heap`: different from every other heap's
/// at every byte of the first 256, never all zeros.
fn mark(heap: usize, i: usize) -> u8 {
    (heap as u8).wrapping_add(1).wrapping_mul(0x3b) ^ i as u8
}

/// After a steering: the reserved buffer over the heaps, the first bytes of every heap read
/// through it as zeros (the card zeroed and mapped them) and then as a mark the CPU wrote through
/// each heap's view (each heap lies at its place), zeroed again; the residency priority; the
/// region entered. Its address, or `None` with the heaps let go.
fn finish(host: &crate::host::Host, steered: Steered, size: usize, video: Option<[u64; 4]>) -> Option<usize> {
    let Steered { heaps, at, bytes, decoys, held, phases } = steered;
    let began = Instant::now();
    let buffer = match tile(&host.device, host.queue(), &heaps, bytes) {
        Ok(buffer) => buffer,
        Err(e) => {
            COMMITS[C_FELL].fetch_add(1, Ordering::Relaxed);
            tracing::warn!(at = format_args!("{at:#x}"), error = %e, "DILIH_GARLIC_CARD=1: the reserved buffer over the card's heaps was refused or not mapped in time: the commit goes into the PC's memory");
            // shortcut: on a timeout the queue may still map onto the heaps; they are kept (and
            // their views at the target, unused) rather than let go under the card.
            std::mem::forget(heaps);
            return None;
        }
    };
    let tile_ms = began.elapsed().as_secs_f64() * 1000.0;
    let began = Instant::now();
    let mut first = vec![0xffu8; FIRST_READ];
    let fresh = heaps.iter().all(|h| read::fetch(&buffer, h.offset as u64, &mut first) && first.iter().all(|&b| b == 0));
    let in_place = fresh
        && heaps.iter().enumerate().all(|(k, h)| {
            let marks: [u8; FIRST_READ] = std::array::from_fn(|i| mark(k, i));
            // SAFETY: the first bytes of the heap's own mapped view, which nothing else knows yet.
            unsafe { std::ptr::copy_nonoverlapping(marks.as_ptr(), h.view as *mut u8, FIRST_READ) };
            // (Out of the write-combining buffers before the card reads them.)
            std::sync::atomic::fence(Ordering::SeqCst);
            let seen = read::fetch(&buffer, h.offset as u64, &mut first) && first == marks;
            // SAFETY: as above; the title is given zeroed memory.
            unsafe { std::ptr::write_bytes(h.view as *mut u8, 0, FIRST_READ) };
            seen
        });
    std::sync::atomic::fence(Ordering::SeqCst);
    let settle_ms = began.elapsed().as_secs_f64() * 1000.0;
    if !in_place {
        COMMITS[C_FELL].fetch_add(1, Ordering::Relaxed);
        tracing::warn!(
            at = format_args!("{at:#x}"),
            fresh,
            "DILIH_GARLIC_CARD=1: {}: the commit goes into the PC's memory",
            if fresh { "a mark written through a heap's view did not read back through the region's buffer" } else { "the card's fresh memory did not read back as zeros" }
        );
        drop(buffer);
        drop(heaps);
        return None;
    }
    // High, not maximum: the ray-tracing structures keep the first claim on the card
    // (`DILIH_HOT_RESIDENCY`) when the card is past its budget.
    if let Ok(device) = host.device.cast::<ID3D12Device1>() {
        for h in &heaps {
            if let Ok(pageable) = h.heap.cast::<ID3D12Pageable>() {
                // SAFETY: a live heap of the device's; one priority for one object.
                let _ = unsafe { device.SetResidencyPriority(1, &Some(pageable), &D3D12_RESIDENCY_PRIORITY_HIGH) };
            }
        }
    }
    let count = heaps.len();
    crate::host::name(&buffer, || format!("title garlic memory in the card's memory {at:#x}+{bytes:#x}"));
    for (k, h) in heaps.iter().enumerate() {
        crate::host::name(&h.heap, || format!("title garlic memory, heap {} of {count} at {:#x}+{:#x}", k + 1, h.view, h.bytes));
    }
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    if REGION.set(Region { at, buffer, gpu, heaps }).is_err() {
        return fell(&AtomicBool::new(false), "a region was entered meanwhile");
    }
    BOUNDS[0].store(at, Ordering::Release);
    BOUNDS[1].store(at + bytes, Ordering::Release);
    COMMITS[C_PUT].fetch_add(1, Ordering::Relaxed);
    let [budget, used, ..] = video.unwrap_or_default();
    tracing::info!(
        at = format_args!("{at:#x}"),
        mb = bytes >> 20,
        asked_mb = size >> 20,
        heaps = count,
        tile_ms = format_args!("{tile_ms:.1}"),
        settled_ms = format_args!("{settle_ms:.1}"),
        decoy = format_args!("{:#x}", decoys[0]),
        top_decoy = format_args!("{:#x}", decoys[1]),
        reservations = held,
        card_used_mb = used >> 20,
        card_budget_mb = budget >> 20,
        "title garlic memory lies in the card's memory (DILIH_GARLIC_CARD=1): {count} GPU upload heaps steered back to back to the title's address under one reserved buffer; its buffers and windows get no host copies from here on (the card's sides of those copies, ~0.3 GB in run AO272, are not made; the region's {} MB are new card memory); {phases}",
        bytes >> 20
    );
    Some(at)
}

// ---------------------------------------------------------------------------------------------
// The title's calls on the region (`xmem`).

/// Since the start: the title's frees answered as a release, as a decommit, refused; its
/// allocations at an address in the region answered as a commit, refused; its queries answered.
static TITLE: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// The answer to the title's `VirtualFree(at, len, kind)` where it reaches the region (`None`:
/// it does not, the host answers):
/// - the release of the region's start with length 0: yes. shortcut: nothing is let go, the
///   heaps stay to the end (the engine frees its garlic heap only at exit);
/// - a decommit inside the region: yes. shortcut: the bytes stay;
/// - anything else (an inner address, a length with a release, placeholder bits): no.
pub fn title_free(at: usize, len: usize, kind: u32) -> Option<bool> {
    if !touches(at, len) {
        return None;
    }
    const WHICH: u32 = mem::MEM_RELEASE | mem::MEM_DECOMMIT;
    // `MEM_COALESCE_PLACEHOLDERS`, `MEM_PRESERVE_PLACEHOLDER`.
    let plain = kind & 0x3 == 0;
    let class = if plain && kind & WHICH == mem::MEM_RELEASE && len == 0 && at == BOUNDS[0].load(Ordering::Acquire) {
        0
    } else if plain && kind & WHICH == mem::MEM_DECOMMIT && covers(at, len) {
        1
    } else {
        2
    };
    TITLE[class].fetch_add(1, Ordering::Relaxed);
    static SAID: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];
    if once(&SAID[class]) {
        let what = ["released (nothing is let go)", "decommitted (the bytes stay)", "refused, as the host would"][class];
        tracing::info!(at = format_args!("{at:#x}"), len, kind = format_args!("{kind:#x}"), "the title frees garlic memory on the card: {what} (DILIH_GARLIC_CARD=1, the first)");
    }
    Some(class != 2)
}

/// The answer to the title's `XMemVirtualAlloc(at, len, kind, ..)` at an address that reaches
/// the region (`None`: it does not). No host call is made there (it would commit, reset or
/// protect the driver's mapping): a commit inside the region is answered yes (its pages are
/// committed already; shortcut: their bytes stay as they are), anything else no.
pub fn title_alloc(at: usize, len: usize, kind: u32) -> Option<bool> {
    if !touches(at, len) {
        return None;
    }
    let yes = kind & mem::MEM_COMMIT != 0 && kind & (mem::MEM_RESET | mem::MEM_RESET_UNDO) == 0 && covers(at, len);
    TITLE[3 + usize::from(!yes)].fetch_add(1, Ordering::Relaxed);
    static SAID: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
    if once(&SAID[usize::from(!yes)]) {
        tracing::info!(at = format_args!("{at:#x}"), len, kind = format_args!("{kind:#x}"), yes, "the title asks for memory inside garlic memory on the card (DILIH_GARLIC_CARD=1, the first)");
    }
    Some(yes)
}

/// The title's `XMemVirtualQuery` at `at`, which the host answered with `info`: the host shows an
/// allocation per heap, the title is shown the one commit it was given (from the region's start,
/// the pages alike from `info`'s on, up to the region's end).
pub fn title_query(at: usize, info: &mut mem::MEMORY_BASIC_INFORMATION) {
    if !touches(at, 1) {
        return;
    }
    let (start, end) = (BOUNDS[0].load(Ordering::Acquire), BOUNDS[1].load(Ordering::Acquire));
    let base = info.BaseAddress as usize;
    if base < start || info.State != mem::MEM_COMMIT {
        return;
    }
    let mut next = base.saturating_add(info.RegionSize);
    while next < end {
        let mut more = mem::MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a question about our own address space into a local structure.
        let asked = unsafe { mem::VirtualQuery(next as *const _, &mut more, size_of::<mem::MEMORY_BASIC_INFORMATION>()) } != 0;
        if !asked || more.RegionSize == 0 || (more.State, more.Protect, more.Type) != (info.State, info.Protect, info.Type) {
            break;
        }
        next = next.saturating_add(more.RegionSize);
    }
    info.AllocationBase = start as *mut _;
    info.RegionSize = next.min(end) - base;
    TITLE[5].fetch_add(1, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------------------------
// CPU reads of the region: the title's locks, and ours that are bugs.

/// Since the last line: the title's locks of the region for reading, for writing, of a mode not
/// known, each with its bytes; then its unlocks.
static MAPS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// The title's engine lock of `[ptr, ptr + bytes)` returned (`crate::lockmeter::locked`; mode 1
/// read, 2 write, 3 both, 4 discard, 5 no-overwrite). A lock for reading reads through the BAR
/// (0.01 GB/s; counted, the cost is the title's).
pub(crate) fn title_mapped(ptr: u64, bytes: u64, mode: u8, ok: bool) {
    if !ok || !touches(ptr as usize, bytes as usize) {
        return;
    }
    let class = match mode {
        1 | 3 => 0,
        2 | 4 | 5 => 1,
        _ => 2,
    };
    MAPS[2 * class].fetch_add(1, Ordering::Relaxed);
    MAPS[2 * class + 1].fetch_add(bytes, Ordering::Relaxed);
}

/// The title's engine unlock of a lock at `ptr`: a full fence drains this core's write-combining
/// buffers, so what the title wrote through the BAR is in the card's memory before a list that
/// reads it is sent.
pub(crate) fn title_unmapped(ptr: u64) {
    if touches(ptr as usize, 1) {
        std::sync::atomic::fence(Ordering::SeqCst);
        MAPS[6].fetch_add(1, Ordering::Relaxed);
    }
}

/// Since the last line: CPU reads of ours that landed in the region (bugs: they cross the bus
/// a few bytes at a time), their bytes; the first site.
static LAYER_READS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static FIRST_SITE: OnceLock<&'static Location<'static>> = OnceLock::new();

/// A CPU read of ours of `[at, at + len)` that touches the region: counted as a bug, its first
/// site said loudly. Callers test [`touches`] first.
#[track_caller]
pub(crate) fn layer_read(at: usize, len: usize) {
    LAYER_READS[0].fetch_add(1, Ordering::Relaxed);
    LAYER_READS[1].fetch_add(len as u64, Ordering::Relaxed);
    let site = Location::caller();
    if FIRST_SITE.set(site).is_ok() {
        tracing::warn!(at = format_args!("{at:#x}"), len, %site, "DILIH_GARLIC_CARD=1: A CPU READ OF OURS WENT THROUGH THE BAR into garlic memory on the card (a bug: it must go through the card, crate::garlic::read); all counted on the garlic line");
    }
}

/// What the layer turned down or kept a copy of because of the region.
#[derive(Clone, Copy)]
enum Refused {
    /// A buffer or window across the region's edge.
    Straddle,
}

/// Since the last line, per kind of [`Refused`].
static REFUSED: [AtomicU64; 1] = [const { AtomicU64::new(0) }; 1];

fn refused(what: Refused, at: u64, len: u64) {
    REFUSED[what as usize].fetch_add(1, Ordering::Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if once(&SAID) {
        tracing::warn!(at = format_args!("{at:#x}"), len, "DILIH_GARLIC_CARD=1: a buffer or window across the edge of garlic memory on the card: a window is cut there, a buffer keeps its copy (the first, all counted)");
    }
}

/// The garlic line, with the frame-rate line, while the switch is on: the region, the commits by
/// where they went, the title's calls; per frame over `frames` the reads through the card, the
/// title's locks by mode and its unlocks, our reads through the BAR (bugs) and straddles.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let frames = frames.max(1.0);
    let per = |n: u64| n as f64 / frames;
    let mb = |n: u64| n as f64 / 1e6 / frames;
    let region = BOUNDS[1].load(Ordering::Acquire).saturating_sub(BOUNDS[0].load(Ordering::Acquire)) >> 20;
    let [put, fell, entropy, small] = COMMITS.each_ref().map(|c| c.load(Ordering::Relaxed));
    let [placed, placed_bytes] = PLACED.each_ref().map(|c| c.load(Ordering::Relaxed));
    let t = TITLE.each_ref().map(|c| c.load(Ordering::Relaxed));
    let maps = MAPS.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
    let [reads, read_bytes, read_us, failed] = read::READS.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
    let [ours, ours_bytes] = LAYER_READS.each_ref().map(|c| c.swap(0, Ordering::Relaxed));
    let straddles = REFUSED[0].swap(0, Ordering::Relaxed);
    let site = FIRST_SITE.get().map_or_else(|| "none".to_owned(), |s| s.to_string());
    tracing::info!(
        "garlic memory on the card (DILIH_GARLIC_CARD=1): region {region} MB (commits put there {put}, gone to the PC's memory {fell}, left there as the exe carries HIGH_ENTROPY_VA {entropy}, below {} MB {small}); \
         buffers and windows in place since the start {placed} ({} MB); the title's frees {} released, {} decommitted, {} refused, allocations inside {} answered, {} refused, queries {}; \
         per frame: reads through the card {:.1} ({:.2} MB, {:.2} ms, {:.1} failed); the title's locks {:.1} reading ({:.2} MB through the BAR), {:.1} writing ({:.2} MB), {:.1} other ({:.2} MB), {:.1} unlocks; \
         OUR CPU READS THROUGH THE BAR (bugs, must be 0) {:.1} ({:.3} MB, first at {site}); across the edge {:.1}",
        LEAST_COMMIT >> 20,
        placed_bytes >> 20,
        t[0],
        t[1],
        t[2],
        t[3],
        t[4],
        t[5],
        per(reads),
        mb(read_bytes),
        read_us as f64 / 1000.0 / frames,
        per(failed),
        per(maps[0]),
        mb(maps[1]),
        per(maps[2]),
        mb(maps[3]),
        per(maps[4]),
        mb(maps[5]),
        per(maps[6]),
        per(ours),
        mb(ours_bytes),
        per(straddles),
    );
}
