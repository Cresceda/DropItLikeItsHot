//! (#127, `VICTORY_DXR_SPLICE`) The host's top level of the same frame as the title's.
//!
//! The title rebuilds its top level each frame from instance descriptions it writes in another
//! order each time (run D24: 36% of places keep their bottom level from one build to the next),
//! and the programs that use a hit read the instance's index in that frame's order (its leaf
//! node's +112) and its contribution and flags (+52, a copy of the description's dword 13: run
//! D25). A host top level built from an older copy of the descriptions names other instances.
//!
//! So where the title records its top-level build (its `ComputeInstanceBounds` step), a pass of
//! ours is recorded right after it in the same list: a kernel that turns that frame's
//! descriptions (read from the host copy the title's step reads) into the host's (each title
//! bottom level's address replaced by the host's build of it, looked up in a table the builder
//! publishes; an instance whose bottom level the host has not built made inactive, so the
//! instance index stays the title's), then the host's top-level build of them into one of a
//! ring of buffers, with the barriers between. A spliced traversal ([`victory_shader::native`])
//! traces the last one built ([`current`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// Root: u0-u7 the title's descriptions page by page (each 64 KiB page's start in the host copy
/// holding it; unordered-access views, as the title's shaders use those copies: a read view
/// would promote a copy in the common state to a read state for the rest of the list, and the
/// title's later writes to it, its skinning's in run D27, would go wrong), t0 the table of
/// built bottom levels (title address, host address, first triangle: 8 words each, sorted by title address), u8
/// the host's descriptions, b0 (count, byte of the first description in the first page,
/// entries in t0).
const SOURCE: &str = r#"
#define RS "UAV(u0), UAV(u1), UAV(u2), UAV(u3), UAV(u4), UAV(u5), UAV(u6), UAV(u7), SRV(t0), UAV(u8), RootConstants(num32BitConstants=3, b0)"
RWByteAddressBuffer p0 : register(u0);
RWByteAddressBuffer p1 : register(u1);
RWByteAddressBuffer p2 : register(u2);
RWByteAddressBuffer p3 : register(u3);
RWByteAddressBuffer p4 : register(u4);
RWByteAddressBuffer p5 : register(u5);
RWByteAddressBuffer p6 : register(u6);
RWByteAddressBuffer p7 : register(u7);
ByteAddressBuffer built : register(t0);
RWByteAddressBuffer host : register(u8);
cbuffer C : register(b0) { uint count; uint first; uint entries; };
// 16 bytes at byte `at` of the title's descriptions: page at >> 16 (each page's own view).
uint4 title(uint at) {
    uint o = at & 0xFFFF;
    switch (at >> 16) {
        case 0: return p0.Load4(o);
        case 1: return p1.Load4(o);
        case 2: return p2.Load4(o);
        case 3: return p3.Load4(o);
        case 4: return p4.Load4(o);
        case 5: return p5.Load4(o);
        case 6: return p6.Load4(o);
        default: return p7.Load4(o);
    }
}
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint i : SV_DispatchThreadID) {
    if (i >= count) return;
    // A description is 64 bytes on 64: never across a page.
    uint at = first + i * 64;
    uint4 t0 = title(at);
    uint4 t1 = title(at + 16);
    uint4 t2 = title(at + 32);
    uint4 t3 = title(at + 48);
    // The bottom level's address (dwords 14-15) in the table, by halving.
    uint lo = 0, hi = entries;
    uint2 found = uint2(0, 0);
    uint base = 0;
    while (lo < hi) {
        uint mid = (lo + hi) / 2;
        uint4 e = built.Load4(mid * 32);
        bool less = e.y < t3.w || (e.y == t3.w && e.x < t3.z);
        if (e.x == t3.z && e.y == t3.w) { found = e.zw; base = built.Load(mid * 32 + 16); break; }
        if (less) lo = mid + 1; else hi = mid;
    }
    bool ready = found.x != 0 || found.y != 0;
    // Id: the bottom level's first triangle in the triangle buffer (ours: the title's id is not
    // read on this path), the title's mask where built, else none.
    t3.x = ready ? ((t3.x & 0xFF000000u) | (base & 0xFFFFFFu)) : 0u;
    t3.zw = found;
    uint dst = i * 64;
    host.Store4(dst, t0);
    host.Store4(dst + 16, t1);
    host.Store4(dst + 32, t2);
    host.Store4(dst + 48, t3);
}
"#;

