//! (#127, `VICTORY_DXR_SPLICE`) Each title instance's leaf node in the title's own top level, for
//! spliced walks that feed the title's own code a hit (its candidate code reads the instance's
//! node: contribution and flags at +52, bottom level at +60, index at +112).
//!
//! The title builds its top level each frame from that frame's descriptions and splits big
//! instances into several leaves (its SplitInstances step: ComputeInstanceBounds' dword 7 is the
//! leaf budget, above the instance count), each 128 bytes with the instance's index at +112 (runs
//! D24/D25). The host's top level keeps the title's instance index ([`crate::dxr_frame`]), so a
//! map from index to one of its leaves names the node the title's code would have found.
//!
//! Before a spliced program's first dispatch of a frame (the title's top level built by then),
//! a kernel of ours reads the leaves of each top level recorded that frame and writes, per index,
//! its leaf's node pointer (a slot past the instance count only where its +52 is the frame's
//! description's: the rest there are an older frame's leftovers) (as the title's walk holds it: ((leaf - base) >> 6) << 3 | 6, the
//! instance kind) into a map for that top level; and, to check the reading, counts leaves, those
//! with an index below the instance count, and of those the ones whose +52 is that frame's
//! description's dword 13.

use std::sync::Mutex;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// Root: u0-u15 the leaves page by page (each 64 KiB page's start in the host copy holding it),
/// t0 the host's copy of the frame's descriptions (dword 13 the title's), u16 the map, u17 the
/// counts, u18 the roots table, b0 (leaves, byte of the first in the first page, instances, the
/// first leaf's place from the base in 64-byte units, the frame).
const SOURCE: &str = r#"
#define RS "UAV(u0), UAV(u1), UAV(u2), UAV(u3), UAV(u4), UAV(u5), UAV(u6), UAV(u7), UAV(u8), UAV(u9), UAV(u10), UAV(u11), UAV(u12), UAV(u13), UAV(u14), UAV(u15), SRV(t0), UAV(u16), UAV(u17), UAV(u18), RootConstants(num32BitConstants=5, b0)"
RWByteAddressBuffer q0 : register(u0);
RWByteAddressBuffer q1 : register(u1);
RWByteAddressBuffer q2 : register(u2);
RWByteAddressBuffer q3 : register(u3);
RWByteAddressBuffer q4 : register(u4);
RWByteAddressBuffer q5 : register(u5);
RWByteAddressBuffer q6 : register(u6);
RWByteAddressBuffer q7 : register(u7);
RWByteAddressBuffer q8 : register(u8);
RWByteAddressBuffer q9 : register(u9);
RWByteAddressBuffer q10 : register(u10);
RWByteAddressBuffer q11 : register(u11);
RWByteAddressBuffer q12 : register(u12);
RWByteAddressBuffer q13 : register(u13);
RWByteAddressBuffer q14 : register(u14);
RWByteAddressBuffer q15 : register(u15);
ByteAddressBuffer descs : register(t0);
RWByteAddressBuffer map : register(u16);
RWByteAddressBuffer counts : register(u17);
// (Coverage) Bottom levels the host has none for and their roots: (+60, +56's low 30 bits, the
// frame), 16 bytes a slot, the slot by a hash of +60 (a later leaf's overwrites: read whole).
RWByteAddressBuffer roots : register(u18);
cbuffer C : register(b0) { uint leaves; uint first; uint instances; uint place; uint frame; };
// The dword at byte `at` of the leaves: page at >> 16 (each page's own view).
uint leaf(uint at) {
    uint o = at & 0xFFFF;
    switch (at >> 16) {
        case 0: return q0.Load(o);
        case 1: return q1.Load(o);
        case 2: return q2.Load(o);
        case 3: return q3.Load(o);
        case 4: return q4.Load(o);
        case 5: return q5.Load(o);
        case 6: return q6.Load(o);
        case 7: return q7.Load(o);
        case 8: return q8.Load(o);
        case 9: return q9.Load(o);
        case 10: return q10.Load(o);
        case 11: return q11.Load(o);
        case 12: return q12.Load(o);
        case 13: return q13.Load(o);
        case 14: return q14.Load(o);
        default: return q15.Load(o);
    }
}
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint i : SV_DispatchThreadID) {
    if (i >= leaves) return;
    // A leaf is 128 bytes on 128: never across a page.
    uint at = first + i * 128;
    uint index = leaf(at + 112);
    uint flags = leaf(at + 52);
    uint ignored;
    counts.InterlockedAdd(0, 1, ignored);
    if (index >= instances) return;
    counts.InterlockedAdd(4, 1, ignored);
    bool same = descs.Load(index * 64 + 52) == flags;
    // Slots before the instance count are this frame's leaves (run D44: 98.8% match); past it
    // only split copies are, among an older frame's leftovers (25% match): those mapped only
    // when their contribution and flags are the frame's description's.
    if (i < instances || same) map.Store(index * 4, ((place + i * 2) << 3) | 6);
    if (same) counts.InterlockedAdd(8, 1, ignored);
    // Slots past the instance count (split leaves, or an older frame's leftovers past the
    // leaves this frame used): indexed, and of them matched.
    if (i >= instances) {
        counts.InterlockedAdd(12, 1, ignored);
        if (same) counts.InterlockedAdd(16, 1, ignored);
    } else {
        // Coverage: of this frame's leaves, those whose description the host has no bottom
        // level for (its dwords 14-15 zero), and of them those the title's own walk skips (no
        // root: +56's low 30 bits all ones).
        uint2 host = descs.Load2(index * 64 + 56);
        if ((host.x | host.y) == 0) {
            counts.InterlockedAdd(20, 1, ignored);
            uint root = leaf(at + 56) & 0x3FFFFFFFu;
            if (root == 0x3FFFFFFFu) {
                counts.InterlockedAdd(24, 1, ignored);
            } else {
                uint blas = leaf(at + 60);
                roots.Store4(((blas * 2654435761u) >> 20) * 16, uint4(blas, root, frame, 0));
            }
        }
    }
}
"#;

