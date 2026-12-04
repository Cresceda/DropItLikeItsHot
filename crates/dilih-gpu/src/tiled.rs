//! (Local, `DILIH_TILED=1`; off by default) One card-side image of the title's private
//! graphics memory, in place of host copies of it.
//!
//! What it is. Every `XMemVirtualAlloc` reservation the runtime makes for the title with write
//! watching (`dilih-hle` xmem; not the page pool's placeholders) is a *stretch* of title
//! addresses. When a title buffer or a window outside buffers that lies wholly inside one stretch
//! is first used, the stretch gets a reserved (tiled) buffer on the card whose offset `x` is title
//! address `base + x`, and the 64 KiB tiles under the use are mapped onto video-memory heaps of
//! ours (`UpdateTileMappings`). The use is then a [`crate::shadow::Shadow`] whose buffer is that
//! reserved buffer and whose GPU address is the image's (`Shadow::tiled_image`): no host copy,
//! no per-range refresh, no per-range copy-back. Everything that binds, views and keeps copies
//! works on it unchanged, as it does for `crate::inplace`.
//!
//! CPU to card, once per submission for the ranges its lists use (`HostList::defer_tiled_use`;
//! the tiles of new uses are mapped then too, in one call per heap): the pages the title wrote are asked of
//! the write-watch journal (`crate::watch::writes`, shared with every other reader, so no reader
//! steals another's answer), each written 4 KiB page is compared by 64-byte chunk with hashes of
//! what was last sent, and only the changed chunks go up, through a 64 MiB ring of upload memory,
//! on a queue of our own. The host's queue waits for that queue's fence on the card
//! (`ID3D12CommandQueue::Wait`): the CPU does not wait for the upload.
//!
//! Card to CPU: shaders write the image in place. For the ranges a submission declares written
//! (the same declarations host copies use, `Shadow::gpu_writes`), the image's bytes are copied
//! into a scratch buffer on the card ahead of the submission's lists, and a compare pass of ours
//! after them marks each 4 KiB page that changed. When the submission has landed
//! ([`hand_back`], called where host copies are copied back), only the marked pages are read
//! back and merged into title memory by 64-byte chunk: a chunk the CPU changed since it was sent
//! keeps the CPU's bytes (they go up at the next submission), every other chunk takes the card's.
//!
//! Decisions (see the report that came with this prototype for the reasoning):
//! - Stretches are cut at [`stretch_max`] (1 GiB by default) from the reservation's base, so a
//!   buffer view's byte offset never needs more than 32 bits of elements; a use that straddles two
//!   pieces of one reservation is not covered (it gets a copy, counted).
//! - Many title buffers are one host resource here. Buffers have no layout, and every use of the
//!   image relies on implicit promotion from the common state, as host copies do; the layer's
//!   existing global UAV barriers order shader writes. The debug layer may still report states.
//! - Tiles of memory the title leaves uncommitted stay unmapped (reads give zeros, tier 2).
//! - Memory the image does not cover (view memory of the page pool, reservations below
//!   [`min_bytes`], uses that straddle pieces, past [`budget`]) falls back to the existing copies.
//! - With `DILIH_CARD_STEPS`, a step that would read or write a use of the image on the card
//!   is not taken there (`card_steps` treats it as memory in place): it waits as before.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;

/// The card's tile, and the journal's page (`crate::watch::PAGE`).
pub(crate) const TILE: usize = 0x1_0000;
/// The kernel's page: the unit of hashing, of the compare and of read-backs.
pub(crate) const PAGE: usize = 0x1000;
pub(crate) const PAGES_PER_TILE: usize = TILE / PAGE;
pub(crate) const CHUNK: usize = 64;
pub(crate) const CHUNKS: usize = PAGE / CHUNK;
/// Tiles of a heap of the pool (64 MiB).
const POOL_TILES: u32 = 1024;
/// Bytes of the upload ring.
const STAGING: usize = 64 << 20;
const RING_ALIGN: usize = 64;
const UPLOAD_SLOTS: usize = 16;
/// Bytes of the zero buffer (tile clears, mask clears).
const ZERO_BUF: usize = 1 << 20;
/// Bytes of the read-back staging buffer.
const READBACK_STAGING: usize = 16 << 20;
/// The compare's output in CPU-visible memory: a header (the count of changed chunks), then
/// `cap` chunk numbers, then `cap` chunks of 64 bytes.
const OUT_HEAD: usize = 256;
/// The most changed chunks one compare hands back through its output (4 MiB of bytes); past
/// it the compared ranges are read back by page, as before.
const OUT_MOST: usize = 1 << 16;
/// The largest compare scratch ("bytes before") kept from one submission to the next. One
/// grown past it for a big submission is let go once that submission's lists are done
/// ([`retires_compare_scratch`]): kept, it held up to the whole compare bound
/// ([`before_most`], 1 GiB) of card memory for the rest of the run.
const BEFORE_KEPT: usize = 64 << 20;

/// The size of the compare scratch made for `total` bytes: 16 MiB at least, by powers of two
/// up to 16 MiB and whole 16 MiB steps above ([`crate::growth::stepped`]; by powers of two a
/// compare of 520 MiB made a scratch of 1 GiB).
fn compare_scratch_size(total: usize) -> usize {
    crate::growth::stepped(total as u64, 16 << 20) as usize
}

/// Whether a compare scratch of `size` bytes is let go after the submission that used it.
fn retires_compare_scratch(size: usize) -> bool {
    size > BEFORE_KEPT
}

/// Whether the image is on (`DILIH_TILED=1`). Read once.
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_TILED").is_some_and(|v| v == "1"))
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default)
}

/// The most bytes of one stretch piece (`DILIH_TILED_STRETCH_MB`, 1024), a multiple of 64 KiB.
///
/// Local (mem step 2): 1 GiB, was 4 GiB. VIctory-SandBar's mirror of the title's 16 GiB arena
/// lost the device with about 1 GB of tiles mapped into one reserved buffer over all of it
/// (2026-12-01, twice, the debug layer finding nothing); with a reserved buffer per 1 GiB it
/// did not. A use across a 1 GiB edge gets a copy (counted: "across a stretch's end").
fn stretch_max() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| ((env_u64("DILIH_TILED_STRETCH_MB", 1024).max(1) << 20) as usize).next_multiple_of(TILE))
}

/// The least reservation covered (`DILIH_TILED_MIN_KB`, 1024).
fn min_bytes() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| (env_u64("DILIH_TILED_MIN_KB", 1024) << 10) as usize)
}

/// The most video memory in tiles (`DILIH_TILED_MB`, 4096).
fn budget() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| (env_u64("DILIH_TILED_MB", 4096) << 20) as usize)
}

/// Whether the image's queue waits on the card for every submission sent before this one
/// (`DILIH_TILED_ORDER=1`; off by default, as in the source): an upload of the title's
/// changes then never lands while a flight still running reads or writes the same bytes.
/// Costs a gap on the card between submissions; the CPU does not wait either way.
///
/// Local (mem step 2, read for making the image the default): left off. Unordered, a chunk the
/// title changed can reach a flight still running, as the title's store reaches the console's
/// GPU at once; the title only writes what flights in the air do not read (rings), by the
/// console's rule. The pool mirror (`crate::pool_mirror`) sends on the host's queue instead,
/// where order costs nothing.
fn ordered() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_TILED_ORDER").is_some_and(|v| v == "1"))
}

/// The most bytes of declared shader-written ranges compared on the card per submission
/// (`DILIH_TILED_BEFORE_MB`, 1024); past it a range is read back whole.
fn before_most() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| (env_u64("DILIH_TILED_BEFORE_MB", 1024) << 20) as usize)
}

// ---------------------------------------------------------------------------------------------
// Counters for the ten-second line.

/// Indices of [`STATS`].
mod at {
    pub const UP_BYTES: usize = 0;
    pub const UP_RUNS: usize = 1;
    pub const BACK_PAGES: usize = 2;
    pub const BACK_BYTES: usize = 3;
    pub const CHECKS: usize = 4;
    pub const COMPARED: usize = 5;
    pub const WHOLE_BACK: usize = 6;
    pub const SCAN_US: usize = 7;
    pub const MAPS: usize = 8;
    pub const PLACED: usize = 9;
    pub const UNWATCHED: usize = 10;
    // fallbacks, by reason
    pub const NOT_COVERED: usize = 11;
    pub const STRADDLES: usize = 12;
    pub const OVER_BUDGET: usize = 13;
    pub const NO_DEVICE: usize = 14;
    // 15: the source's copies inside one stretch done on the CPU (this tree's
    // `DILIH_COPIES_IN_PLACE` copies through a buffer between)
    pub const LEAKED_TILES: usize = 16;
    pub const CONFLICT_CHUNKS: usize = 17;
    pub const MAP_US: usize = 18;
    pub const ASK_US: usize = 19;
    pub const HASHED: usize = 20;
    pub const LAND_US: usize = 21;
    pub const UP_US: usize = 22;
    pub const CARD_CHUNKS: usize = 23;
    pub const OVERFLOWS: usize = 24;
    // 25-28: the source's view-memory counters (`DILIH_TILED_VIEWS`, not ported)
    pub const LAND_LOCK_US: usize = 29;
    pub const LAND_TAKE_US: usize = 30;
    pub const WRITE_US: usize = 31;
    // (port) chunks a copy at its place in a list was not sent up for (`placed`)
    pub const PLACED_CHUNKS: usize = 32;
}
const N_STATS: usize = 33;
static STATS: [AtomicU64; N_STATS] = [const { AtomicU64::new(0) }; N_STATS];

fn add(i: usize, n: u64) {
    STATS[i].fetch_add(n, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------------------------
// Reservations (known before the device exists).

/// `XMemVirtualAlloc` reservations with write watching: base → bytes (64 KiB multiple).
static RESERVED: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

/// The runtime reserved `[base, base + len)` for the title, with write watching
/// (`dilih-hle` xmem `XMemVirtualAlloc`). A reservation that overlaps older ones replaces
/// them (the title freed those without telling us).
pub fn reserved(base: usize, len: usize) {
    crate::pool_mirror::reserved(base, len);
    if on() {
        reserve(base, len);
    }
}

fn reserve(base: usize, len: usize) {
    if len < min_bytes() || !base.is_multiple_of(TILE) {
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
    if !gone.is_empty() {
        let mut g = lock_state();
        if let Some(s) = g.as_mut() {
            for (b, l) in gone {
                s.forget(b, l);
            }
        }
    }
}

/// The reservation holding `[start, end)`, as (base, bytes).
fn reservation(start: usize, end: usize) -> Option<(usize, usize)> {
    let r = RESERVED.lock().unwrap_or_else(|e| e.into_inner());
    let (&b, &l) = r.range(..=start).next_back()?;
    (end <= b + l).then_some((b, l))
}


// ---------------------------------------------------------------------------------------------
// What the card holds, by 64-byte chunk.
//
// For every 4 KiB page the image has sent, a 64-bit fingerprint of each of its 64 chunks is
// kept; a chunk goes up again when its fingerprint changes. A page never sent is all zeros on
// the card (its tile's memory was zeroed when made), so it needs no fingerprints until one of
// its chunks is not zero.

/// Hashing of tile addresses (multiples of [`TILE`]) for the tile table: the tile number times
/// an odd constant (multiplicative hashing, Knuth's golden-ratio multiplier), with the high
/// half folded down so that the table's bucket (low bits) and tag (high bits) both change from
/// one tile to the next.
#[derive(Default)]
pub(crate) struct TileHasher(u64);

impl Hasher for TileHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(b);
        }
    }

    fn write_usize(&mut self, i: usize) {
        self.0 ^= i as u64;
    }

    fn finish(&self) -> u64 {
        let x = (self.0 >> TILE.trailing_zeros()).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        x ^ (x >> 32)
    }
}