/// Most instances one top level takes.
const MOST: u32 = 1 << 14;
/// Pages of descriptions the kernel reads (8 of 64 KiB: some 8000 instances).
const PAGES: usize = 8;
/// Top levels in the ring: three a frame (run D52: ~3800 and ~1300 instances, and a near field of
/// 40-80), so a slot is reused some eight frames later, after the title's frames in flight.
const RING: usize = 24;
/// Smallest title build that gets one (not the title's one-instance builds; the near field the
/// checkerboard shadows walk is 40-80 instances, run D52).
const SMALLEST: u32 = 16;

struct Slot {
    descs: ID3D12Resource,
    tlas: ID3D12Resource,
    scratch: ID3D12Resource,
}

struct Frame {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    ring: Vec<Slot>,
    next: usize,
}

static FRAME: Mutex<Option<Result<Frame, String>>> = Mutex::new(None);

/// The table of built bottom levels the builder publishes: buffer and entries.
static TABLE: Mutex<Option<(ID3D12Resource, u32)>> = Mutex::new(None);

/// (Diagnostics) `VICTORY_DXR_COVERAGE=1`: how many of the title's instances the same-frame top
/// level can trace. The kernel makes an instance inactive (mask 0: every ray passes through it)
/// when its bottom level's title address is not in the table, so a ray at it misses and the
/// title's code takes the sky. Once a second every top-level build of one frame is read from the
/// CPU's view of the descriptions (the title's CPU writes them) and each instance's bottom level
/// looked up in the table's title addresses; a line every ten seconds per title top level. Reads
/// only: nothing the card does changes.
fn coverage_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DXR_COVERAGE").is_some_and(|v| v == "1"))
}

/// (Diagnostics) `VICTORY_DXR_ALL_MISS=1`: the same-frame top level is built with every instance
/// inactive (the kernel is given an empty table), so every native ray misses while the rest of
/// the path (decode, builds, splices) runs as before. A picture that does not change with it
/// says the rays were not hitting anything. (The idea of Darner's `DARNER_HW_RT_LIFT=0`,
/// GPL-3.0.)
fn all_miss() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DXR_ALL_MISS").is_some_and(|v| v == "1"))
}

/// The table's title addresses that have a host build (host address not 0), sorted.
static KEYS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// Per title top level (base): (builds sampled, instances, title mask 0, no address, traceable,
/// not in the table, with a host build of address 0); the bottom levels not in the table (a few).
#[derive(Default)]
struct Cover {
    builds: u64,
    instances: u64,
    masked: u64,
    no_address: u64,
    traceable: u64,
    missing: u64,
    examples: Vec<u64>,
}

/// (frame being sampled, when that sampling began, when the last line was, per base).
static COVER: Mutex<(u64, Option<std::time::Instant>, Option<std::time::Instant>, Vec<(u64, u32, Cover)>)> =
    Mutex::new((0, None, None, Vec::new()));

/// What one instance description's bottom level is in the table: (title mask 0, no address,
/// traceable, not in the table). `d` is the description's 8 quadwords: dword 12's top byte is the
/// mask, dwords 14-15 the bottom level's address.
fn classify(d: &[u64], keys: &[u64]) -> (bool, bool, bool, bool) {
    let mask = (d[6] as u32) >> 24;
    let bottom = d[7];
    if mask == 0 {
        return (true, false, false, false);
    }
    if bottom == 0 {
        return (false, true, false, false);
    }
    let found = keys.binary_search(&bottom).is_ok();
    (false, false, found, !found)
}