/// Leaf pages the kernel reads (16 of 64 KiB: 8192 leaves).
const PAGES: usize = 16;
/// Instances a map holds ([`crate::dxr_frame`]'s most).
const MOST: u32 = 1 << 14;
/// Slots of the roots table (12 bits of hash), 16 bytes each.
const ROOT_SLOTS: u64 = 1 << 12;

/// A top level recorded this frame, waiting for its map.
#[derive(Clone, Copy)]
struct Top {
    base: u64,
    leaves: u64,
    budget: u32,
    /// The host's copy of the frame's descriptions (their dword 13 the title's).
    descs: u64,
    count: u32,
    frame: u64,
}

struct Kernel {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    /// One map per top level of the frame's pair ([`crate::dxr_frame::pair`]: the biggest, the
    /// second).
    maps: [ID3D12Resource; 2],
    counts: ID3D12Resource,
    back: ID3D12Resource,
    /// The roots table and its copy back.
    roots: ID3D12Resource,
    roots_back: ID3D12Resource,
}

static WAITING: Mutex<Vec<Top>> = Mutex::new(Vec::new());

/// Since the start: top levels noted, records asked, of them with nothing waiting this frame;
/// top levels not of the frame's pair, whose leaves have no host copy in one run of pages, and
/// mapped.
static WHY: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// See [`WHY`].
pub(crate) fn why() -> [u64; 6] {
    WHY.each_ref().map(|c| c.load(std::sync::atomic::Ordering::Relaxed))
}

fn tally(k: usize) {
    WHY[k].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}
static KERNEL: Mutex<Option<Result<Kernel, String>>> = Mutex::new(None);

/// (#127) The host built a top level of the title's at `base` this frame: its leaves start at
/// `leaves` (ComputeInstanceBounds' view 0), at most `budget` of them, over `count` instances
/// whose host copy is at `descs`.
pub(crate) fn noted(base: u64, leaves: u64, budget: u32, descs: u64, count: u32) {
    if leaves <= base || !(leaves - base).is_multiple_of(64) {
        return;
    }
    tally(0);
    let mut w = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    let frame = crate::frame::current();
    w.retain(|t| t.frame == frame && t.base != base);
    w.push(Top { base, leaves, budget, descs, count, frame });
}