/// Tile address -> what is known of that tile.
pub(crate) type TileMap<V> = HashMap<usize, V, BuildHasherDefault<TileHasher>>;

/// One odd multiplier per word of a chunk: all different, about half their bits set.
const WORD_MUL: [u64; 8] = [
    0xA71D_BA49_5552_DA89,
    0x8FDE_5639_132A_29CF,
    0x8BCA_49D9_622D_E24D,
    0xA472_6041_AC37_4EED,
    0xC938_600D_475D_F379,
    0xF2F8_068D_3830_AB6F,
    0xC636_5AED_4725_29BD,
    0xC917_0557_778E_A681,
];

/// The fingerprint of a 64-byte chunk given as its eight little-endian words.
///
/// Each word is multiplied by its own odd constant (a one-to-one map of the word), the products
/// are added at rotations of 0, 8, .. 56 bits so that equal words in different places do not
/// cancel, and the sum goes through splitmix64's output mixer (two xor-shift-multiply rounds,
/// one-to-one too) so that every input bit reaches every output bit. A change to a single word
/// therefore always changes the fingerprint; changes to several words collide with odds of
/// about one in 2^64.
const fn fingerprint(w: [u64; 8]) -> u64 {
    let mut sum = 0u64;
    let mut i = 0;
    while i < 8 {
        sum = sum.wrapping_add(w[i].wrapping_mul(WORD_MUL[i]).rotate_left(8 * i as u32));
        i += 1;
    }
    let z = (sum ^ (sum >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The fingerprint of an all-zero chunk, and a page of them: what the card holds where nothing
/// was sent.
pub(crate) const BLANK_CHUNK: u64 = fingerprint([0; 8]);
pub(crate) const BLANK_PAGE: [u64; CHUNKS] = [BLANK_CHUNK; CHUNKS];

/// The eight little-endian words of the 64-byte chunk `c`.
#[inline(always)]
fn words_of(c: &[u8]) -> [u64; 8] {
    debug_assert_eq!(c.len(), CHUNK);
    let mut w = [0u64; 8];
    for (x, b) in w.iter_mut().zip(c.chunks_exact(8)) {
        let mut le = [0u8; 8];
        le.copy_from_slice(b);
        *x = u64::from_le_bytes(le);
    }
    w
}

#[inline(always)]
pub(crate) fn fingerprint_of(c: &[u8]) -> u64 {
    fingerprint(words_of(c))
}

/// `[addr, addr + len)` added to the address runs `out`: to the last run when it continues it.
#[inline(always)]
pub(crate) fn extend_runs(out: &mut Vec<(usize, usize)>, addr: usize, len: usize) {
    if let Some((a, n)) = out.last_mut()
        && *a + *n == addr
    {
        *n += len;
    } else {
        out.push((addr, len));
    }
}

/// The 64-byte chunks of the 4 KiB page `page` (title address `pg`) whose fingerprints differ
/// from those in `known` (what the card holds; `None`: zeros), added to `out` as runs, and
/// `known` brought up to date. Zero chunks of a page the card holds as zeros cost no hashing.
pub(crate) fn changed_chunks(page: &[u8], pg: usize, known: &mut Option<Box<[u64; CHUNKS]>>, out: &mut Vec<(usize, usize)>) {
    for (k, c) in page.chunks_exact(CHUNK).enumerate() {
        let w = words_of(c);
        let was = match known.as_deref() {
            Some(f) => f[k],
            None if w == [0; 8] => continue,
            None => BLANK_CHUNK,
        };
        let now = fingerprint(w);
        if now != was {
            known.get_or_insert_with(|| Box::new(BLANK_PAGE))[k] = now;
            extend_runs(out, pg + k * CHUNK, CHUNK);
        }
    }
}

/// Local (DILIH_TILED read-back): the 64-byte chunk fingerprints of title memory's 4 KiB pages
/// `pages` (`None`: not readable), without the image's lock; on the wide threads
/// (`crate::shadow::wide_run`) when there are many.
pub(crate) fn hash_pages(pages: &[usize]) -> Vec<Option<[u64; CHUNKS]>> {
    fn one(pg: usize) -> Option<[u64; CHUNKS]> {
        let mut page = [0u8; PAGE];
        if !crate::host::read_into(pg as *const u8, &mut page) {
            return None;
        }
        Some(std::array::from_fn(|c| fingerprint_of(&page[c * CHUNK..(c + 1) * CHUNK])))
    }
    const PER_JOB: usize = 128;
    let mut out: Vec<Option<[u64; CHUNKS]>> = vec![None; pages.len()];
    if pages.len() <= PER_JOB {
        for (o, &pg) in out.iter_mut().zip(pages) {
            *o = one(pg);
        }
        return out;
    }
    let mut jobs: Vec<Box<dyn FnOnce() + Send>> = Vec::with_capacity(pages.len().div_ceil(PER_JOB));
    for (i, part) in pages.chunks(PER_JOB).enumerate() {
        let part: Vec<usize> = part.to_vec();
        // The slots of this part of `out`: no other job touches them, and `wide_run` returns
        // when every job has run.
        let dst = out[i * PER_JOB..].as_mut_ptr() as usize;
        jobs.push(Box::new(move || {
            let dst = dst as *mut Option<[u64; CHUNKS]>;
            for (j, pg) in part.into_iter().enumerate() {
                // SAFETY: inside this job's slots of `out` (see above).
                unsafe { dst.add(j).write(one(pg)) };
            }
        }));
    }
    crate::shadow::wide_run(jobs);
    out
}

/// Where the next piece of at most `want` bytes goes in the upload ring of `cap` bytes whose
/// write position (counting up for ever) is `at`: (position, bytes). A piece is at most half
/// the ring, starts [`RING_ALIGN`]-aligned and never wraps: one that would run past the ring's
/// end is cut there, unless less than a page is left before the end; then it starts at the
/// ring's start instead.
fn ring_place(at: u64, want: usize, cap: usize) -> (u64, usize) {
    let start = at.next_multiple_of(RING_ALIGN as u64);
    let len = want.min(cap / 2);
    let room = cap - (start % cap as u64) as usize;
    if len <= room {
        (start, len)
    } else if room >= PAGE {
        (start, room)
    } else {
        (start + room as u64, len)
    }
}

/// The 4 KiB pages of the tile at `tile` that cannot be read now, as a mask (bit `i`: page `i`):
/// pages not committed, and committed pages with no access or a guard. Asked of Windows region
/// by region (`VirtualQuery` describes the run of like pages from an address on).
pub(crate) fn unreadable_pages(tile: usize) -> u16 {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery};
    let end = tile.saturating_add(TILE);
    let mut unreadable = u16::MAX;
    let mut at = tile;
    while at < end {
        // SAFETY: plain data, valid as zeros; the query only describes the address space and
        // writes into it.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        let got = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if got == 0 || info.RegionSize == 0 {
            break;
        }
        let region_end = (info.BaseAddress as usize).saturating_add(info.RegionSize).min(end);
        if region_end <= at {
            break;
        }
        if info.State == MEM_COMMIT && info.Protect != 0 && info.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0 {
            for i in (at - tile) / PAGE..(region_end - tile).div_ceil(PAGE) {
                unreadable &= !(1 << i);
            }
        }
        at = region_end;
    }
    unreadable
}

/// The calls that map `tiles` ((title address, (heap, tile in heap))) into the reserved buffer
/// whose offset 0 is title address `res_base`: per heap, the buffer's tiles in order, cut into
/// runs in which the buffer's tile and the heap's tile both go up by one, as
/// heap -> [(first buffer tile, first heap tile, tiles)].
pub(crate) fn mapping_runs(res_base: usize, tiles: &[(usize, (u32, u32))]) -> BTreeMap<u32, Vec<(u32, u32, u32)>> {
    let mut per_heap: BTreeMap<u32, Vec<(u32, u32)>> = BTreeMap::new();
    for &(a, (heap, t)) in tiles {
        per_heap.entry(heap).or_default().push((((a - res_base) / TILE) as u32, t));
    }
    per_heap
        .into_iter()
        .map(|(heap, mut pairs)| {
            pairs.sort_unstable_by_key(|&(x, _)| x);
            let mut runs: Vec<(u32, u32, u32)> = Vec::new();
            for (x, t) in pairs {
                match runs.last_mut() {
                    Some((x0, t0, n)) if *x0 + *n == x && *t0 + *n == t => *n += 1,
                    _ => runs.push((x, t, 1)),
                }
            }
            (heap, runs)
        })
        .collect()
}

pub(crate) fn buffer_desc(bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------------------------
// State.

/// What is known of one tile of the image that has video memory.
struct TileState {
    /// (heap, tile in heap) of its video memory (not read yet: kept for giving tiles back)
    #[allow(dead_code)]
    pool: (u32, u32),
    /// bit `i`: 4 KiB page `i` could not be read when last looked at
    holes: u16,
    /// the write-watch asking the tile was last scanned after (0: never)
    seen: u64,
    /// Local (DILIH_TILED read-back): the count of merges (`State::merges`) when a merge
    /// last wrote title memory here
    merged: u64,
    /// per 4 KiB page: fingerprints of the 64-byte chunks the card holds (`None`: all zero)
    sent: [Option<Box<[u64; CHUNKS]>>; PAGES_PER_TILE],
}

/// One piece of a reservation: a reserved buffer whose offset `x` is title address `base + x`.
struct Stretch {
    len: usize,
    res: ID3D12Resource,
    gpu: u64,
    /// the lowest and highest title address any use placed here covers (for the line)
    used: (usize, usize),
}

struct UploadSlot {
    alloc: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence_val: u64,
}

/// Command lists of ours that run on the host's queue around a submission's lists.
struct HostLists {
    alloc: ID3D12CommandAllocator,
    pre: ID3D12GraphicsCommandList,
    check: ID3D12GraphicsCommandList,
    /// the done-fence value after which they may be reset
    done: u64,
}

/// A compare of one submission, to be read back when it has run.
struct Check {
    done: u64,
    /// Local (DILIH_TILED read-back): the compare's output in CPU-visible memory (buffer,
    /// mapping, room in chunks): the chunks that changed, with their bytes. No copy after the
    /// submission: the copy-back thread merges straight from it.
    out: (ID3D12Resource, *mut u8, usize),
    /// (title address, 64-byte chunks, number of the first chunk) of each compared range
    ranges: Vec<(usize, usize, u32)>,
    /// ranges past [`before_most`]: read back whole
    whole: Vec<(usize, usize)>,
}

struct Compare {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

struct State {
    dev: ID3D12Device,
    /// our queue: tile mappings, uploads, read-backs
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    value: u64,
    event: HANDLE,
    /// signalled on the host's queue after a submission whose writes are compared
    done_fence: ID3D12Fence,
    done_value: u64,
    /// the done value the next `after_execute` signals
    to_signal: Option<u64>,
    /// the value of `fence` the host's queue last waited for
    waited: u64,
    stretches: BTreeMap<usize, Stretch>,
    /// video-memory heaps of [`POOL_TILES`] tiles each, in the order made
    pools: Vec<ID3D12Heap>,
    /// the next unused tile of the newest heap, if it has one left
    fresh: Option<(u32, u32)>,
    mapped: TileMap<TileState>,
    /// Local (DILIH_TILED fix): tiles taken but not mapped yet ([`State::flush_maps`]).
    pending_maps: Vec<(usize, (u32, u32))>,
    /// Local (DILIH_TILED fix): pages of a landed check still to read back, and its done value.
    land_left: VecDeque<(usize, usize, u64)>,
    to_zero: Vec<(usize, usize)>,
    staging: Option<(ID3D12Resource, *mut u8)>,
    ring_write: u64,
    ring_submitted: u64,
    ring_free: u64,
    inflight: VecDeque<(u64, u64)>,
    zero_buf: Option<ID3D12Resource>,
    slots: Vec<UploadSlot>,
    next_slot: usize,
    readback: Option<(ID3D12Resource, *mut u8)>,
    rb_alloc: ID3D12CommandAllocator,
    rb_list: ID3D12GraphicsCommandList,
    rb_last: u64,
    host_lists: Vec<HostLists>,
    before: Option<(ID3D12Resource, usize)>,
    /// the compare's counter of changed chunks (video memory)
    mask: Option<(ID3D12Resource, usize)>,
    /// compare outputs not in use (`Check::out`)
    mask_pool: Vec<(ID3D12Resource, *mut u8, usize)>,
    /// merged pages still to write into title memory: (page, its bytes, runs changed)
    to_write: Vec<(usize, Box<[u8; PAGE]>, Box<[u8; PAGE]>, Vec<(usize, usize)>)>,
    /// merges that wrote title memory so far (`TileState::merged`)
    merges: u64,
    checks: VecDeque<Check>,
    /// resources replaced while lists in the air may use them: dropped past the done value
    graveyard: Vec<(u64, ID3D12Resource)>,
    compare: Option<Compare>,
    /// frame and time of the last line, and the counters then
    line: (u64, u64, [u64; N_STATS]),
    /// Local (mem step 2, `DILIH_MIRROR_CHECK`): the check, the ranges shaders were ever declared
    /// to write (not sampled), and the newest asking of the write watch a scan went by.
    check: crate::mirrorcheck::Checker,
    gpu_written: BTreeMap<usize, usize>,
    last_asking: u64,
}

// SAFETY: D3D12 objects are free-threaded; the raw pointers (mappings) and the event are used
// only under the state's lock.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Whether making the state failed for good (no device features): not tried again.
static BROKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn lock_state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

// Debugging aid: what the image's code is doing, and since when, for the monitor thread
// (a stall inside it is logged after 2 s).
static PHASE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const PH_PLACE: usize = 0;
const PH_BEFORE: usize = 1;
const PH_LAND: usize = 2;
const PH_AFTER: usize = 3;

struct Phase(usize);

impl Phase {
    fn enter(i: usize) -> Phase {
        PHASE[i].store(crate::host::now_ms().max(1), Ordering::Relaxed);
        Phase(i)
    }
}

impl Drop for Phase {
    fn drop(&mut self) {
        PHASE[self.0].store(0, Ordering::Relaxed);
    }
}

fn start_monitor() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("tiled image monitor".into()).spawn(|| {
            let mut said = [0u64; 4];
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let now = crate::host::now_ms();
                for i in 0..4 {
                    let since = PHASE[i].load(Ordering::Relaxed);
                    if since != 0 && now.saturating_sub(since) > 2000 && said[i] != since {
                        said[i] = since;
                        let name = ["place_for", "before_execute", "hand_back/land", "after_execute"][i];
                        tracing::warn!("DILIH_TILED: {name} has run for {} ms", now - since);
                    }
                }
            }
        });
    });
}