/// [`coverage_on`]'s sampling of one title top-level build over `count` descriptions at `descs`.
fn coverage(base: u64, descs: u64, count: u32) {
    let frame = crate::frame::current();
    let now = std::time::Instant::now();
    let mut c = COVER.lock().unwrap_or_else(|e| e.into_inner());
    if c.0 != frame {
        // A frame is sampled whole once a second.
        if c.1.is_some_and(|t| now.duration_since(t) < std::time::Duration::from_secs(1)) {
            return;
        }
        c.0 = frame;
        c.1 = Some(now);
    }
    let n = count.min(MOST) as usize;
    let mut w = vec![0u64; n * 8];
    if !crate::texture::committed(descs as *const u8, n * 64) {
        return;
    }
    crate::host::copy_mapped(w.as_mut_ptr().cast(), descs as *const u8, n * 64, false);
    let keys = KEYS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let at = match c.3.iter().position(|e| e.0 == base) {
        Some(at) => at,
        None if c.3.len() < 8 => {
            c.3.push((base, count, Cover::default()));
            c.3.len() - 1
        }
        None => return,
    };
    let entry = &mut c.3[at];
    entry.1 = count;
    let s = &mut entry.2;
    s.builds += 1;
    for d in w.chunks_exact(8) {
        let (masked, no_address, traceable, missing) = classify(d, &keys);
        s.instances += 1;
        s.masked += u64::from(masked);
        s.no_address += u64::from(no_address);
        s.traceable += u64::from(traceable);
        if missing {
            s.missing += 1;
            if s.examples.len() < 4 && !s.examples.contains(&d[7]) {
                s.examples.push(d[7]);
            }
        }
    }
    if c.2.is_none_or(|t| now.duration_since(t) >= std::time::Duration::from_secs(10)) {
        c.2 = Some(now);
        let table = keys.len();
        for (base, count, s) in c.3.drain(..) {
            if s.instances == 0 {
                continue;
            }
            let pct = |v: u64| 100.0 * v as f64 / s.instances as f64;
            tracing::info!(
                "dxr coverage: title top level {base:#x} ({count} instances, {} builds sampled): {:.1}% traceable, {:.1}% not in the table of {table} \
                 built bottom levels (inactive: rays pass through), {:.1}% with no bottom level, {:.1}% the title's mask 0; not in the table e.g. {:x?} \
                 (VICTORY_DXR_COVERAGE=1)",
                s.builds,
                pct(s.traceable),
                pct(s.missing),
                pct(s.no_address),
                pct(s.masked),
                s.examples
            );
        }
    }
}

/// (#127) The frame's three biggest title top levels the host made its own of: (title base, host
/// address, instances) each, biggest first; and the frame they are of. A spliced trace takes
/// the one its walk's descriptor names ([`pair`], [`third`]).
static PAIR: Mutex<(u64, [(u64, u64, u32); 3])> = Mutex::new((0, [(0, 0, 0); 3]));

/// The frame's two biggest: ((title base, host address) of the first, of the second); the
/// second (0, 0) when the frame had one. The last frame's until this one has made one.
pub(crate) fn pair() -> ((u64, u64), (u64, u64)) {
    let p = PAIR.lock().unwrap_or_else(|e| e.into_inner()).1;
    ((p[0].0, p[0].1), (p[1].0, p[1].1))
}

/// The frame's third biggest (title base, host address): (0, 0) when it had fewer.
pub(crate) fn third() -> (u64, u64) {
    let p = PAIR.lock().unwrap_or_else(|e| e.into_inner()).1;
    (p[2].0, p[2].1)
}

/// Notes a host top level of `count` instances over the title's at `base` for the frame.
fn paired(base: u64, host: u64, count: u32) {
    let frame = crate::frame::current();
    pair_with(&mut PAIR.lock().unwrap_or_else(|e| e.into_inner()), frame, base, host, count);
}