/// Before a spliced program's dispatch: the maps of this frame's top levels not mapped yet,
/// recorded in `list`. Whether it recorded anything (the caller then sets its own root
/// signature and pipeline again).
pub(crate) fn record(list: &ID3D12GraphicsCommandList) -> bool {
    tally(1);
    let frame = crate::frame::current();
    let tops: Vec<Top> = {
        let mut w = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        let tops = w.iter().copied().filter(|t| t.frame == frame).collect();
        w.clear();
        tops
    };
    if tops.is_empty() {
        tally(2);
        return false;
    }
    let ((a, _), (b, _)) = crate::dxr_frame::pair();
    let mut kernel = KERNEL.lock().unwrap_or_else(|e| e.into_inner());
    if kernel.is_none() {
        let made = crate::host::host()
            .and_then(|h| h.device.cast::<ID3D12Device5>().ok())
            .ok_or_else(|| "no ID3D12Device5".to_owned())
            .and_then(|d| Kernel::new(&d));
        if let Err(e) = &made {
            tracing::warn!("dxr: the leaf map cannot be made: {e} (VICTORY_DXR_SPLICE=1)");
        }
        *kernel = Some(made);
    }
    let Some(Ok(k)) = kernel.as_ref() else { return false };
    let mut recorded = false;
    for t in tops {
        let which = match t.base {
            x if x == a => 0,
            x if x == b && b != 0 => 1,
            _ => {
                tally(3);
                continue;
            }
        };
        let budget = t.budget.min(PAGES as u32 * 512 - 1).max(t.count.min(MOST));
        let Some((pages, first)) = crate::memory::pages_at(t.leaves, u64::from(budget) * 128, PAGES) else {
            tally(4);
            continue;
        };
        let (Ok(first), Ok(place)) = (u32::try_from(first), u32::try_from((t.leaves - t.base) / 64)) else { continue };
        // SAFETY: an open list; the pages, the host's descriptions (a ring slot, reused builds
        // later) and our buffers outlive it.
        // (The frame's low 32 bits: the roots' stamp.)
        unsafe { k.record_with(list, which, &pages, [budget, first, t.count.min(MOST), place, frame as u32], t.descs) };
        recorded = true;
        tally(5);
    }
    recorded
}

/// (#127) Since the start: leaves read, those with an index below the instance count, of those
/// the ones whose contribution and flags (+52) are that frame's description's dword 13, and of
/// the indexed ones in slots past the instance count, how many and how many matched; of the
/// indexed ones before it, those whose description has no host bottom level, and of those the
/// ones with no root (+56: the title's own walk skips them) (a copy of the counts some frames old).
pub(crate) fn counts() -> [u32; 7] {
    let kernel = KERNEL.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Ok(k)) = kernel.as_ref() else { return [0; 7] };
    let mut data = std::ptr::null_mut();
    let range = D3D12_RANGE { Begin: 0, End: 28 };
    // SAFETY: a read-back buffer of 32 bytes; a copy in flight leaves older counts.
    unsafe {
        if k.back.Map(0, Some(&range), Some(&mut data)).is_err() {
            return [0; 7];
        }
        let c = std::slice::from_raw_parts(data.cast::<u32>(), 7);
        let out = [c[0], c[1], c[2], c[3], c[4], c[5], c[6]];
        k.back.Unmap(0, None);
        out
    }
}

/// (#127, coverage) Bottom levels whose leaves name a root while the host has no bottom level for
/// them: (address, root), from the roots table's copy back, stamped within `fresh` frames of
/// `now` (older slots may be memory used again since).
pub(crate) fn roots(now: u64, fresh: u64) -> Vec<(u64, u32)> {
    let kernel = KERNEL.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Ok(k)) = kernel.as_ref() else { return Vec::new() };
    let mut data = std::ptr::null_mut();
    let n = (ROOT_SLOTS * 16) as usize;
    let range = D3D12_RANGE { Begin: 0, End: n };
    let mut out = Vec::new();
    // SAFETY: a read-back buffer of ROOT_SLOTS * 16 bytes; a copy in flight leaves older slots.
    unsafe {
        if k.roots_back.Map(0, Some(&range), Some(&mut data)).is_err() {
            return out;
        }
        let w = std::slice::from_raw_parts(data.cast::<u32>(), n / 4);
        for s in w.chunks_exact(4) {
            let (blas, root, stamp) = (s[0], s[1], s[2]);
            if blas != 0 && root != 0x3FFF_FFFF && (now as u32).wrapping_sub(stamp) <= fresh as u32 {
                out.push((u64::from(blas) << 8, root));
            }
        }
        k.roots_back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
    }
    out
}