impl Drop for State {
    fn drop(&mut self) {
        if !self.event.is_invalid() {
            // SAFETY: our own event.
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.event);
            }
        }
    }
}

/// The state, made on first use once the host device exists.
fn ensure_state(g: &mut Option<State>) -> Option<&mut State> {
    if g.is_none() {
        if BROKEN.load(Ordering::Relaxed) {
            return None;
        }
        let dev = crate::host::host()?.device.clone();
        match make_state(&dev) {
            Ok(s) => {
                start_monitor();
                tracing::info!("DILIH_TILED: the title's private graphics memory is one tiled image on the card");
                *g = Some(s);
            }
            Err(e) => {
                BROKEN.store(true, Ordering::Relaxed);
                tracing::warn!(error = %e, "DILIH_TILED: no tiled image (copies as before)");
                return None;
            }
        }
    }
    g.as_mut()
}

fn make_state(dev: &ID3D12Device) -> windows::core::Result<State> {
    // Unmapped tiles must read as zeros and drop writes: tier 2.
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: writes `options` of the given size.
    unsafe { dev.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32)? };
    if options.TiledResourcesTier.0 < D3D12_TILED_RESOURCES_TIER_2.0 {
        tracing::warn!(tier = options.TiledResourcesTier.0, "DILIH_TILED: the card's tiled resources tier is below 2");
        return Err(windows::core::Error::empty());
    }
    // SAFETY: plain creation of our own objects.
    unsafe {
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COPY,
            ..Default::default()
        })?;
        crate::host::name(&queue, || "tiled image queue".into());
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let done_fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        let mut slots = Vec::with_capacity(UPLOAD_SLOTS);
        for _ in 0..UPLOAD_SLOTS {
            let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
            let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &alloc, None)?;
            list.Close()?;
            slots.push(UploadSlot { alloc, list, fence_val: 0 });
        }
        let rb_alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
        let rb_list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &rb_alloc, None)?;
        rb_list.Close()?;
        Ok(State {
            dev: dev.clone(),
            queue,
            fence,
            value: 0,
            event,
            done_fence,
            done_value: 0,
            to_signal: None,
            waited: 0,
            stretches: BTreeMap::new(),
            pools: Vec::new(),
            fresh: None,
            mapped: TileMap::default(),
            pending_maps: Vec::new(),
            land_left: VecDeque::new(),
            to_zero: Vec::new(),
            staging: None,
            ring_write: 0,
            ring_submitted: 0,
            ring_free: 0,
            inflight: VecDeque::new(),
            zero_buf: None,
            slots,
            next_slot: 0,
            readback: None,
            rb_alloc,
            rb_list,
            rb_last: 0,
            host_lists: Vec::new(),
            before: None,
            mask: None,
            mask_pool: Vec::new(),
            to_write: Vec::new(),
            merges: 0,
            checks: VecDeque::new(),
            graveyard: Vec::new(),
            compare: None,
            line: (crate::frame::current(), crate::host::now_ms(), [0; N_STATS]),
            check: crate::mirrorcheck::Checker::new("the tiled image (DILIH_TILED)"),
            gpu_written: BTreeMap::new(),
            last_asking: 0,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Placing uses.

/// A use of title memory on the image: the stretch's buffer, the host GPU address of the use's
/// first byte, and its offset in the buffer.
pub(crate) struct Placed {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) gpu: u64,
    pub(crate) bias: u64,
}

/// Title memory `[start, start + len)` on the image, if the image covers it; `None` leaves the
/// caller to make a copy, as before (counted by reason).
pub(crate) fn place_for(start: u64, len: u64) -> Option<Placed> {
    if !on() {
        return None;
    }
    let (start, end) = (start as usize, (start + len.max(1)) as usize);
    // Local (mem step 2): the write-combined pool is the pool mirror's (`DILIH_POOL_MIRROR`), where
    // that is on; what it turns down there gets a copy, not a second image of the same bytes.
    if crate::pool_mirror::owns(start, end) {
        add(at::NOT_COVERED, 1);
        return None;
    }
    let Some((rb, rl)) = reservation(start, end) else {
        add(at::NOT_COVERED, 1);
        return None;
    };
    let max = stretch_max();
    let k = (start - rb) / max;
    let (pb, pl) = (rb + k * max, max.min(rl - k * max));
    if end > pb + pl {
        add(at::STRADDLES, 1);
        return None;
    }
    let _phase = Phase::enter(PH_PLACE);
    let mut g = lock_state();
    let Some(s) = ensure_state(&mut g) else {
        add(at::NO_DEVICE, 1);
        return None;
    };
    {
        // Debugging aid: the first uses and the big ones.
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 40 || len >= 16 << 20 {
            tracing::info!(start = format_args!("{start:#x}"), len, stretch = format_args!("{pb:#x}"), "DILIH_TILED: a use on the image");
        }
    }
    let wanted = (start & !(TILE - 1)..end).step_by(TILE).filter(|t| !s.mapped.contains_key(t)).count();
    if (s.mapped.len() + wanted) * TILE > budget() {
        add(at::OVER_BUDGET, 1);
        return None;
    }
    // Local (mem step 2): new heaps only below nine tenths of the card's budget, where the system
    // starts moving allocations to the PC's memory (`crate::host::vidbook`); checked here, before
    // the use is placed, so that no use is left with tiles that got no memory.
    let left = s.fresh.map_or(0, |(_, t)| (POOL_TILES - t) as usize);
    if wanted > left {
        let more = ((wanted - left).div_ceil(POOL_TILES as usize) * POOL_TILES as usize * TILE) as u64;
        if let Some([budget, used, ..]) = crate::host::host().and_then(|h| h.video_memory())
            && !crate::pool_mirror::plan::card_room(used, budget, more)
        {
            add(at::OVER_BUDGET, 1);
            return None;
        }
    }
    if !s.stretches.contains_key(&pb) {
        let mut res: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a reserved buffer of ours.
        let made = unsafe {
            s.dev.CreateReservedResource(
                &buffer_desc(pl as u64, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut res,
            )
        };
        let res = match (made, res) {
            (Ok(()), Some(res)) => res,
            (made, _) => {
                tracing::warn!(base = format_args!("{pb:#x}"), bytes = pl, error = ?made.err(), "DILIH_TILED: no reserved buffer for a stretch");
                add(at::NO_DEVICE, 1);
                return None;
            }
        };
        crate::host::name(&res, || format!("tiled image {pb:#x}+{pl:#x}"));
        // SAFETY: a live buffer.
        let gpu = unsafe { res.GetGPUVirtualAddress() };
        tracing::info!(base = format_args!("{pb:#x}"), bytes = pl, "DILIH_TILED: a stretch of the image");
        s.stretches.insert(pb, Stretch { len: pl, res, gpu, used: (usize::MAX, 0) });
    }
    s.ensure_mapped(start, end - start, true);
    let stretch = s.stretches.get_mut(&pb)?;
    stretch.used = (stretch.used.0.min(start & !(TILE - 1)), stretch.used.1.max(end.next_multiple_of(TILE).min(pb + pl)));
    add(at::PLACED, 1);
    Some(Placed {
        buffer: stretch.res.clone(),
        gpu: stretch.gpu + (start - pb) as u64,
        bias: (start - pb) as u64,
    })
}

impl State {
    /// The stretch piece holding `a`: (base, bytes, buffer).
    fn stretch_of(&self, a: usize) -> Option<(usize, usize, &ID3D12Resource)> {
        let (&b, st) = self.stretches.range(..=a).next_back()?;
        (a < b + st.len).then_some((b, st.len, &st.res))
    }

    /// A reservation the title gave up: its stretches are forgotten. Their tiles are not
    /// given back (lists in the air may still read them): leaked, counted.
    fn forget(&mut self, base: usize, len: usize) {
        let end = base + len;
        let pieces: Vec<usize> = self.stretches.range(base..end).map(|(&b, _)| b).collect();
        for b in pieces {
            self.stretches.remove(&b);
        }
        let tiles: Vec<usize> = self.mapped.keys().copied().filter(|&t| t >= base && t < end).collect();
        add(at::LEAKED_TILES, tiles.len() as u64);
        for t in tiles {
            self.mapped.remove(&t);
        }
        self.to_zero.retain(|&(a, _)| a < base || a >= end);
        self.pending_maps.retain(|&(a, _)| a < base || a >= end);
        self.land_left.retain(|&(a, _, _)| a < base || a >= end);
    }

    /// A tile of video memory for one tile of a stretch: the next unused tile of the newest
    /// heap, or the first tile of a new heap of [`POOL_TILES`] tiles. Tiles are never given
    /// back (a forgotten stretch's tiles stay unused in their heap), so each tile handed out is
    /// new, and a new heap's memory is zeroed when it is made: nothing to clear.
    fn next_tile(&mut self) -> Option<(u32, u32)> {
        if let Some((heap, t)) = self.fresh {
            self.fresh = (t + 1 < POOL_TILES).then_some((heap, t + 1));
            return Some((heap, t));
        }

        let desc = D3D12_HEAP_DESC {
            SizeInBytes: u64::from(POOL_TILES) * TILE as u64,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            // buffers only: tiles of reserved buffers
            Flags: D3D12_HEAP_FLAG_DENY_RT_DS_TEXTURES | D3D12_HEAP_FLAG_DENY_NON_RT_DS_TEXTURES,
        };
        let mut made: Option<ID3D12Heap> = None;
        // SAFETY: plain creation; the out pointer is ours.
        if let Err(e) = unsafe { self.dev.CreateHeap::<ID3D12Heap>(&raw const desc, &raw mut made) } {
            tracing::warn!(error = %e, "DILIH_TILED: no video memory for more tiles");
            return None;
        }
        let made = made?;
        // Local (mem step 2): counted with our video memory, and held on the card first (hot
        // residency): the image is the card's only copy of what it holds, read every frame.
        crate::host::vidbook::made_as(&self.dev, &made, crate::host::vidbook::Pool::Mirror);
        self.pools.push(made);
        let heap = self.pools.len() as u32 - 1;
        self.fresh = (POOL_TILES > 1).then_some((heap, 1));
        Some((heap, 0))
    }

    /// The tiles of `[a, a + n)` get video memory, mapped in their stretch. With `skip_empty`
    /// a tile none of whose pages is committed stays unmapped (it reads zeros).
    fn ensure_mapped(&mut self, a: usize, n: usize, skip_empty: bool) {
        let end = a.saturating_add(n);
        let mut t = a & !(TILE - 1);
        let mut new: Vec<(usize, (u32, u32))> = Vec::new();
        while t < end {
            if !self.mapped.contains_key(&t) && self.stretch_of(t).is_some() {
                let holes = unreadable_pages(t);
                if !(skip_empty && holes == 0xFFFF) {
                    let Some(tile) = self.next_tile() else { break };
                    self.mapped.insert(t, TileState { pool: tile, holes, seen: 0, merged: 0, sent: std::array::from_fn(|_| None) });
                    new.push((t, tile));
                }
            }
            t += TILE;
        }
        // Local (DILIH_TILED fix): mapped at the next submission, all at once
        // ([`State::flush_maps`]). One `UpdateTileMappings` per use cost about 3.5 ms each
        // (20,000 calls while the world loaded: the submitting thread stood for seconds and
        // the title's stall watchdog ended it).
        self.pending_maps.extend(new);
    }

    /// The tiles taken since the last submission mapped, one call per heap and stretch.
    fn flush_maps(&mut self) {
        let new = std::mem::take(&mut self.pending_maps);
        if new.is_empty() {
            return;
        }
        let started = std::time::Instant::now();
        let mut by_stretch: BTreeMap<usize, Vec<(usize, (u32, u32))>> = BTreeMap::new();
        for x in new {
            if let Some((b, _, _)) = self.stretch_of(x.0) {
                by_stretch.entry(b).or_default().push(x);
            }
        }
        for (b, tiles) in by_stretch {
            let Some(res) = self.stretches.get(&b).map(|s| s.res.clone()) else { continue };
            self.map_runs(&res, b, &tiles);
        }
        self.signal();
        add(at::MAP_US, started.elapsed().as_micros() as u64);
    }

    /// `tiles` mapped in the reserved buffer `res` (title address `res_base` at its offset 0),
    /// one call per heap ([`mapping_runs`]).
    fn map_runs(&self, res: &ID3D12Resource, res_base: usize, tiles: &[(usize, (u32, u32))]) {
        for (heap, runs) in mapping_runs(res_base, tiles) {
            let Some(heap) = self.pools.get(heap as usize) else { continue };
            let starts: Vec<D3D12_TILED_RESOURCE_COORDINATE> =
                runs.iter().map(|&(x, _, _)| D3D12_TILED_RESOURCE_COORDINATE { X: x, ..Default::default() }).collect();
            let sizes: Vec<D3D12_TILE_REGION_SIZE> =
                runs.iter().map(|&(_, _, n)| D3D12_TILE_REGION_SIZE { NumTiles: n, UseBox: false.into(), ..Default::default() }).collect();
            let firsts: Vec<u32> = runs.iter().map(|&(_, t, _)| t).collect();
            let counts: Vec<u32> = runs.iter().map(|&(_, _, n)| n).collect();
            let flags = vec![D3D12_TILE_RANGE_FLAG_NONE; runs.len()];
            add(at::MAPS, 1);
            // SAFETY: a live reserved buffer and heap of ours; five arrays of `runs.len()`
            // entries that live through the call.
            unsafe {
                self.queue.UpdateTileMappings(
                    res,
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
        }
    }

    fn signal(&mut self) {
        self.value += 1;
        // SAFETY: our queue and fence.
        let _ = unsafe { self.queue.Signal(&self.fence, self.value) };
    }

    fn wait_for(&self, target: u64) {
        // SAFETY: our fence and event.
        unsafe {
            if target == 0 || self.fence.GetCompletedValue() >= target {
                return;
            }
            let _ = self.fence.SetEventOnCompletion(target, self.event);
            WaitForSingleObject(self.event, 5000);
            if self.fence.GetCompletedValue() < target {
                tracing::warn!(target, "DILIH_TILED: our queue has not reached a fence value after 5 s");
            }
        }
    }

    /// Our queue has reached fence value `v` (0: nothing to wait for).
    fn reached(&self, v: u64) -> bool {
        // SAFETY: a plain query of our fence.
        v == 0 || unsafe { self.fence.GetCompletedValue() } >= v
    }

    /// The upload ring's space of uploads the card has finished, made free.
    fn reclaim_ring(&mut self) {
        // SAFETY: a plain query of our fence.
        let done = unsafe { self.fence.GetCompletedValue() };
        while let Some(&(v, end)) = self.inflight.front()
            && v <= done
        {
            self.ring_free = end;
            self.inflight.pop_front();
        }
    }

    /// Room in the upload ring up to position `end`: space of finished uploads is freed; if
    /// that is not enough, the list being recorded (`open`) is sent so its bytes are in flight,
    /// and the oldest uploads are waited for, one by one, until there is room.
    fn make_ring_room(&mut self, end: u64, open: &mut Option<usize>) {
        let short = |s: &Self| end.saturating_sub(s.ring_free) > STAGING as u64;
        if !short(self) {
            return;
        }
        self.reclaim_ring();
        if !short(self) {
            return;
        }
        if let Some(i) = open.take() {
            self.close_slot(i);
            self.reclaim_ring();
        }
        while short(self) {
            let Some(&(v, _)) = self.inflight.front() else { break };
            self.wait_for(v);
            self.reclaim_ring();
        }
    }

    /// The next of the [`UPLOAD_SLOTS`] upload lists, taken in turn, reset and open for
    /// recording. If the card has not finished what it carried last time, that is waited for
    /// first (and the ring space it used freed).
    fn open_slot(&mut self) -> usize {
        let i = self.next_slot;
        self.next_slot = (i + 1) % self.slots.len();
        let last = self.slots[i].fence_val;
        if !self.reached(last) {
            self.wait_for(last);
            self.reclaim_ring();
        }
        let slot = &self.slots[i];
        // SAFETY: the card is done with the list and its allocator (checked or waited above).
        unsafe {
            let _ = slot.alloc.Reset();
            let _ = slot.list.Reset(&slot.alloc, None);
        }
        i
    }

    /// Upload list `i` closed and run on our queue. The fence value that marks its end is kept
    /// with it, and the ring bytes written since the last list are freed once it is reached.
    fn close_slot(&mut self, i: usize) {
        let list = &self.slots[i].list;
        // SAFETY: a list of ours, recorded since `open_slot`.
        unsafe {
            if list.Close().is_ok()
                && let Ok(l) = list.cast::<ID3D12CommandList>()
            {
                self.queue.ExecuteCommandLists(&[Some(l)]);
            }
        }
        self.signal();
        self.slots[i].fence_val = self.value;
        if self.ring_write > self.ring_submitted {
            self.ring_submitted = self.ring_write;
            self.inflight.push_back((self.value, self.ring_write));
        }
    }

    fn upload_buffer(&self, bytes: usize, kind: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> Option<(ID3D12Resource, *mut u8)> {
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: plain creation and mapping of a CPU-visible buffer of ours.
        unsafe {
            self.dev
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &buffer_desc(bytes as u64, D3D12_RESOURCE_FLAG_NONE),
                    state,
                    None,
                    &mut r,
                )
                .ok()?;
            let r = r?;
            crate::host::vidbook::book(&self.dev, &r, crate::host::vidbook::Kind::Tiled);
            let mut p = std::ptr::null_mut();
            r.Map(0, None, Some(&mut p)).ok()?;
            Some((r, p.cast()))
        }
    }

    /// Local (DILIH_TILED read-back): a buffer in the PC's memory, cached for the CPU, that
    /// shaders write (as `crate::indirect`'s shared buffers), mapped.
    fn shared_buffer(&self, bytes: usize) -> Option<(ID3D12Resource, *mut u8)> {
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: plain creation and mapping of a buffer of ours.
        unsafe {
            self.dev
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_CUSTOM,
                        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                        MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &buffer_desc(bytes as u64, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut r,
                )
                .ok()?;
            let r = r?;
            crate::host::vidbook::book(&self.dev, &r, crate::host::vidbook::Kind::Tiled);
            let mut p = std::ptr::null_mut();
            r.Map(0, None, Some(&mut p)).ok()?;
            Some((r, p.cast()))
        }
    }

    fn device_buffer(&self, bytes: usize) -> Option<ID3D12Resource> {
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a device-local buffer of ours.
        unsafe {
            self.dev
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &buffer_desc(bytes as u64, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut r,
                )
                .ok()?;
        }
        if let Some(r) = &r {
            crate::host::vidbook::book(&self.dev, r, crate::host::vidbook::Kind::Tiled);
        }
        r
    }

    fn staging_ptr(&mut self) -> Option<*mut u8> {
        if self.staging.is_none() {
            self.staging = Some(self.upload_buffer(STAGING, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)?);
        }
        self.staging.as_ref().map(|&(_, p)| p)
    }

    fn ensure_zero_buf(&mut self) -> bool {
        if self.zero_buf.is_none() {
            let Some((r, p)) = self.upload_buffer(ZERO_BUF, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ) else {
                return false;
            };
            // SAFETY: the mapping holds `ZERO_BUF` bytes.
            unsafe {
                std::ptr::write_bytes(p, 0, ZERO_BUF);
                r.Unmap(0, None);
            }
            self.zero_buf = Some(r);
        }
        true
    }

    fn readback_buf(&mut self) -> Option<(ID3D12Resource, *mut u8)> {
        if self.readback.is_none() {
            self.readback = Some(self.upload_buffer(READBACK_STAGING, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST)?);
        }
        self.readback.clone()
    }

    fn upload_zeros(&mut self, runs: &[(usize, usize)]) {
        if runs.is_empty() || !self.ensure_zero_buf() {
            return;
        }
        let slot = self.open_slot();
        let Some(zero) = self.zero_buf.clone() else { return };
        for &(a, n) in runs {
            let mut done = 0;
            while done < n {
                let cur = a + done;
                let Some((b, len, res)) = self.stretch_of(cur) else { break };
                let chunk = (n - done).min(ZERO_BUF).min(b + len - cur);
                // SAFETY: an open list of ours; live buffers; inside both.
                unsafe { self.slots[slot].list.CopyBufferRegion(res, (cur - b) as u64, &zero, 0, chunk as u64) };
                done += chunk;
            }
        }
        self.close_slot(slot);
    }

    /// Title memory is read through the kernel where a plain read would fault (`read_into`).
    fn upload_dirty(&mut self, runs: &[(usize, usize)]) {
        let Some(p) = self.staging_ptr() else { return };
        let Some(staging) = self.staging.as_ref().map(|s| s.0.clone()) else { return };
        let mut open: Option<usize> = None;
        for &(a, n) in runs {
            let mut done = 0;
            while done < n {
                let cur = a + done;
                let Some((b, len, _)) = self.stretch_of(cur) else { break };
                let (aligned, chunk) = ring_place(self.ring_write, (n - done).min(b + len - cur), STAGING);
                self.make_ring_room(aligned + chunk as u64, &mut open);
                let slot = match open {
                    Some(i) => i,
                    None => {
                        let i = self.open_slot();
                        open = Some(i);
                        i
                    }
                };
                let dst_off = (aligned as usize) % STAGING;
                // SAFETY: inside the ring's mapping (`ring_place` keeps the chunk whole).
                let dst = unsafe { std::slice::from_raw_parts_mut(p.add(dst_off), chunk) };
                if !crate::host::read_into(cur as *const u8, dst) {
                    // A page went away since it was scanned: zeros, as the GPU reads unmapped.
                    dst.fill(0);
                }
                let Some((_, _, res)) = self.stretch_of(cur) else { break };
                // SAFETY: an open list of ours; live buffers; inside both.
                unsafe { self.slots[slot].list.CopyBufferRegion(res, (cur - b) as u64, &staging, dst_off as u64, chunk as u64) };
                self.ring_write = aligned + chunk as u64;
                done += chunk;
                add(at::UP_BYTES, chunk as u64);
            }
        }
        add(at::UP_RUNS, runs.len() as u64);
        if let Some(slot) = open {
            self.close_slot(slot);
        }
    }

    /// The chunks of `uses` (start, end; sorted and joined: what the submission's lists use)
    /// that the title changed since they were sent.
    ///
    /// Local (DILIH_TILED fix): only what the submission uses is asked about, as copies
    /// are. Asking the kernel about every stretch's whole used span (2.9 GB in the world) at
    /// each submission was most of 240 ms a frame. What goes unasked is not lost: the journal
    /// keeps each page's last write, and a tile's `seen` tells what was sent since.
    fn scan(&mut self, uses: &[(usize, usize)]) -> Vec<usize> {
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for &(a, e) in uses {
            let mut cur = a;
            while cur < e {
                let Some((b, len, _)) = self.stretch_of(cur) else { break };
                let to = e.min(b + len);
                match spans.last_mut() {
                    // Near enough in the same piece: one asking.
                    Some(last) if last.1 + (1 << 20) >= cur && last.1 > b => last.1 = to,
                    _ => spans.push((cur, to)),
                }
                cur = to;
            }
        }
        // Local (DILIH_TILED read-back): this step only lists the 4 KiB pages to hash, under
        // the image's lock; they are hashed without it, on the wide threads ([`hash_pages`]),
        // and compared with what was sent under it again ([`State::apply_hashes`]). Hashing
        // under the lock (8 ms a frame) held up the copy-back thread's merges behind it.
        //
        // (port) The spans are asked about together first (spans a few MiB apart are one
        // kernel call), and each span's answer then comes from the journal.
        let asking = std::time::Instant::now();
        crate::watch::ask_ahead(&spans);
        add(at::ASK_US, asking.elapsed().as_micros() as u64);
        // (tile, page, the asking the tile was scanned after before this one)
        let mut stale: Vec<(usize, usize, u64)> = Vec::new();
        for (lo, hi) in spans {
            let asking = std::time::Instant::now();
            let found = crate::watch::writes(lo, hi, false);
            add(at::ASK_US, asking.elapsed().as_micros() as u64);
            let Some((now, written)) = found else {
                add(at::UNWATCHED, 1);
                continue;
            };
            self.last_asking = self.last_asking.max(now);
            for (p, asking) in written {
                let t = p * TILE;
                if t + TILE <= lo || t >= hi {
                    continue;
                }
                if !self.mapped.contains_key(&t) {
                    // Committed since its use was placed: video memory now.
                    self.ensure_mapped(t, TILE, true);
                }
                let Some(entry) = self.mapped.get_mut(&t) else { continue };
                if asking <= entry.seen {
                    continue;
                }
                stale.push((t, p, entry.seen));
                entry.seen = now.max(asking);
            }
        }
        crate::watch::ask_ahead_done();
        // (port) Of each stale 64 KiB page, the 4 KiB pages the journal says were written
        // after the tile was last scanned; all sixteen for a tile never scanned, or where
        // the journal does not know.
        let known: Vec<(usize, u64)> = stale.iter().filter(|s| s.2 != 0).map(|&(_, p, seen)| (p, seen)).collect();
        let mut parts = crate::watch::parts_written(&known).into_iter();
        let mut pages: Vec<usize> = Vec::new();
        for (t, _, seen) in stale {
            let mask = if seen == 0 { 0xFFFF } else { parts.next().filter(|&m| m != 0).unwrap_or(0xFFFF) };
            pages.extend((0..PAGES_PER_TILE).filter(|k| mask & (1 << k) != 0).map(|k| t + k * PAGE));
        }
        pages.sort_unstable();
        pages.dedup();
        pages
    }

    /// The hashes of `pages` ([`hash_pages`]) compared with what was sent: the chunks that
    /// differ, as runs to send. A page merged into since `merges` was read is hashed again
    /// here (its hashes are of the bytes before the merge).
    fn apply_hashes(&mut self, pages: &[usize], hashes: &[Option<[u64; CHUNKS]>], merges: u64) -> Vec<(usize, usize)> {
        let mut runs: Vec<(usize, usize)> = Vec::new();
        let mut page = [0u8; PAGE];
        for (&pg, h) in pages.iter().zip(hashes) {
            let t = pg & !(TILE - 1);
            let k = (pg - t) / PAGE;
            let Some(entry) = self.mapped.get_mut(&t) else { continue };
            add(at::HASHED, 1);
            if entry.merged > merges {
                if !crate::host::read_into(pg as *const u8, &mut page) {
                    entry.holes |= 1 << k;
                    continue;
                }
                entry.holes &= !(1 << k);
                changed_chunks(&page, pg, &mut entry.sent[k], &mut runs);
                continue;
            }
            let Some(h) = h else {
                entry.holes |= 1 << k;
                continue;
            };
            entry.holes &= !(1 << k);
            let slot = &mut entry.sent[k];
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
                    extend_runs(&mut runs, pg + c * CHUNK, CHUNK);
                }
            }
        }
        runs
    }

    /// Local (mem step 2, `DILIH_MIRROR_CHECK`): pages of `uses` the image holds and shaders were
    /// never declared to write, copied into read-back memory on our queue behind this
    /// submission's uploads, beside the title's bytes now (`crate::mirrorcheck`).
    fn sample(&mut self, uses: &[(usize, usize)]) {
        let (mapped, written) = (&self.mapped, &self.gpu_written);
        let picks = self.check.pick(uses, |p| {
            let t = p & !(TILE - 1);
            mapped.get(&t).is_some_and(|e| e.holes & (1 << ((p - t) / PAGE)) == 0)
                && !crate::pool_mirror::plan::meets(written, p, p + PAGE)
        });
        let samples: Vec<(usize, ID3D12Resource, u64)> =
            picks.iter().filter_map(|&p| self.stretch_of(p).map(|(b, _, res)| (p, res.clone(), (p - b) as u64))).collect();
        if samples.is_empty() {
            return;
        }
        let slot = self.open_slot();
        let value = self.value + 1;
        self.check.record(&self.dev, &self.slots[slot].list, &samples, &self.fence, value, self.last_asking);
        self.close_slot(slot);
    }

    /// Clears the sent hashes of the pages of `[a, a + n)` (the card's bytes there are zeros).
    fn clear_sent(&mut self, a: usize, n: usize) {
        let mut pg = a & !(PAGE - 1);
        while pg < a + n {
            if let Some(e) = self.mapped.get_mut(&(pg & !(TILE - 1))) {
                e.sent[(pg % TILE) / PAGE] = None;
            }
            pg += PAGE;
        }
    }

    fn compare(&mut self) -> Option<&Compare> {
        if self.compare.is_none() {
            let made = (|| -> windows::core::Result<Compare> {
                let code = crate::host::compile(COMPARE, windows::core::s!("main"), windows::core::s!("cs_5_1"))?;
                // SAFETY: the root signature is inside the shader; the bytes live through the calls.
                unsafe {
                    let root: ID3D12RootSignature = self.dev.CreateRootSignature(0, &code)?;
                    let pso = self.dev.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                        ..Default::default()
                    })?;
                    Ok(Compare { root, pso })
                }
            })();
            match made {
                Ok(c) => self.compare = Some(c),
                Err(e) => {
                    tracing::warn!(error = %e, "DILIH_TILED: no compare pass (shader writes are read back whole)");
                    return None;
                }
            }
        }
        self.compare.as_ref()
    }

    /// A pair of lists of ours for the host's queue, reset and open.
    fn take_host_lists(&mut self) -> Option<usize> {
        // SAFETY: a plain query.
        let done = unsafe { self.done_fence.GetCompletedValue() };
        let i = match self.host_lists.iter().position(|l| l.done <= done) {
            Some(i) => i,
            None => {
                // SAFETY: plain creation of our own objects.
                let made = unsafe {
                    (|| -> windows::core::Result<HostLists> {
                        let alloc: ID3D12CommandAllocator = self.dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let pre: ID3D12GraphicsCommandList = self.dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)?;
                        pre.Close()?;
                        let check: ID3D12GraphicsCommandList = self.dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)?;
                        check.Close()?;
                        Ok(HostLists { alloc, pre, check, done: 0 })
                    })()
                };
                self.host_lists.push(made.ok()?);
                self.host_lists.len() - 1
            }
        };
        Some(i)
    }

    /// Before a submission whose lists' shaders write `writes` (title ranges in the image): the
    /// two lists that go around its lists, and the check to read back after it.
    fn make_check(&mut self, writes: &[(usize, usize)]) -> Option<(ID3D12CommandList, ID3D12CommandList)> {
        // The ranges as whole 4 KiB pages, joined, cut at stretch pieces.
        let mut pages: Vec<(usize, usize)> = writes
            .iter()
            .filter(|&&(_, n)| n > 0)
            .map(|&(a, n)| (a & !(PAGE - 1), (a + n).next_multiple_of(PAGE)))
            .collect();
        pages.sort_unstable();
        let mut joined: Vec<(usize, usize)> = Vec::new();
        for (a, e) in pages {
            match joined.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(e),
                _ => joined.push((a, e)),
            }
        }
        let mut cut: Vec<(usize, usize, usize)> = Vec::new(); // (address, bytes, stretch base)
        for (a, e) in joined {
            let mut cur = a;
            while cur < e {
                let Some((b, len, _)) = self.stretch_of(cur) else { break };
                let to = e.min(b + len);
                cut.push((cur, to - cur, b));
                cur = to;
            }
        }
        if cut.is_empty() {
            return None;
        }
        let mut compared: Vec<(usize, usize, usize)> = Vec::new();
        let mut whole: Vec<(usize, usize)> = Vec::new();
        let mut total = 0;
        for (a, n, b) in cut {
            if total + n <= before_most() {
                compared.push((a, n, b));
                total += n;
            } else {
                whole.push((a, n));
            }
        }
        if self.compare().is_none() {
            whole.extend(compared.drain(..).map(|(a, n, _)| (a, n)));
            total = 0;
        }
        add(at::COMPARED, total as u64);
        add(at::WHOLE_BACK, whole.iter().map(|r| r.1 as u64).sum());
        // Local (DILIH_TILED read-back): the compare hands back changed 64-byte chunks with
        // their bytes, room for every chunk compared up to `OUT_MOST`.
        let cap = (total / CHUNK).clamp(1, OUT_MOST).next_power_of_two();
        let mask_bytes = 4usize;
        // (title address, bytes, stretch base, first chunk, offset in `before`) of each compare.
        let mut items: Vec<(usize, usize, usize, u32, usize)> = Vec::with_capacity(compared.len());
        {
            let (mut off, mut first) = (0usize, 0u32);
            for &(a, n, b) in &compared {
                items.push((a, n, b, first, off));
                off += n;
                first += (n / CHUNK) as u32;
            }
        }
        // The scratch buffers: replaced by bigger ones when needed; the old ones kept until the
        // lists that may still use them are done.
        if total > 0 && self.before.as_ref().is_none_or(|b| b.1 < total) {
            let size = compare_scratch_size(total);
            let buf = self.device_buffer(size)?;
            crate::host::name(&buf, || "tiled image compare: bytes before".into());
            if let Some((old, _)) = self.before.replace((buf, size)) {
                self.graveyard.push((self.done_value + 1, old));
            }
        }
        if self.mask.as_ref().is_none_or(|m| m.1 < mask_bytes) {
            let size = mask_bytes.next_power_of_two().max(64 << 10);
            let buf = self.device_buffer(size)?;
            crate::host::name(&buf, || "tiled image compare: mask".into());
            if let Some((old, _)) = self.mask.replace((buf, size)) {
                self.graveyard.push((self.done_value + 1, old));
            }
        }
        if !self.ensure_zero_buf() {
            return None;
        }
        // Local (DILIH_TILED read-back): the output, from the pool or made.
        let out = match self.mask_pool.iter().position(|m| m.2 >= cap) {
            Some(i) => self.mask_pool.swap_remove(i),
            None => {
                let (r, p) = self.shared_buffer(OUT_HEAD + cap * (4 + CHUNK))?;
                crate::host::name(&r, || "tiled image compare: changed chunks".into());
                (r, p, cap)
            }
        };
        let cap = out.2;
        // SAFETY: the output's mapping; no list uses it (it was in the pool). The count's
        // pass writes it; zero until then.
        unsafe { (out.1 as *mut u32).write_volatile(0) };
        let li = self.take_host_lists()?;
        self.done_value += 1;
        let done = self.done_value;
        self.host_lists[li].done = done;
        let (alloc, pre, check) = (self.host_lists[li].alloc.clone(), self.host_lists[li].pre.clone(), self.host_lists[li].check.clone());
        let zero = self.zero_buf.clone()?;
        let (mask, _) = self.mask.clone()?;
        let before = self.before.as_ref().map(|b| b.0.clone()).filter(|_| !items.is_empty());
        let ranges: Vec<(usize, usize, u32)> = items.iter().map(|&(a, n, _, first, _)| (a, n / CHUNK, first)).collect();
        // SAFETY: lists of ours, done with (`take_host_lists`); live buffers; every copy and view
        // inside its buffer.
        unsafe {
            let _ = alloc.Reset();
            let _ = pre.Reset(&alloc, None);
            // The image's bytes before the lists, packed into `before`.
            if let Some(before) = before.as_ref() {
                for &(a, n, b, _, off) in &items {
                    if let Some(st) = self.stretches.get(&b) {
                        pre.CopyBufferRegion(before, off as u64, &st.res, (a - b) as u64, n as u64);
                    }
                }
            }
            pre.CopyBufferRegion(&mask, 0, &zero, 0, mask_bytes as u64);
            let mut back = vec![crate::host::transition(&mask, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)];
            if let Some(before) = before.as_ref() {
                back.push(crate::host::transition(before, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON));
                let mut bases: Vec<usize> = items.iter().map(|c| c.2).collect();
                bases.dedup();
                for b in &bases {
                    if let Some(st) = self.stretches.get(b) {
                        back.push(crate::host::transition(&st.res, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON));
                    }
                }
            }
            pre.ResourceBarrier(&back);
            pre.Close().ok()?;

            let _ = check.Reset(&alloc, None);
            check.ResourceBarrier(&[uav_barrier()]);
            if let (Some(c), Some(before)) = (self.compare.as_ref(), before.as_ref()) {
                check.SetComputeRootSignature(&c.root);
                check.SetPipelineState(&c.pso);
                check.SetComputeRootUnorderedAccessView(3, mask.GetGPUVirtualAddress());
                check.SetComputeRootUnorderedAccessView(4, out.0.GetGPUVirtualAddress());
                for &(a, n, b, first, off) in &items {
                    let Some(st) = self.stretches.get(&b) else { continue };
                    let pages = n / PAGE;
                    let across = pages.clamp(1, 65535) as u32;
                    let rows = pages.div_ceil(across as usize) as u32;
                    let constants = [pages as u32, across, first, cap as u32, 0u32, 0, 0, 0];
                    check.SetComputeRoot32BitConstants(0, 8, constants.as_ptr().cast(), 0);
                    check.SetComputeRootShaderResourceView(1, st.gpu + (a - b) as u64);
                    check.SetComputeRootShaderResourceView(2, before.GetGPUVirtualAddress() + off as u64);
                    check.Dispatch(across, rows, 1);
                }
                check.ResourceBarrier(&[uav_barrier()]);
                // Local (DILIH_TILED read-back): the count into the output's header.
                let constants = [0u32, 1, 0, cap as u32, 1u32, 0, 0, 0];
                check.SetComputeRoot32BitConstants(0, 8, constants.as_ptr().cast(), 0);
                check.Dispatch(1, 1, 1);
                check.ResourceBarrier(&[uav_barrier()]);
            }
            check.Close().ok()?;
        }
        add(at::CHECKS, 1);
        // A scratch grown past what is kept goes once this submission's lists are done (the
        // graveyard drops it past `done`); the next big compare makes one of its own size.
        if self.before.as_ref().is_some_and(|b| retires_compare_scratch(b.1))
            && let Some((old, _)) = self.before.take()
        {
            self.graveyard.push((done, old));
        }
        self.checks.push_back(Check { done, out, ranges, whole });
        self.to_signal = Some(done);
        Some((pre.cast().ok()?, check.cast().ok()?))
    }

    /// Local (DILIH_TILED fix): the read-back in two steps, so that the image's lock is not
    /// held while the card copies (it held up the submitting thread behind every read-back).
    /// This step: the pages of checks whose submission has run are copied into the read-back
    /// staging on our queue, as many as it holds. Returns the copies (title address, offset in
    /// the staging, bytes) and the fence value after which the staging holds them.
    fn land_take(&mut self) -> Option<(Vec<(usize, usize, usize)>, u64)> {
        // SAFETY: a plain query.
        let completed = unsafe { self.done_fence.GetCompletedValue() };
        while self.checks.front().is_some_and(|c| c.done <= completed) {
            let Some(check) = self.checks.pop_front() else { break };
            let mut pages: Vec<(usize, usize)> = check.whole.clone();
            // Local (DILIH_TILED read-back): the changed chunks are in the output already
            // (the submission has run): merged from there, with no copy. Past its room, the
            // compared ranges are read back by page as before.
            let (_, p, cap) = check.out;
            // SAFETY: the output's mapping; the submission that writes it has run.
            let count = unsafe { (p as *const u32).read_volatile() } as usize;
            if count > cap {
                add(at::OVERFLOWS, 1);
                pages.extend(check.ranges.iter().map(|&(a, n, _)| (a, n * CHUNK)));
            } else if count > 0 {
                add(at::CARD_CHUNKS, count as u64);
                // SAFETY: inside the output (`OUT_HEAD + cap * (4 + CHUNK)` bytes).
                let numbers = unsafe { std::slice::from_raw_parts(p.add(OUT_HEAD) as *const u32, count) };
                let data = unsafe { p.add(OUT_HEAD + cap * 4) };
                let mut order: Vec<(usize, usize)> = numbers
                    .iter()
                    .enumerate()
                    .filter_map(|(slot, &c)| {
                        let i = check.ranges.partition_point(|r| r.2 <= c).checked_sub(1)?;
                        let (a, n, first) = check.ranges[i];
                        let k = (c - first) as usize;
                        (k < n).then_some((a + k * CHUNK, slot))
                    })
                    .collect();
                order.sort_unstable();
                let mut i = 0;
                let mut chunks: Vec<(usize, *const u8)> = Vec::with_capacity(CHUNKS);
                while i < order.len() {
                    let pg = order[i].0 & !(PAGE - 1);
                    chunks.clear();
                    while i < order.len() && order[i].0 & !(PAGE - 1) == pg {
                        let (va, slot) = order[i];
                        // SAFETY: slot < count <= cap: inside the output's bytes.
                        chunks.push(((va - pg) / CHUNK, unsafe { data.add(slot * CHUNK) } as *const u8));
                        i += 1;
                    }
                    self.merge_page(pg, &chunks);
                }
                self.flush_writes();
            }
            self.land_left.extend(pages.into_iter().map(|(a, n)| (a, n, check.done)));
            self.mask_pool.push(check.out);
        }
        self.graveyard.retain(|(v, _)| *v > completed);
        if self.land_left.is_empty() {
            return None;
        }
        let (rb, _) = self.readback_buf()?;
        let mut pending: Vec<(usize, usize, usize)> = Vec::new();
        let mut used = 0usize;
        let mut after = 0u64;
        let mut open = false;
        while used < READBACK_STAGING {
            let Some((a, n, done)) = self.land_left.pop_front() else { break };
            let Some((b, len, _)) = self.stretch_of(a) else { continue };
            let tile = a & !(TILE - 1);
            let step = n.min(tile + TILE - a).min(b + len - a);
            if step < n {
                self.land_left.push_front((a + step, n - step, done));
            }
            if !self.mapped.contains_key(&tile) {
                continue;
            }
            let step = step.min(READBACK_STAGING - used);
            if step < n.min(tile + TILE - a).min(b + len - a) {
                // Cut by the staging's end: the rest at the next take.
                let rest = n.min(tile + TILE - a).min(b + len - a) - step;
                self.land_left.push_front((a + step, rest, done));
            }
            if !open {
                // SAFETY: the list's last work finished (each take is waited for).
                unsafe {
                    let _ = self.rb_alloc.Reset();
                    let _ = self.rb_list.Reset(&self.rb_alloc, None);
                }
                open = true;
            }
            after = after.max(done);
            let Some((_, _, res)) = self.stretch_of(a) else { break };
            // SAFETY: an open list of ours; live buffers; inside both.
            unsafe { self.rb_list.CopyBufferRegion(&rb, used as u64, res, (a - b) as u64, step as u64) };
            pending.push((a, used, step));
            used += step;
        }
        if !open {
            return None;
        }
        // SAFETY: our queue and fences; a list of ours, recorded. The host's queue signalled
        // `after` behind the lists (it has: the checks were taken only once it had).
        unsafe {
            let _ = self.queue.Wait(&self.done_fence, after);
            if self.rb_list.Close().is_ok()
                && let Ok(l) = self.rb_list.cast::<ID3D12CommandList>()
            {
                self.queue.ExecuteCommandLists(&[Some(l)]);
            }
        }
        self.signal();
        self.rb_last = self.value;
        Some((pending, self.value))
    }

    /// The second step of [`State::land_take`], once the card has copied: merged.
    fn land_merge(&mut self, pending: &[(usize, usize, usize)]) {
        self.reclaim_ring();
        let Some((_, p)) = self.readback.clone() else { return };
        for &(va, off, len) in pending {
            let mut at = va;
            while at < va + len {
                let pg = at & !(PAGE - 1);
                let step = (pg + PAGE).min(va + len) - at;
                // SAFETY: inside the read-back staging's mapping.
                let gpu = unsafe { std::slice::from_raw_parts(p.add(off + (at - va)), step) };
                self.merge(at, gpu);
                at += step;
            }
        }
        self.flush_writes();
    }

    /// The card's bytes `gpu` of title memory at `va` (inside one 4 KiB page, 64-byte aligned
    /// in practice) merged into title memory: a chunk the CPU changed since it was last sent
    /// keeps the CPU's bytes; another takes the card's, and its hash becomes the card's.
    fn merge(&mut self, va: usize, gpu: &[u8]) {
        let pg = va & !(PAGE - 1);
        let first = (va - pg) / CHUNK;
        let last = ((va - pg) + gpu.len()).div_ceil(CHUNK).min(CHUNKS);
        let mut chunks: Vec<(usize, *const u8)> = Vec::with_capacity(CHUNKS);
        for k in first..last {
            let (lo, hi) = (k * CHUNK, (k + 1) * CHUNK);
            // The card's bytes of this chunk, where `gpu` holds them.
            let (glo, ghi) = (lo.max(va - pg) - (va - pg), (hi - (va - pg)).min(gpu.len()));
            if ghi <= glo || ghi - glo != CHUNK {
                continue;
            }
            chunks.push((k, gpu[glo..].as_ptr()));
        }
        self.merge_page(pg, &chunks);
    }

    /// Local (DILIH_TILED read-back): the card's bytes of chunks of the 4 KiB page `pg`
    /// ((chunk in the page, 64 bytes)) merged as [`State::merge`] says; title memory opened
    /// once for the page, and written with a plain copy where it can be.
    fn merge_page(&mut self, pg: usize, chunks: &[(usize, *const u8)]) {
        let t = pg & !(TILE - 1);
        let Some(entry) = self.mapped.get_mut(&t) else { return };
        let idx = (pg - t) / PAGE;
        if entry.holes & (1 << idx) != 0 || chunks.is_empty() {
            return;
        }
        let mut cpu = [0u8; PAGE];
        if !crate::host::read_into(pg as *const u8, &mut cpu) {
            return;
        }
        let was = cpu;
        let sent = entry.sent[idx].get_or_insert_with(|| Box::new(BLANK_PAGE));
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for &(k, gp) in chunks {
            let (lo, hi) = (k * CHUNK, (k + 1) * CHUNK);
            // SAFETY: the caller's 64 bytes.
            let g = unsafe { std::slice::from_raw_parts(gp, CHUNK) };
            let c = &cpu[lo..hi];
            if fingerprint_of(c) != sent[k] {
                // The CPU changed it since it was sent: the CPU's stands.
                if g != c {
                    add(at::CONFLICT_CHUNKS, 1);
                }
                continue;
            }
            if g != c {
                cpu[lo..hi].copy_from_slice(g);
                sent[k] = fingerprint_of(g);
                extend_runs(&mut runs, lo, CHUNK);
            }
        }
        if !runs.is_empty() {
            self.merges += 1;
            entry.merged = self.merges;
            // (port) The title's bytes as read, beside the merged ones: only the dwords that
            // differ are stored ([`State::flush_writes`]).
            self.to_write.push((pg, Box::new(was), Box::new(cpu), runs));
        }
        add(at::BACK_PAGES, 1);
    }

    /// Local (DILIH_TILED read-back): the pages [`State::merge_page`] changed written into
    /// title memory, title memory told and opened once per 64 KiB block they share.
    ///
    /// Local (DILIH_TILED fix): as the copies' merges do. (port) As this tree's landings
    /// put theirs (`Shadow` `put_changed`): the range is told first
    /// (`crate::watch::landing`: noted landed for `DILIH_FILL_TITLE`, its guarded blocks
    /// opened), then only the dwords that differ from the title's bytes as read are stored
    /// where `crate::safecopy` is on, else the kernel's write (`write_mapped`).
    fn flush_writes(&mut self) {
        let mut pages = std::mem::take(&mut self.to_write);
        if pages.is_empty() {
            return;
        }
        let writing = std::time::Instant::now();
        pages.sort_unstable_by_key(|p| p.0);
        let mut i = 0;
        while i < pages.len() {
            let block = pages[i].0 & !(TILE - 1);
            let mut j = i;
            while j < pages.len() && pages[j].0 & !(TILE - 1) == block {
                j += 1;
            }
            let group = &pages[i..j];
            let lo = group[0].0 + group[0].3[0].0;
            let last = &group[group.len() - 1];
            let hi = last.0 + last.3.last().map_or(0, |r| r.0 + r.1);
            crate::watch::landing(lo, hi - lo);
            for (pg, was, cpu, runs) in group {
                for &(off, n) in runs {
                    let dst = (pg + off) as *mut u8;
                    // SAFETY: title memory; a page of it that is not there fails the put.
                    let put = crate::safecopy::on() && unsafe { crate::safecopy::put_changed(dst, &was[off..off + n], &cpu[off..off + n]) };
                    if !put {
                        crate::host::write_mapped(dst, cpu[off..].as_ptr(), n);
                    }
                    add(at::BACK_BYTES, n as u64);
                }
            }
            i = j;
        }
        add(at::WRITE_US, writing.elapsed().as_micros() as u64);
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
        let reserved_mb = RESERVED.lock().unwrap_or_else(|e| e.into_inner()).values().sum::<usize>() >> 20;
        let used_mb = self.stretches.values().map(|s| s.used.1.saturating_sub(s.used.0)).sum::<usize>() >> 20;
        tracing::info!(
            "tiled image (DILIH_TILED): {} MB covered in {} stretches ({} MB reserved by the title), {} tiles mapped ({} MB of video memory in {} heaps, {} mapping calls in all); \
             per frame: {:.2} MB uploaded in {:.0} chunks, {:.1} ms scanning, {:.1} compares over {:.1} MB, {:.1} pages read back ({:.2} MB merged, {:.1} MB read back whole), \
             {:.0} chunks the CPU had changed under shader writes; uses on the image {} in all; fell back to copies: {} outside covered memory, {} across a stretch's end, \
             {} over DILIH_TILED_MB, {} no device or reserved buffer; {} spans not write-watched; {} tiles leaked; per frame: {:.1} ms asking the journal, {:.0} pages hashed, {:.1} ms mapping tiles, {:.1} ms sending up, {:.1} ms landing; {:.0} chunks the card changed handed back, {:.2} compares past their room; {:.0} chunks of copies at their place not sent up; landing: {:.1} ms for the lock, {:.1} ms merging, of which {:.1} ms writing{}",
            used_mb,
            self.stretches.len(),
            reserved_mb,
            self.mapped.len(),
            (self.pools.len() * POOL_TILES as usize * TILE) >> 20,
            self.pools.len(),
            s[at::MAPS],
            d[at::UP_BYTES] as f64 / frames / (1 << 20) as f64,
            d[at::UP_RUNS] as f64 / frames,
            d[at::SCAN_US] as f64 / frames / 1000.0,
            d[at::CHECKS] as f64 / frames,
            d[at::COMPARED] as f64 / frames / (1 << 20) as f64,
            d[at::BACK_PAGES] as f64 / frames,
            d[at::BACK_BYTES] as f64 / frames / (1 << 20) as f64,
            d[at::WHOLE_BACK] as f64 / frames / (1 << 20) as f64,
            d[at::CONFLICT_CHUNKS] as f64 / frames,
            s[at::PLACED],
            s[at::NOT_COVERED],
            s[at::STRADDLES],
            s[at::OVER_BUDGET],
            s[at::NO_DEVICE],
            s[at::UNWATCHED],
            s[at::LEAKED_TILES],
            d[at::ASK_US] as f64 / frames / 1000.0,
            d[at::HASHED] as f64 / frames,
            d[at::MAP_US] as f64 / frames / 1000.0,
            d[at::UP_US] as f64 / frames / 1000.0,
            d[at::LAND_US] as f64 / frames / 1000.0,
            d[at::CARD_CHUNKS] as f64 / frames,
            d[at::OVERFLOWS] as f64 / frames,
            d[at::PLACED_CHUNKS] as f64 / frames,
            d[at::LAND_LOCK_US] as f64 / frames / 1000.0,
            d[at::LAND_TAKE_US] as f64 / frames / 1000.0,
            d[at::WRITE_US] as f64 / frames / 1000.0,
            self.check.line(),
        );
        self.line = (frame, now, s);
    }
}