/// [`paired`] on slots of its own (`p`): the frame's three biggest, biggest first.
fn pair_with(p: &mut (u64, [(u64, u64, u32); 3]), frame: u64, base: u64, host: u64, count: u32) {
    if p.0 != frame {
        // A new frame: its first build replaces the last frame's (the rest until more builds).
        *p = (frame, [(base, host, count), (0, 0, 0), (0, 0, 0)]);
        return;
    }
    let slots = &mut p.1;
    if let Some(s) = slots.iter_mut().find(|s| s.0 == base) {
        // A rebuild keeps its place.
        *s = (base, host, count);
        return;
    }
    if let Some(at) = slots.iter().position(|s| count > s.2) {
        for k in (at + 1..slots.len()).rev() {
            slots[k] = slots[k - 1];
        }
        slots[at] = (base, host, count);
    }
}
/// Since the last line: host top levels recorded, left out (no host copy of the descriptions in
/// one piece, no table yet, too many).
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// (recorded, no copy, no table, too many) since the last call.
pub(crate) fn counts() -> [u64; 4] {
    std::array::from_fn(|k| COUNTS[k].swap(0, Ordering::Relaxed))
}

/// (#127) Every title top-level build of a frame (base, instances), the host's or not: this
/// frame's so far, and the last whole frame's (for the dxr lines: which the pair leaves out).
static BUILDS: Mutex<(u64, Vec<(u64, u32)>, Vec<(u64, u32)>)> = Mutex::new((0, Vec::new(), Vec::new()));

fn note_build(base: u64, count: u32) {
    let frame = crate::frame::current();
    let mut b = BUILDS.lock().unwrap_or_else(|e| e.into_inner());
    if b.0 != frame {
        let done = std::mem::take(&mut b.1);
        if !done.is_empty() {
            b.2 = done;
        }
        b.0 = frame;
    }
    if b.1.len() < 64 {
        b.1.push((base, count));
    }
}

/// The last whole frame's title top-level builds (base, instances), in order.
pub(crate) fn last_builds() -> Vec<(u64, u32)> {
    BUILDS.lock().unwrap_or_else(|e| e.into_inner()).2.clone()
}

/// The builder's table of built bottom levels: (title address, host address, first triangle in
/// the triangle buffer), any order. Returns the buffer it replaces (kept by the caller until
/// title work in flight is done).
pub(crate) fn publish(device: &ID3D12Device5, built: &[(u64, u64, u32)]) -> Option<ID3D12Resource> {
    built.clone_into(&mut *BUILDER_ENTRIES.lock().unwrap_or_else(|e| e.into_inner()));
    let decoded = crate::dxr_decode::entries(true).unwrap_or_default();
    put_table(device, built, &decoded)
}

/// The builder's own entries of the table, kept to merge with the decode path's.
static BUILDER_ENTRIES: Mutex<Vec<(u64, u64, u32)>> = Mutex::new(Vec::new());
/// Tables the decode path's changes replaced, with the frame (title work in flight may read them).
static OLD_TABLES: Mutex<std::collections::VecDeque<(u64, ID3D12Resource)>> = Mutex::new(std::collections::VecDeque::new());

/// (#127, `VICTORY_DXR_DECODE`) The table again where the decode path's bottom levels changed:
/// before a top level is built from it.
fn republish() {
    let Some(decoded) = crate::dxr_decode::entries(false) else { return };
    let Some(device) = crate::host::host().and_then(|h| windows::core::Interface::cast::<ID3D12Device5>(&h.device).ok()) else { return };
    let built = BUILDER_ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(old) = put_table(&device, &built, &decoded) {
        let frame = crate::frame::current();
        let mut olds = OLD_TABLES.lock().unwrap_or_else(|e| e.into_inner());
        olds.push_back((frame, old));
        while olds.front().is_some_and(|(f, _)| frame.saturating_sub(*f) > 32) {
            olds.pop_front();
        }
    }
}

/// The table of `built` and `decoded` (a decoded one replacing the builder's of the same title
/// address); the buffer it replaces.
fn put_table(device: &ID3D12Device5, built: &[(u64, u64, u32)], decoded: &[(u64, u64, u32)]) -> Option<ID3D12Resource> {
    let mut by: std::collections::HashMap<u64, (u64, u32)> = built.iter().map(|&(t, h, b)| (t, (h, b))).collect();
    by.extend(decoded.iter().map(|&(t, h, b)| (t, (h, b))));
    let mut entries: Vec<(u64, u64, u32)> = by.into_iter().map(|(t, (h, b))| (t, h, b)).collect();
    entries.sort_unstable();
    if coverage_on() {
        *KEYS.lock().unwrap_or_else(|e| e.into_inner()) = entries.iter().filter(|e| e.1 != 0).map(|e| e.0).collect();
    }
    let words: Vec<u32> =
        entries.iter().flat_map(|&(t, h, b)| [t as u32, (t >> 32) as u32, h as u32, (h >> 32) as u32, b, 0, 0, 0]).collect();
    let buffer = crate::dxr_build::upload(device, &words).ok()?;
    TABLE.lock().unwrap_or_else(|e| e.into_inner()).replace((buffer, entries.len() as u32)).map(|(b, _)| b)
}