/// (#127) The map of the frame's biggest top level (`second`: its second's), for a spliced walk
/// that names the title's instance node: a buffer of [`MOST`] node pointers by instance index
/// (0 before it is made).
pub(crate) fn map_at(second: bool) -> u64 {
    let kernel = KERNEL.lock().unwrap_or_else(|e| e.into_inner());
    match kernel.as_ref() {
        // SAFETY: a live buffer.
        Some(Ok(k)) => unsafe { k.maps[usize::from(second)].GetGPUVirtualAddress() },
        _ => 0,
    }
}

impl Kernel {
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
        use crate::dxr_build::buffer;
        let e = |e: windows::core::Error| format!("buffers: {e}");
        let map = || buffer(device, D3D12_HEAP_TYPE_DEFAULT, u64::from(MOST) * 4, D3D12_RESOURCE_STATE_UNORDERED_ACCESS).map_err(e);
        Ok(Self {
            root,
            pso,
            maps: [map()?, map()?],
            counts: buffer(device, D3D12_HEAP_TYPE_DEFAULT, 32, D3D12_RESOURCE_STATE_UNORDERED_ACCESS).map_err(e)?,
            back: buffer(device, D3D12_HEAP_TYPE_READBACK, 32, D3D12_RESOURCE_STATE_COPY_DEST).map_err(e)?,
            roots: buffer(device, D3D12_HEAP_TYPE_DEFAULT, ROOT_SLOTS * 16, D3D12_RESOURCE_STATE_UNORDERED_ACCESS).map_err(e)?,
            roots_back: buffer(device, D3D12_HEAP_TYPE_READBACK, ROOT_SLOTS * 16, D3D12_RESOURCE_STATE_COPY_DEST).map_err(e)?,
        })
    }

    /// Records the kernel over the leaves in `pages` (constants: leaves, first byte, instances,
    /// first leaf's place, frame) into map `which`, then the counts' and roots' copies back.
    ///
    /// # Safety
    /// An open list; the pages, `descs` and our buffers stay alive until the list has run.
    unsafe fn record_with(&self, list: &ID3D12GraphicsCommandList, which: usize, pages: &[u64], constants: [u32; 5], descs: u64) {
        // SAFETY: as the caller promises.
        unsafe {
            let map = &self.maps[which];
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            for k in 0..PAGES {
                list.SetComputeRootUnorderedAccessView(k as u32, pages.get(k).or(pages.first()).copied().unwrap_or(0));
            }
            list.SetComputeRootShaderResourceView(PAGES as u32, descs);
            list.SetComputeRootUnorderedAccessView(PAGES as u32 + 1, map.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(PAGES as u32 + 2, self.counts.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(PAGES as u32 + 3, self.roots.GetGPUVirtualAddress());
            list.SetComputeRoot32BitConstants(PAGES as u32 + 4, 5, constants.as_ptr().cast(), 0);
            list.Dispatch(constants[0].div_ceil(64), 1, 1);
            list.ResourceBarrier(&[uav(map), uav(&self.counts), uav(&self.roots)]);
            list.ResourceBarrier(&[
                transition(&self.counts, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
                transition(&self.roots, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            ]);
            list.CopyBufferRegion(&self.back, 0, &self.counts, 0, 32);
            list.CopyBufferRegion(&self.roots_back, 0, &self.roots, 0, ROOT_SLOTS * 16);
            list.ResourceBarrier(&[
                transition(&self.counts, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&self.roots, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
        }
    }
}

fn uav(r: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        // SAFETY: a borrowed pointer for the call (no reference taken).
        Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: unsafe { std::mem::transmute_copy(r) } }) },
    }
}

fn transition(r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer for the call (no reference taken).
                pResource: unsafe { std::mem::transmute_copy(r) },
                StateBefore: before,
                StateAfter: after,
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            }),
        },
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_kernel_compiles() {
        let bytes = crate::dxr_trace::compile(super::SOURCE, windows::core::w!("cs_6_5"));
        assert!(bytes.is_ok(), "{:?}", bytes.err());
    }
}