/// The compare pass: one group of 64 threads per 4 KiB page, a thread per 64 bytes. Local
/// (DILIH_TILED read-back): a chunk whose bytes differ from the bytes before takes a slot
/// (the counter is in video memory) and writes its number and its bytes into the output, in
/// the PC's memory; plain stores only go there. With `mode` 1, one thread writes the count into
/// the output's header.
const COMPARE: &str = r#"
#define RS "RootConstants(num32BitConstants=8, b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1)"
cbuffer Range : register(b0) {
    uint pages;
    uint across;
    uint first_chunk;
    uint cap;
    uint mode;
    uint unused0;
    uint unused1;
    uint unused2;
};
ByteAddressBuffer image : register(t0);
ByteAddressBuffer before : register(t1);
RWByteAddressBuffer counter : register(u0);
RWByteAddressBuffer output : register(u1);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 g : SV_GroupID, uint t : SV_GroupIndex) {
    if (mode == 1u) {
        if (t == 0u) {
            output.Store(0, counter.Load(0));
        }
        return;
    }
    uint page = g.y * across + g.x;
    if (page >= pages) {
        return;
    }
    uint at = page * 4096u + t * 64u;
    uint4 a0 = image.Load4(at);
    uint4 a1 = image.Load4(at + 16u);
    uint4 a2 = image.Load4(at + 32u);
    uint4 a3 = image.Load4(at + 48u);
    uint4 b0 = before.Load4(at);
    uint4 b1 = before.Load4(at + 16u);
    uint4 b2 = before.Load4(at + 32u);
    uint4 b3 = before.Load4(at + 48u);
    if (any(a0 != b0) || any(a1 != b1) || any(a2 != b2) || any(a3 != b3)) {
        uint slot;
        counter.InterlockedAdd(0, 1u, slot);
        if (slot < cap) {
            output.Store(256u + slot * 4u, first_chunk + page * 64u + t);
            uint d = 256u + cap * 4u + slot * 64u;
            output.Store4(d, a0);
            output.Store4(d + 16u, a1);
            output.Store4(d + 32u, a2);
            output.Store4(d + 48u, a3);
        }
    }
}
"#;