impl Frame {
    fn new(device: &ID3D12Device5) -> Result<Self, String> {
        let bytes = crate::dxr_trace::compile(SOURCE, windows::core::w!("cs_6_5"))?;
        // SAFETY: the container holds the root signature too; both read during the calls.
        let (root, pso) = unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &bytes).map_err(|e| format!("root signature: {e}"))?;
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                    ..Default::default()
                })
                .map_err(|e| format!("pipeline: {e}"))?;
            (root, pso)
        };
        let inputs = inputs(0, MOST);
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: a plain query.
        unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info) };
        use crate::dxr_build::buffer;
        let mut ring = Vec::with_capacity(RING);
        for _ in 0..RING {
            let e = |e: windows::core::Error| format!("buffers: {e}");
            ring.push(Slot {
                descs: buffer(device, D3D12_HEAP_TYPE_DEFAULT, u64::from(MOST) * 64, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE).map_err(e)?,
                tlas: buffer(device, D3D12_HEAP_TYPE_DEFAULT, info.ResultDataMaxSizeInBytes, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE)
                    .map_err(e)?,
                scratch: buffer(device, D3D12_HEAP_TYPE_DEFAULT, info.ScratchDataSizeInBytes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS).map_err(e)?,
            });
        }
        Ok(Self { root, pso, ring, next: 0 })
    }
}

/// A top level's inputs: `count` descriptions at `descs`, built fast (once a frame).
fn inputs(descs: u64, count: u32) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD,
        NumDescs: count,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: descs },
    }
}

/// A UAV barrier on `r` (null: all).
fn uav(r: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        // SAFETY: a borrowed pointer for the call that takes the barrier.
        Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: unsafe { std::mem::transmute_copy(r) } }) },
    }
}