/// A barrier for every unordered-access write before it (as `crate::indirect`'s).
fn uav_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Hooks for `crate::host` and `crate::shadow`.

/// (port) A title buffer copy into `[at, at + len)` of the image is done by the card at its
/// place in a list (`DILIH_COPIES_IN_PLACE`), and title memory took the same bytes at
/// submission (`Shadow::placed_copy`): the 64-byte chunks the range holds whole count as
/// sent, so the scan does not send them up ahead of the list (where draws before the copy
/// would read them). What the card makes of them comes back by the compare, as any shader
/// write. Chunks the range holds in part go up as before.
pub(crate) fn placed(at: usize, len: usize) {
    crate::pool_mirror::placed(at, len);
    if !on() || len < CHUNK {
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
        if let Some(entry) = s.mapped.get_mut(&t)
            && entry.holes & (1 << k) == 0
            && crate::host::read_into(pg as *const u8, &mut page)
        {
            let sent = entry.sent[k].get_or_insert_with(|| Box::new(BLANK_PAGE));
            let (a, b) = (from.max(pg) - pg, to.min(pg + PAGE) - pg);
            for c in a / CHUNK..b / CHUNK {
                sent[c] = fingerprint_of(&page[c * CHUNK..(c + 1) * CHUNK]);
            }
            add(at::PLACED_CHUNKS, ((b - a) / CHUNK) as u64);
        }
        pg += PAGE;
    }
}

/// Before the host's queue runs a submission's lists: what the title changed in the image goes
/// up (on our queue; `queue` waits for it on the card), and for the ranges the lists' shaders
/// write in the image (`writes`), the two lists that go before and after them. `behind`: the
/// host queue's fence and the last value signalled on it (with [`ordered`], the uploads wait
/// on the card for it).
pub(crate) fn before_execute(
    queue: &ID3D12CommandQueue,
    behind: (&ID3D12Fence, u64),
    uses: &[(usize, usize)],
    writes: &[(usize, usize)],
) -> Option<(ID3D12CommandList, ID3D12CommandList)> {
    if uses.is_empty() && writes.is_empty() && lock_state().as_ref().is_none_or(|s| s.to_zero.is_empty() && s.pending_maps.is_empty()) {
        return None;
    }
    let _phase = Phase::enter(PH_BEFORE);
    // Local (DILIH_TILED read-back): one submission at a time here; the image's lock is let
    // go while the pages are hashed.
    static SUBMITTING: Mutex<()> = Mutex::new(());
    let _submitting = SUBMITTING.lock().unwrap_or_else(|e| e.into_inner());
    let started = std::time::Instant::now();
    let (mut zeros, pages, merges) = {
        let mut g = lock_state();
        let s = g.as_mut()?;
        // SAFETY: a plain query.
        let completed = unsafe { s.done_fence.GetCompletedValue() };
        s.graveyard.retain(|(v, _)| *v > completed);
        // Tiles taken again since the last submission (`place_for`): cleared, and their hashes
        // with them, before the scan. Tiles the scan itself maps are new entries (no hashes)
        // and are cleared with these, ahead of the scan's uploads.
        let zeros = std::mem::take(&mut s.to_zero);
        for &(a, n) in &zeros {
            s.clear_sent(a, n);
        }
        (zeros, s.scan(uses), s.merges)
    };
    let hashes = hash_pages(&pages);
    let mut g = lock_state();
    let s = g.as_mut()?;
    let runs = s.apply_hashes(&pages, &hashes, merges);
    zeros.append(&mut s.to_zero);
    add(at::SCAN_US, started.elapsed().as_micros() as u64);
    // Local (DILIH_TILED fix): the tiles taken since the last submission mapped first.
    s.flush_maps();
    // Clears before the title's bytes: the copies of one queue run in order.
    let uploading = std::time::Instant::now();
    if ordered() && (!zeros.is_empty() || !runs.is_empty()) && behind.1 > 0 {
        // SAFETY: our queue and the host's fence; the value is signalled on the host's
        // queue already (or will be: a submission's signal follows its lists).
        unsafe {
            let _ = s.queue.Wait(behind.0, behind.1);
        }
    }
    s.upload_zeros(&zeros);
    if !runs.is_empty() {
        s.upload_dirty(&runs);
    }
    add(at::UP_US, uploading.elapsed().as_micros() as u64);
    // Local (mem step 2): the check of the image against title memory (`DILIH_MIRROR_CHECK`).
    if crate::mirrorcheck::on() {
        for &(a, n) in writes {
            crate::pool_mirror::plan::insert(&mut s.gpu_written, a, a + n);
        }
        s.check.land();
        if s.check.due() {
            s.sample(uses);
        }
    }
    if s.value > s.waited {
        // SAFETY: the host's queue and our fence; the value is signalled on our queue already.
        unsafe {
            let _ = queue.Wait(&s.fence, s.value);
        }
        s.waited = s.value;
    }
    let lists = if writes.is_empty() { None } else { s.make_check(writes) };
    s.say();
    lists
}