/// A transition of buffer `r`.
fn transition(r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer for the call that takes the barrier.
                pResource: unsafe { std::mem::transmute_copy(r) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// After the title's top-level step over `count` descriptions at title address `descs` (into the
/// title top level at `base`, its leaves from `leaves`, at most `budget`),
/// recorded in `list`: the host's top level of the same descriptions. Whether it recorded
/// anything (the caller then sets its own root signature and pipeline again).
pub(crate) fn record(list: &ID3D12GraphicsCommandList, base: u64, descs: u64, count: u32, leaves: u64, budget: u32) -> bool {
    note_build(base, count);
    if count < SMALLEST {
        return false;
    }
    if count > MOST {
        COUNTS[3].fetch_add(1, Ordering::Relaxed);
        return false;
    }
    let Some((pages, first)) = crate::memory::pages_at(descs, u64::from(count) * 64, PAGES) else {
        COUNTS[1].fetch_add(1, Ordering::Relaxed);
        return false;
    };
    if crate::dxr_decode::on() {
        republish();
    }
    if coverage_on() {
        coverage(base, descs, count);
    }
    let Some((table, entries)) = TABLE.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        COUNTS[2].fetch_add(1, Ordering::Relaxed);
        return false;
    };
    let Ok(list4) = list.cast::<ID3D12GraphicsCommandList4>() else { return false };
    let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
    if frame.is_none() {
        let made = crate::host::host()
            .and_then(|h| h.device.cast::<ID3D12Device5>().ok())
            .ok_or_else(|| "no ID3D12Device5".to_owned())
            .and_then(|d| Frame::new(&d));
        if let Err(e) = &made {
            tracing::warn!("dxr: the same-frame top level cannot be made: {e} (VICTORY_DXR_SPLICE=1)");
        }
        *frame = Some(made);
    }
    let Some(Ok(f)) = frame.as_mut() else { return false };
    let Ok(first) = u32::try_from(first) else { return false };
    // SAFETY: the copy and the table outlive the run (the table's old buffers wait out the
    // builder's grace).
    let entries = if all_miss() { 0 } else { entries };
    let (tlas, host_descs) = unsafe { f.record_with(&list4, &pages, first, count, table.GetGPUVirtualAddress(), entries) };
    paired(base, tlas, count);
    crate::dxr_leaves::noted(base, leaves, budget, host_descs, count);
    COUNTS[0].fetch_add(1, Ordering::Relaxed);
    true
}

impl Frame {
    /// Records the kernel over `count` title descriptions from byte `first` of the first of
    /// `pages` (GPU addresses where each 64 KiB page starts, in unordered-access state) with
    /// the table of `entries` at `table`, then the build into the ring's next slot: its top
    /// level's address and its descriptions'.
    ///
    /// # Safety
    /// An open list; the pages and `table` stay alive until the list has run (the ring is reused
    /// [`RING`] builds later).
    unsafe fn record_with(&mut self, list4: &ID3D12GraphicsCommandList4, pages: &[u64], first: u32, count: u32, table: u64, entries: u32) -> (u64, u64) {
        let slot = &self.ring[self.next];
        self.next = (self.next + 1) % RING;
        // SAFETY: as the caller promises.
        unsafe {
            let (descs_at, tlas_at, scratch_at) = (slot.descs.GetGPUVirtualAddress(), slot.tlas.GetGPUVirtualAddress(), slot.scratch.GetGPUVirtualAddress());
            list4.ResourceBarrier(&[transition(&slot.descs, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            list4.SetComputeRootSignature(&self.root);
            list4.SetPipelineState(&self.pso);
            for k in 0..PAGES {
                list4.SetComputeRootUnorderedAccessView(k as u32, pages.get(k).or(pages.first()).copied().unwrap_or(descs_at));
            }
            list4.SetComputeRootShaderResourceView(PAGES as u32, table);
            list4.SetComputeRootUnorderedAccessView(PAGES as u32 + 1, descs_at);
            list4.SetComputeRoot32BitConstants(PAGES as u32 + 2, 3, [count, first, entries].as_ptr().cast(), 0);
            list4.Dispatch(count.div_ceil(64), 1, 1);
            list4.ResourceBarrier(&[transition(&slot.descs, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
            let build = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: tlas_at,
                Inputs: inputs(descs_at, count),
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: scratch_at,
            };
            list4.BuildRaytracingAccelerationStructure(&build, None);
            list4.ResourceBarrier(&[uav(&slot.tlas)]);
            (tlas_at, descs_at)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_sorts_each_instance_by_what_the_table_has_of_its_bottom_level() {
        let keys = [0x100_0000u64, 0x200_0000];
        let desc = |mask: u32, bottom: u64| {
            let mut d = [0u64; 8];
            d[6] = u64::from(mask << 24 | 5);
            d[7] = bottom;
            d
        };
        assert_eq!(classify(&desc(0xFF, 0x200_0000), &keys), (false, false, true, false));
        assert_eq!(classify(&desc(0xFF, 0x300_0000), &keys), (false, false, false, true));
        assert_eq!(classify(&desc(0xFF, 0), &keys), (false, true, false, false));
        assert_eq!(classify(&desc(0, 0x100_0000), &keys), (true, false, false, false));
    }

    #[test]
    fn a_frame_keeps_its_two_biggest_top_levels_biggest_first() {
        let mut p = (0, [(0, 0, 0); 3]);
        pair_with(&mut p, 1, 0xA00, 0x1, 1246);
        pair_with(&mut p, 1, 0xB00, 0x2, 3542);
        assert_eq!(p.1, [(0xB00, 0x2, 3542), (0xA00, 0x1, 1246), (0, 0, 0)]);
        // A rebuild of one keeps its place; a smaller third takes the third slot, a fourth smaller
        // still is left out.
        pair_with(&mut p, 1, 0xA00, 0x3, 1250);
        pair_with(&mut p, 1, 0xC00, 0x4, 60);
        pair_with(&mut p, 1, 0xD00, 0x6, 20);
        assert_eq!(p.1, [(0xB00, 0x2, 3542), (0xA00, 0x3, 1250), (0xC00, 0x4, 60)]);
        // The next frame starts again.
        pair_with(&mut p, 2, 0xB00, 0x5, 3500);
        assert_eq!(p, (2, [(0xB00, 0x5, 3500), (0, 0, 0), (0, 0, 0)]));
    }

    #[test]
    fn the_kernel_compiles() {
        let Some(host) = crate::host::host() else { return };
        let Ok(device) = host.device.cast::<ID3D12Device5>() else { return };
        match Frame::new(&device) {
            Ok(_) => {}
            Err(e) if e.contains("dxcompiler") => {}
            Err(e) => panic!("{e}"),
        }
    }

    /// Two title descriptions: one over a bottom level the table names (moved 2 in x), one
    /// over a title address it does not (moved 5 in x: inactive). Rays through the shadow
    /// kernel against the host's top level of them hit only the first.
    #[test]
    fn the_pass_turns_title_descriptions_into_the_hosts_top_level() {
        use crate::dxr_build::{buffer, build_blas, upload};
        use crate::dxr_trace::{Ray, Shadows};
        let Some(host) = crate::host::host() else { return };
        let Ok(device) = host.device.cast::<ID3D12Device5>() else { return };
        let (Ok(mut frame), Ok(shadows)) = (Frame::new(&device), Shadows::new(&device)) else {
            eprintln!("dxr_frame: skipped (no tier 1.1 or no dxcompiler.dll)");
            return;
        };
        let square = [[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], [[1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]]];
        let (known, unknown) = (0x0ab_cd00_0100u64, 0x0ab_cd00_0200u64);
        let desc = |x: f32, bottom: u64| -> [u32; 16] {
            let f = |v: f32| v.to_bits();
            [f(1.0), 0, 0, f(x), 0, f(1.0), 0, 0, 0, 0, f(1.0), 0, 0xFF00_0007, 0, bottom as u32, (bottom >> 32) as u32]
        };
        // The two either side of a page's end (64 bytes before 64 KiB, and at it), read
        // through two page views as the host copies give them.
        let mut words = vec![0u32; 2 * 65536 / 4];
        words[(65536 - 64) / 4..65536 / 4].copy_from_slice(&desc(2.0, known));
        words[65536 / 4..(65536 + 64) / 4].copy_from_slice(&desc(5.0, unknown));
        let ray = |x: f32| Ray { origin: [x, 0.25, 1.0], tmin: 0.0, direction: [0.0, 0.0, -1.0], tmax: 10.0 };
        let rays = [ray(2.25), ray(5.25), ray(0.25)];
        // SAFETY: a list, a queue and buffers of the test's own; waited on before anything is dropped or read.
        let hits: Vec<u32> = unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList4 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let (blas, _b) = build_blas(&device, &list, &square).unwrap().unwrap();
            let table_words = [known as u32, (known >> 32) as u32, blas.address as u32, (blas.address >> 32) as u32, 0, 0, 0, 0];
            let table = upload(&device, &table_words).unwrap();
            // The title's descriptions in a buffer the kernel reads as the host copy's one page.
            let staging = upload(&device, &words).unwrap();
            let title = buffer(&device, D3D12_HEAP_TYPE_DEFAULT, 2 * 65536, D3D12_RESOURCE_STATE_COPY_DEST).unwrap();
            list.CopyResource(&title, &staging);
            list.ResourceBarrier(&[transition(&title, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            list.ResourceBarrier(&[uav(&blas.result)]);
            let at = title.GetGPUVirtualAddress();
            let (tlas, _) = frame.record_with(&list, &[at, at + 65536], 65536 - 64, 2, table.GetGPUVirtualAddress(), 1);
            let check = shadows.check(&device, &list, tlas, &rays).unwrap();
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            device.GetDeviceRemovedReason().unwrap();
            check.read().unwrap()
        };
        assert_eq!(hits, [1, 0, 0]);
    }
}