/// Right after the host's queue was given a submission's lists, before its own signal: the done
/// value of the submission's check, if [`before_execute`] made one.
pub(crate) fn after_execute(queue: &ID3D12CommandQueue) {
    if !on() {
        return;
    }
    let _phase = Phase::enter(PH_AFTER);
    let mut g = lock_state();
    let Some(s) = g.as_mut() else { return };
    if let Some(done) = s.to_signal.take() {
        // SAFETY: the host's queue and our fence.
        unsafe {
            let _ = queue.Signal(&s.done_fence, done);
        }
    }
}

/// Where host copies are copied back after submissions have run: the image's changed pages of
/// those submissions merged into title memory.
pub(crate) fn hand_back() {
    if !on() {
        return;
    }
    let _phase = Phase::enter(PH_LAND);
    // One landing at a time (the read-back staging is one).
    static LANDING: Mutex<()> = Mutex::new(());
    let _landing = LANDING.lock().unwrap_or_else(|e| e.into_inner());
    let started = std::time::Instant::now();
    loop {
        let (job, fence) = {
            let waiting = std::time::Instant::now();
            let mut g = lock_state();
            add(at::LAND_LOCK_US, waiting.elapsed().as_micros() as u64);
            let Some(s) = g.as_mut() else { return };
            let taking = std::time::Instant::now();
            let job = s.land_take();
            add(at::LAND_TAKE_US, taking.elapsed().as_micros() as u64);
            (job, s.fence.clone())
        };
        let Some((pending, value)) = job else { break };
        // Waited for without the image's lock. SAFETY: our fence; a null event blocks until
        // the value is reached.
        unsafe {
            if fence.GetCompletedValue() < value {
                let _ = fence.SetEventOnCompletion(value, HANDLE::default());
            }
        }
        let mut g = lock_state();
        let Some(s) = g.as_mut() else { return };
        s.land_merge(&pending);
    }
    add(at::LAND_US, started.elapsed().as_micros() as u64);
}

#[cfg(test)]
#[path = "tiled_tests.rs"]
mod tests;
