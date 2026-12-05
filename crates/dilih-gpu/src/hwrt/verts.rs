//! (`DILIH_HW_RT_REAL_VERTS=1`, off by default until the owner has seen it) The host half of
//! the lifted hits' real vertices: the vertex store, each bottom level's geometry table in it,
//! the top levels' instance records, and their bindings.
//!
//! The lifted ray queries of `CS_RaytraceVBuffer_*` read the three vertices of the triangle a
//! ray hit; without this they get a stand-in facing back along the ray (every hit flat, facing
//! the camera: blocky window reflections, smeared characters). With it the shader
//! (`dilih-shader` `lift.rs`, `real_tri_vertex`) reads them here, by instance, geometry and
//! primitive index:
//! - the store, root SRV `t242` ([`dilih_shader::emit::SLOT_HW_RT_VERTS`]): one buffer of
//!   [`store_bytes`] made once (`DILIH_HW_RT_REAL_VERTS_MB`, 256 by default), cut into pieces
//!   of 16 bytes' multiples; offset 0 is never handed out (it means "none");
//! - a bottom level's table: a 16-byte header (its geometries), then 16 bytes a geometry (the
//!   offsets from the table of its positions and indices, its triangles, its vertices:
//!   [`header`]); positions are float3 in object space with the geometry's transform applied,
//!   indices three 32-bit ones a triangle (none: triangle `p` is vertices `3p..3p+2`);
//! - a top level's records, root SRV `t218 + k` with its structure at `t230 + k`: the
//!   instances it holds, the store's bytes, then per instance index its bottom level's table
//!   (0: none). The instance remap writes them with the instances (`REMAP_HLSL`, `REAL_VERTS`).
//!
//! The build inputs are reused: the copies a build makes of the title's positions (`copy_vb`)
//! and indices (`clamp_ib`) are written into the store, and the build reads them there, so a
//! rebuild of a skinned mesh costs no copy more than before. What the build reads from upload
//! memory (positions decoded on the CPU, meshlet indices) is copied in once its stage is on the
//! card ([`gather`]); indices only when their piece is new or the build is not an update, a
//! transform applied in place. Pieces of a bottom level built again with the same counts are
//! written in place; its table stays the same (the remap table is not made again).
//!
//! A geometry without float3 positions (packed formats, boxes) gets no entry (its hits keep
//! the stand-in), nor does anything past the store's room (counted `full`).
//!
//! Lifetimes: a piece is held by the tables naming it, a table by its bottom level, the views
//! top levels are filled from and the top levels in flight (all retired past the card), and
//! by every list that writes it until that list has run.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, s};

use super::{AsKind, HostAs, HwRtManager, SANITIZE_MOST, Work, create_default_buffer, manager};
use crate::host::HostList;

/// `DILIH_HW_RT_REAL_VERTS=1`: the shader's switch (it must match the translation). Not with
/// `DILIH_HW_RT_POSITION_FETCH` holding: hits read the structure itself (`posfetch.rs`).
pub(super) fn on() -> bool {
    dilih_shader::emit::hw_rt_real_verts() && !dilih_shader::emit::hw_rt_position_fetch()
}

/// The store's bytes: `DILIH_HW_RT_REAL_VERTS_MB` (16 to 2048), 256 MiB by default.
fn store_bytes() -> u32 {
    let mb = std::env::var("DILIH_HW_RT_REAL_VERTS_MB").ok().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(256);
    mb.clamp(16, 2048) << 20
}

/// What the store hands out in; offsets below [`FIRST`] are never handed out.
const UNIT: u32 = 16;
/// The first offset handed out: 0 means "none", and the shader wants a store of 256 bytes.
const FIRST: u32 = 256;

/// First fit over the free runs, joined again as they are given back.
/// shortcut: first fit walks the free runs (thousands at most); a size index if it shows up in the prep time.
struct Alloc {
    /// Free runs: start, bytes.
    free: BTreeMap<u32, u32>,
    used: u64,
}

impl Alloc {
    fn new(bytes: u32) -> Self {
        let mut free = BTreeMap::new();
        if bytes > FIRST {
            free.insert(FIRST, bytes - FIRST);
        }
        Alloc { free, used: 0 }
    }

    fn take(&mut self, bytes: u32) -> Option<u32> {
        let len = bytes.max(UNIT).checked_next_multiple_of(UNIT)?;
        let (&at, &run) = self.free.iter().find(|&(_, &run)| run >= len)?;
        self.free.remove(&at);
        if run > len {
            self.free.insert(at + len, run - len);
        }
        self.used += u64::from(len);
        Some(at)
    }

    fn give(&mut self, at: u32, bytes: u32) {
        let size = bytes.max(UNIT).next_multiple_of(UNIT);
        self.used -= u64::from(size);
        let (mut start, mut len) = (at, size);
        if let Some((&before, &run)) = self.free.range(..at).next_back()
            && before + run == at
        {
            self.free.remove(&before);
            start = before;
            len += run;
        }
        if let Some(run) = self.free.remove(&(at + size)) {
            len += run;
        }
        self.free.insert(start, len);
    }
}

struct Store {
    buffer: ID3D12Resource,
    va: u64,
    bytes: u32,
    alloc: Mutex<Alloc>,
}

// SAFETY: D3D12 resources are free-threaded; the rest is under its lock.
unsafe impl Send for Store {}
// SAFETY: as above.
unsafe impl Sync for Store {}

static STORE: OnceLock<Option<Store>> = OnceLock::new();

/// The store, made at its first use.
fn store() -> Option<&'static Store> {
    STORE
        .get_or_init(|| {
            let mgr = manager()?;
            let bytes = store_bytes();
            let buffer = create_default_buffer(
                &mgr.device,
                u64::from(bytes),
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )
            .inspect_err(|e| tracing::warn!(error = %e, "native RT real verts: the vertex store was not made; hits keep the stand-in"))
            .ok()?;
            // SAFETY: a live buffer.
            let va = unsafe { buffer.GetGPUVirtualAddress() };
            tracing::info!(mb = bytes >> 20, "native RT real verts: vertex store made (DILIH_HW_RT_REAL_VERTS=1)");
            Some(Store { buffer, va, bytes, alloc: Mutex::new(Alloc::new(bytes)) })
        })
        .as_ref()
}

/// A run of the store, given back when its last holder lets go.
pub(super) struct Piece {
    at: u32,
    len: u32,
}

impl Piece {
    fn new(bytes: u64) -> Option<Arc<Piece>> {
        let s = store()?;
        let len = u32::try_from(bytes).ok()?;
        let at = s.alloc.lock().unwrap_or_else(|e| e.into_inner()).take(len);
        if at.is_none() {
            FIGURES[2].fetch_add(1, Relaxed);
        }
        Some(Arc::new(Piece { at: at?, len }))
    }

    fn va(&self) -> u64 {
        store().map_or(0, |s| s.va + u64::from(self.at))
    }
}

impl Drop for Piece {
    fn drop(&mut self) {
        if let Some(s) = STORE.get().and_then(Option::as_ref) {
            s.alloc.lock().unwrap_or_else(|e| e.into_inner()).give(self.at, self.len);
        }
    }
}

/// One geometry's pieces and counts.
#[derive(Clone, Default)]
struct Geo {
    positions: Option<Arc<Piece>>,
    indices: Option<Arc<Piece>>,
    tris: u32,
    verts: u32,
    /// The title's index buffer its indices came from (0: none).
    topology: u64,
}

/// A bottom level's table in the store.
pub(super) struct Table {
    header: Arc<Piece>,
    geos: Vec<Geo>,
}

impl Table {
    /// Its offset in the store: what its instances' records name.
    pub(super) fn at(&self) -> u32 {
        self.header.at
    }
}

/// Whether two views name the same table.
pub(super) fn same(a: &Option<Arc<Table>>, b: &Option<Arc<Table>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

/// A geometry's entry as the shader reads it: offsets in the store (0: none).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Entry {
    positions: u32,
    indices: u32,
    tris: u32,
    verts: u32,
}

/// A table's words for its header at `table`: its geometries, then per geometry its positions'
/// and indices' offsets from the table (wrapping: the shader adds them back in 32 bits), its
/// triangles and vertices; an entry of 0 triangles is all zeros.
fn header(table: u32, entries: &[Entry]) -> Vec<u32> {
    let mut words = vec![entries.len() as u32, 0, 0, 0];
    for e in entries {
        if e.tris == 0 || e.positions == 0 {
            words.extend([0; 4]);
            continue;
        }
        let indices = if e.indices == 0 { 0 } else { e.indices.wrapping_sub(table) };
        words.extend([e.positions.wrapping_sub(table), indices, e.tris, e.verts]);
    }
    words
}

/// What one build of a bottom level puts in the store, as its geometries are prepared.
pub(super) struct Pending {
    prev: Option<Arc<Table>>,
    geos: Vec<Geo>,
    was_update_req: bool,
}

impl Pending {
    /// For a build of the bottom level at console `dest_va`; `None` with the switch off.
    pub(super) fn begin(mgr: &HwRtManager, dest_va: u64, was_update_req: bool, geometries: usize) -> Option<Pending> {
        if !on() {
            return None;
        }
        store()?;
        // Its pieces are written again in place only while no other address names its structure
        // (a copy shares it: `execute_copy`), as `alloc_or_reuse_as` reuses a structure.
        let prev = mgr
            .as_map
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&dest_va)
            .filter(|a| Arc::strong_count(a) == 1)
            .and_then(|a| a.verts.lock().unwrap_or_else(|e| e.into_inner()).clone());
        Some(Pending { prev, geos: vec![Geo::default(); geometries], was_update_req })
    }

    fn prev_geo(&self, gi: usize) -> Option<&Geo> {
        self.prev.as_ref()?.geos.get(gi)
    }

    /// The piece of `bytes` for geometry `gi` (`indices`: its indices, else its positions): its
    /// last build's when the same size, else a new one; held by `list`, the store readable by the
    /// builds ([`Work::touched`]).
    fn piece(&mut self, list: &HostList, work: Option<&mut Work>, gi: usize, bytes: u64, indices: bool) -> Option<(Arc<Piece>, bool)> {
        let s = store()?;
        let of = |g: &Geo| if indices { g.indices.clone() } else { g.positions.clone() };
        let sized = |p: &Arc<Piece>| u64::from(p.len) == bytes;
        // This build's own (the build's copy went there), else its last build's.
        if let Some(p) = self.geos.get(gi).and_then(of).filter(sized) {
            return Some((p, false));
        }
        let (piece, fresh) = match self.prev_geo(gi).and_then(of).filter(sized) {
            Some(p) => (p, false),
            None => (Piece::new(bytes)?, true),
        };
        list.hold(Box::new(piece.clone()));
        list.keep(&s.buffer);
        if let Some(work) = work
            && !work.touched.iter().any(|b| b.as_raw() == s.buffer.as_raw())
        {
            work.touched.push(s.buffer.clone());
        }
        let g = self.geos.get_mut(gi)?;
        if indices {
            g.indices = Some(piece.clone());
        } else {
            g.positions = Some(piece.clone());
        }
        Some((piece, fresh))
    }

    /// (`prepare_triangles`) Where `copy_vb` writes geometry `gi`'s `verts` positions: its piece.
    pub(super) fn positions(&mut self, list: &HostList, work: &mut Work, gi: usize, verts: u32) -> Option<u64> {
        self.piece(list, Some(work), gi, u64::from(verts) * 12, false).map(|(p, _)| p.va())
    }

    /// (`prepare_triangles`) Where `clamp_ib` writes geometry `gi`'s `tris` triangles: its piece.
    pub(super) fn indices(&mut self, list: &HostList, work: &mut Work, gi: usize, tris: u32) -> Option<u64> {
        self.piece(list, Some(work), gi, u64::from(tris) * 12, true).map(|(p, _)| p.va())
    }

    /// Geometry `gi` was given inactive: no entry.
    pub(super) fn forget(&mut self, gi: usize) {
        if let Some(g) = self.geos.get_mut(gi) {
            *g = Geo::default();
        }
    }
}

/// The store's figures: 0 tables made, 1 kept from the last build, 2 pieces past its room,
/// 3 geometries without float3 positions, 4 copies made here (positions, indices, transforms).
static FIGURES: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// For the 5 s line of top level builds.
pub(super) fn line() -> String {
    if !on() {
        return "off".into();
    }
    let Some(s) = STORE.get().and_then(Option::as_ref) else { return "no store".into() };
    let used = s.alloc.lock().unwrap_or_else(|e| e.into_inner()).used;
    let f = |i: usize| FIGURES[i].load(Relaxed);
    format!(
        "store {} of {} MB, tables made {} kept {}, full {}, packed {}, copies {}",
        used >> 20,
        s.bytes >> 20,
        f(0),
        f(1),
        f(2),
        f(3),
        f(4)
    )
}

const GATHER_HLSL: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), SRV(t0), SRV(t1), UAV(u0)"

cbuffer Params : register(b0) {
    uint count;     // vertices (positions, moved) or words (words)
    uint src_bias;
    uint tx_bias;
    uint has_tx;
};
ByteAddressBuffer g_src : register(t0);
ByteAddressBuffer g_tx : register(t1);
RWByteAddressBuffer g_dst : register(u0);

float3 placed(float3 p) {
    if (has_tx == 0) {
        return p;
    }
    float4 r0 = asfloat(g_tx.Load4(tx_bias));
    float4 r1 = asfloat(g_tx.Load4(tx_bias + 16));
    float4 r2 = asfloat(g_tx.Load4(tx_bias + 32));
    return float3(dot(r0.xyz, p) + r0.w, dot(r1.xyz, p) + r1.w, dot(r2.xyz, p) + r2.w);
}

// Float3 positions (12 bytes each) from t0 into the store, the geometry's transform applied.
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void positions(uint3 tid : SV_DispatchThreadID) {
    uint v = tid.x;
    if (v >= count) {
        return;
    }
    float3 p = asfloat(g_src.Load3(src_bias + v * 12));
    g_dst.Store3(v * 12, asuint(placed(p)));
}

// The transform applied in place, to positions the build's copy wrote into the store.
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void moved(uint3 tid : SV_DispatchThreadID) {
    uint v = tid.x;
    if (v >= count) {
        return;
    }
    float3 p = asfloat(g_dst.Load3(v * 12));
    g_dst.Store3(v * 12, asuint(placed(p)));
}

// Words into the store: pairs (byte offset, word) from t0 (the tables' headers).
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void words(uint3 tid : SV_DispatchThreadID) {
    uint i = tid.x;
    if (i >= count) {
        return;
    }
    uint2 w = g_src.Load2(src_bias + i * 8);
    g_dst.Store(w.x, w.y);
}
"#;

struct Pipelines {
    root: ID3D12RootSignature,
    positions: ID3D12PipelineState,
    moved: ID3D12PipelineState,
    words: ID3D12PipelineState,
    /// `REMAP_HLSL` with `REAL_VERTS`: the instances and their records.
    remap_root: ID3D12RootSignature,
    remap: ID3D12PipelineState,
}

// SAFETY: D3D12 roots and PSOs are free-threaded.
unsafe impl Send for Pipelines {}
// SAFETY: as above.
unsafe impl Sync for Pipelines {}

fn compute_pso(device: &ID3D12Device, root: &ID3D12RootSignature, code: &[u8]) -> windows::core::Result<ID3D12PipelineState> {
    // SAFETY: compiled code carrying `root`'s signature; the root outlives the call.
    unsafe {
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        })
    }
}

/// The remap source with the records.
fn remap_source() -> String {
    format!("#define REAL_VERTS 1\n{}", super::REMAP_HLSL)
}

fn pipelines() -> Option<&'static Pipelines> {
    static P: OnceLock<Option<Pipelines>> = OnceLock::new();
    P.get_or_init(|| {
        let device = &manager()?.device;
        let made = || -> windows::core::Result<Pipelines> {
            let compile = |entry| crate::host::compile(GATHER_HLSL, entry, s!("cs_5_1"));
            let (p, m, w) = (compile(s!("positions"))?, compile(s!("moved"))?, compile(s!("words"))?);
            // SAFETY: compiled code carrying its root signature.
            let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &p)? };
            let remap_code = crate::host::compile(&remap_source(), s!("remap"), s!("cs_5_1"))?;
            // SAFETY: as above.
            let remap_root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &remap_code)? };
            Ok(Pipelines {
                positions: compute_pso(device, &root, &p)?,
                moved: compute_pso(device, &root, &m)?,
                words: compute_pso(device, &root, &w)?,
                remap: compute_pso(device, &remap_root, &remap_code)?,
                root,
                remap_root,
            })
        };
        made().inspect_err(|e| tracing::warn!(error = %e, "native RT real verts: pipelines not made; hits keep the stand-in")).ok()
    })
    .as_ref()
}

/// One of [`GATHER_HLSL`]'s passes: `count` threads, `src` and `tx` read (4-byte aligned card
/// addresses; `tx` 0: none), `dst` written.
fn dispatch(list4: &ID3D12GraphicsCommandList4, p: &Pipelines, pso: &ID3D12PipelineState, count: u32, src: u64, tx: u64, dst: u64) {
    FIGURES[4].fetch_add(1, Relaxed);
    let tx_or = if tx != 0 { tx } else { src };
    let params: [u32; 4] = [count, (src & 15) as u32, (tx_or & 15) as u32, u32::from(tx != 0)];
    // SAFETY: an open list; the sources are kept on it by their makers, the store by us; the
    // title's binding is set again after it (`bound`).
    unsafe {
        list4.SetComputeRootSignature(&p.root);
        list4.SetPipelineState(pso);
        list4.SetComputeRoot32BitConstants(0, 4, params.as_ptr().cast(), 0);
        list4.SetComputeRootShaderResourceView(1, src & !15);
        list4.SetComputeRootShaderResourceView(2, tx_or & !15);
        list4.SetComputeRootUnorderedAccessView(3, dst);
        list4.Dispatch(count.div_ceil(64), 1, 1);
    }
}

/// (`execute_blas_batch`, before its copies) The builds' copies write the store in place, which
/// lifted traces earlier in the list may still read: they finish first.
pub(super) fn before_batch(list4: &ID3D12GraphicsCommandList4) {
    if on() && STORE.get().is_some_and(Option::is_some) {
        // SAFETY: an open list.
        unsafe { list4.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]) };
    }
}

/// Whether the store is among a batch's pieces the builds read (`flush_blas_batch`).
pub(super) fn read_by_builds(touched: &[ID3D12Resource]) -> bool {
    STORE.get().and_then(Option::as_ref).is_some_and(|s| touched.iter().any(|b| b.as_raw() == s.buffer.as_raw()))
}

/// (`flush_blas_waves`, the builds' inputs final and their stage on the card) Each build's
/// table: what the builds did not write into the store copied in, the headers written. The
/// store is readable by the builds again after it when `store_read`. In `prepared`'s order.
pub(super) fn gather(
    mgr: &HwRtManager,
    list: &HostList,
    list4: &ID3D12GraphicsCommandList4,
    bound: &mut bool,
    store_read: bool,
    builds: Vec<(Option<Pending>, &[D3D12_RAYTRACING_GEOMETRY_DESC], &[u64])>,
) -> Vec<Option<Arc<Table>>> {
    let (Some(s), Some(p)) = (store(), pipelines()) else {
        return builds.iter().map(|_| None).collect();
    };
    let mut open = false;
    let mut opening = |list4: &ID3D12GraphicsCommandList4| {
        if !open && store_read {
            // SAFETY: an open list; the store is kept on it.
            unsafe {
                list4.ResourceBarrier(&[crate::host::transition(
                    &s.buffer,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )])
            };
        }
        open = true;
    };
    let mut words: Vec<[u32; 2]> = Vec::new();
    let mut tables = Vec::with_capacity(builds.len());
    for (pending, geoms, topology) in builds {
        let Some(mut pending) = pending else {
            tables.push(None);
            continue;
        };
        let mut entries = Vec::with_capacity(geoms.len());
        for (gi, g) in geoms.iter().enumerate() {
            let entry = one(mgr, list, list4, p, &mut pending, gi, g, topology.get(gi).copied().unwrap_or(0), &mut opening);
            if entry.is_none() {
                pending.forget(gi);
            }
            entries.push(entry.unwrap_or_default());
        }
        // The same pieces as its last build: the same table.
        if let Some(prev) = pending.prev.take()
            && prev.geos.len() == pending.geos.len()
            && prev.geos.iter().zip(&pending.geos).all(|(a, b)| {
                let same = |x: &Option<Arc<Piece>>, y: &Option<Arc<Piece>>| match (x, y) {
                    (Some(x), Some(y)) => Arc::ptr_eq(x, y),
                    (None, None) => true,
                    _ => false,
                };
                same(&a.positions, &b.positions) && same(&a.indices, &b.indices) && a.tris == b.tris && a.verts == b.verts && a.topology == b.topology
            })
        {
            FIGURES[1].fetch_add(1, Relaxed);
            tables.push(Some(prev));
            continue;
        }
        let Some(head) = Piece::new(16 + 16 * geoms.len() as u64) else {
            tables.push(None);
            continue;
        };
        list.hold(Box::new(head.clone()));
        for (k, w) in header(head.at, &entries).into_iter().enumerate() {
            words.push([head.at + 4 * k as u32, w]);
        }
        FIGURES[0].fetch_add(1, Relaxed);
        tables.push(Some(Arc::new(Table { header: head, geos: std::mem::take(&mut pending.geos) })));
    }
    if !words.is_empty() {
        let n = words.len() as u32;
        let bytes = u64::from(n) * 8;
        let filled = std::mem::take(&mut words);
        let upload = list.plane_upload(bytes, (0, 0), move |dst| {
            // SAFETY: `plane_upload` gave `bytes` writable bytes.
            unsafe { std::ptr::copy_nonoverlapping(filled.as_ptr(), dst as *mut [u32; 2], filled.len()) };
        });
        if let Some(upload) = upload
            && n <= SANITIZE_MOST
        {
            list.keep(&upload);
            opening(list4);
            // SAFETY: a live upload buffer kept on the list.
            let src = unsafe { upload.GetGPUVirtualAddress() };
            dispatch(list4, p, &p.words, n, src, 0, s.va);
        } else {
            // No header written: no table named.
            for t in &mut tables {
                if t.as_ref().is_some_and(|t| Arc::strong_count(t) == 1) {
                    *t = None;
                }
            }
        }
    }
    if open {
        *bound = true;
        let after = if store_read {
            crate::host::transition(&s.buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)
        } else {
            D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }
        };
        // SAFETY: an open list.
        unsafe { list4.ResourceBarrier(&[after]) };
    }
    tables
}

/// Geometry `gi`'s entry, its copies recorded (`opening` before the first).
#[allow(clippy::too_many_arguments)]
fn one(
    mgr: &HwRtManager,
    list: &HostList,
    list4: &ID3D12GraphicsCommandList4,
    p: &Pipelines,
    pending: &mut Pending,
    gi: usize,
    g: &D3D12_RAYTRACING_GEOMETRY_DESC,
    topology: u64,
    opening: &mut impl FnMut(&ID3D12GraphicsCommandList4),
) -> Option<Entry> {
    if g.Type != D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
        return None;
    }
    // SAFETY: `Type == TRIANGLES`.
    let t = unsafe { &g.Anonymous.Triangles };
    if t.VertexFormat != DXGI_FORMAT_R32G32B32_FLOAT || t.VertexBuffer.StrideInBytes != 12 {
        FIGURES[3].fetch_add(1, Relaxed);
        return None;
    }
    let verts = t.VertexCount;
    let indexed = t.IndexCount != 0;
    let tris = if indexed { t.IndexCount / 3 } else { verts / 3 };
    if tris == 0 || verts > SANITIZE_MOST || tris > SANITIZE_MOST {
        return None;
    }
    let (positions, _) = pending.piece(list, None, gi, u64::from(verts) * 12, false)?;
    let at = positions.va();
    if t.VertexBuffer.StartAddress != at {
        opening(list4);
        dispatch(list4, p, &p.positions, verts, t.VertexBuffer.StartAddress, t.Transform3x4, at);
    } else if t.Transform3x4 != 0 {
        opening(list4);
        dispatch(list4, p, &p.moved, verts, t.Transform3x4, t.Transform3x4, at);
    }
    let mut entry = Entry { positions: positions.at, indices: 0, tris, verts };
    if indexed {
        let same_source = pending.prev_geo(gi).is_some_and(|g| g.topology == topology && g.tris == tris);
        let (indices, fresh) = pending.piece(list, None, gi, u64::from(tris) * 12, true)?;
        let at = indices.va();
        let is32 = match t.IndexFormat {
            DXGI_FORMAT_R32_UINT => 1,
            DXGI_FORMAT_R16_UINT => 0,
            _ => return None,
        };
        if t.IndexBuffer != at && (fresh || !pending.was_update_req || !same_source) {
            opening(list4);
            FIGURES[4].fetch_add(1, Relaxed);
            mgr.sanitize(list4, &mgr.clamp_ib_pso, t.IndexBuffer, at, tris, verts, is32);
        }
        entry.indices = indices.at;
    }
    let geo = pending.geos.get_mut(gi)?;
    (geo.tris, geo.verts, geo.topology) = (tris, verts, topology);
    Some(entry)
}

/// The bottom level built from it names `table` from now on.
pub(super) fn attach(dest: &HostAs, table: Option<Arc<Table>>) {
    let old = std::mem::replace(&mut *dest.verts.lock().unwrap_or_else(|e| e.into_inner()), table);
    if let Some(old) = old {
        crate::host::retire(old);
    }
}

/// The records buffer of a top level of `instances`: kept from its last build when it holds
/// them, else a new one (the shader reads `8 + 4 * instance` bytes). With the store bytes.
/// `None` with the switch off or nothing to write them with.
pub(super) fn records_for(mgr: &HwRtManager, list: &HostList, tlas_va: u64, instances: u32) -> Option<(ID3D12Resource, u32)> {
    if !on() {
        return None;
    }
    let (s, _) = (store()?, pipelines()?);
    let need = 8 + 4 * u64::from(instances);
    let old = mgr
        .as_map
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&tlas_va)
        .filter(|e| e.kind == AsKind::Tlas)
        .and_then(|e| e.records.lock().unwrap_or_else(|e| e.into_inner()).clone());
    let holds = |b: &ID3D12Resource| {
        // SAFETY: a live buffer.
        let width = unsafe { b.GetDesc() }.Width;
        width >= need
    };
    let buffer = match old.filter(holds) {
        Some(b) => b,
        None => create_default_buffer(
            &mgr.device,
            8 + 4 * u64::from(instances.next_power_of_two().max(4096)),
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )
        .ok()?,
    };
    list.keep(&buffer);
    Some((buffer, s.bytes))
}

/// The top level built names `records` from now on.
pub(super) fn keep_records(dest: &HostAs, records: ID3D12Resource) {
    let old = dest.records.lock().unwrap_or_else(|e| e.into_inner()).replace(records);
    if let Some(old) = old {
        crate::host::retire_resource(old);
    }
}

/// The remap with records: its root and pipeline.
pub(super) fn remap_pipeline() -> Option<(&'static ID3D12RootSignature, &'static ID3D12PipelineState)> {
    pipelines().map(|p| (&p.remap_root, &p.remap))
}

/// Per remap-table slot, the table of the bottom level it names (0: none), from each named
/// key's table offset.
pub(super) fn slot_tables(entries: &[[u64; 2]], table_of: &std::collections::HashMap<u64, u32>) -> Vec<u32> {
    entries.iter().map(|e| if e[1] == 0 { 0 } else { table_of.get(&e[0]).copied().unwrap_or(0) }).collect()
}

/// A zeroed buffer: what a lifted query reads for records or a store it does not have
/// (0 instances, 0 bytes: the stand-in).
fn zeros() -> Option<&'static ID3D12Resource> {
    static Z: OnceLock<Option<ID3D12Resource>> = OnceLock::new();
    Z.get_or_init(|| {
        let mgr = manager()?;
        create_default_buffer(&mgr.device, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS).ok()
    })
    .as_ref()
}

/// (`draw.rs`) The address root SRV `slot` of a lifted program is bound at when it is one of
/// the real vertices' (a structure's records, or the store), kept on `list`; `None` when it is
/// not. `console_tlas(s)`: the console structure bound at structure slot `s`; `misses`: the
/// program's rays all miss (`crate::rtmiss`).
pub(crate) fn root_view(list: &HostList, slot: u8, misses: bool, console_tlas: impl FnOnce(u8) -> u64) -> Option<u64> {
    use dilih_shader::emit::{SLOT_HW_RT_VERTS, hw_rt_records_tlas_slot};
    let tlas_slot = hw_rt_records_tlas_slot(slot);
    if tlas_slot.is_none() && slot != SLOT_HW_RT_VERTS {
        return None;
    }
    let Some(zero) = zeros() else { return Some(0) };
    let found = if misses {
        None
    } else if let Some(t) = tlas_slot {
        let console = console_tlas(t);
        manager().and_then(|mgr| {
            let map = mgr.as_map.read().unwrap_or_else(|e| e.into_inner());
            map.get(&console).filter(|e| e.kind == AsKind::Tlas).and_then(|e| e.records.lock().unwrap_or_else(|e| e.into_inner()).clone())
        })
    } else {
        store().map(|s| s.buffer.clone())
    };
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::info!(
            slot,
            structure_slot = ?tlas_slot,
            store_slot = SLOT_HW_RT_VERTS,
            store_mb = STORE.get().and_then(Option::as_ref).map_or(0, |s| s.bytes >> 20),
            "native RT real verts: lifted hits bind their records (t218..t229, with the structure at t230..t241) and the vertex store (t242)"
        );
    });
    let buffer = found.as_ref().unwrap_or(zero);
    list.keep(buffer);
    // SAFETY: a live buffer.
    Some(unsafe { buffer.GetGPUVirtualAddress() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_store_hands_out_16_byte_runs_past_256_and_joins_them_again() {
        let mut a = Alloc::new(4096);
        let x = a.take(20).unwrap();
        assert_eq!(x, FIRST, "never offset 0: 0 means none");
        let y = a.take(16).unwrap();
        assert_eq!(y, FIRST + 32, "20 bytes take 32");
        let z = a.take(100).unwrap();
        assert_eq!(z % UNIT, 0);
        assert_eq!(a.used, 32 + 16 + 112);
        a.give(y, 16);
        assert_eq!(a.take(16), Some(y), "first fit takes the hole");
        a.give(x, 20);
        a.give(y, 16);
        a.give(z, 100);
        assert_eq!(a.used, 0);
        assert_eq!(a.free.len(), 1, "all joined again: {:?}", a.free);
        assert_eq!(a.free.get(&FIRST), Some(&(4096 - FIRST)));
        assert_eq!(a.take(4096), None, "past the room");
        assert_eq!(a.take(4096 - FIRST), Some(FIRST));
    }

    /// The shader's reads (`lift.rs` `real_tri_vertex`) over a store laid out here.
    fn hit_vertex(store: &[u8], records: &[u32], inst: u32, geom: u32, prim: u32, idx: usize) -> Option<[f32; 3]> {
        let w = |at: u32| u32::from_le_bytes(store[at as usize..at as usize + 4].try_into().unwrap());
        let (count, bytes) = (records[0], records[1]);
        if inst >= count || bytes < 256 {
            return None;
        }
        let table = records[2 + inst as usize];
        let inside = |a: u32| a <= bytes - 16;
        if table == 0 || !inside(table) || geom >= w(table) {
            return None;
        }
        let e = table.wrapping_add(16).wrapping_add(geom << 4);
        if !inside(e) {
            return None;
        }
        let (pos_rel, ind_rel, tris, verts) = (w(e), w(e + 4), w(e + 8), w(e + 12));
        let positions = pos_rel.wrapping_add(table);
        if prim >= tris {
            return None;
        }
        let index = if ind_rel != 0 {
            let tri_at = (prim * 12).wrapping_add(ind_rel).wrapping_add(table);
            if !inside(tri_at) {
                return None;
            }
            [w(tri_at), w(tri_at + 4), w(tri_at + 8)]
        } else {
            [prim * 3, prim * 3 + 1, prim * 3 + 2]
        };
        if index.iter().any(|&i| i >= verts) {
            return None;
        }
        let v_at = (index[idx] * 12).wrapping_add(positions);
        inside(v_at).then(|| [0, 4, 8].map(|k| f32::from_bits(w(v_at + k))))
    }

    #[test]
    fn a_table_and_its_records_lead_the_shader_to_the_hit_triangles_vertices() {
        let mut store = vec![0u8; 4096];
        let mut put = |at: u32, words: &[u32]| {
            for (k, x) in words.iter().enumerate() {
                store[at as usize + 4 * k..at as usize + 4 * k + 4].copy_from_slice(&x.to_le_bytes());
            }
        };
        // Pieces apart from the table, some before it (the offsets wrap).
        let (pos0, ind0, pos2, table) = (256u32, 512u32, 768u32, 1024u32);
        let verts0: Vec<u32> = (0..4).flat_map(|v| [v as f32, 10.0 + v as f32, 20.0 + v as f32]).map(f32::to_bits).collect();
        put(pos0, &verts0);
        put(ind0, &[0, 1, 2, 3, 2, 1]);
        let verts2: Vec<u32> = (0..6).flat_map(|v| [-(v as f32), 0.5, 2.0]).map(f32::to_bits).collect();
        put(pos2, &verts2);
        let entries = [
            Entry { positions: pos0, indices: ind0, tris: 2, verts: 4 },
            Entry::default(), // a packed geometry: no entry
            Entry { positions: pos2, indices: 0, tris: 2, verts: 6 },
        ];
        let h = header(table, &entries);
        assert_eq!(h.len(), 4 + 4 * 3);
        assert_eq!(&h[..4], &[3, 0, 0, 0]);
        assert_eq!(h[4], pos0.wrapping_sub(table), "offsets from the table, wrapping");
        assert_eq!(&h[8..12], &[0; 4]);
        assert_eq!(h[13], 0, "not indexed: 0");
        put(table, &h);
        // Instance 0 names nothing, 1 the table.
        let records = [2, 4096, 0, table];
        assert_eq!(hit_vertex(&store, &records, 1, 0, 1, 0), Some([3.0, 13.0, 23.0]));
        assert_eq!(hit_vertex(&store, &records, 1, 0, 1, 2), Some([1.0, 11.0, 21.0]));
        assert_eq!(hit_vertex(&store, &records, 1, 2, 1, 1), Some([-4.0, 0.5, 2.0]), "triangle 1: vertices 3, 4, 5");
        assert_eq!(hit_vertex(&store, &records, 0, 0, 0, 0), None, "no table: the stand-in");
        assert_eq!(hit_vertex(&store, &records, 2, 0, 0, 0), None, "past the instances");
        assert_eq!(hit_vertex(&store, &records, 1, 1, 0, 0), None, "no entry");
        assert_eq!(hit_vertex(&store, &records, 1, 3, 0, 0), None, "past the geometries");
        assert_eq!(hit_vertex(&store, &records, 1, 0, 2, 0), None, "past the triangles");
    }

    #[test]
    fn each_remap_slot_names_its_bottom_levels_table_and_a_masked_one_none() {
        let entries = [[0, 0], [0x1000, 0xAB00], [0x2000, 0], [0x3000, 0xCD00]];
        let table_of = std::collections::HashMap::from([(0x1000, 1024), (0x2000, 2048)]);
        assert_eq!(slot_tables(&entries, &table_of), [0, 1024, 0, 0], "empty, named, waiting (masked), named without a table");
    }

    #[test]
    fn the_copies_and_the_remap_with_records_compile() {
        for entry in [s!("positions"), s!("moved"), s!("words")] {
            let code = crate::host::compile(GATHER_HLSL, entry, s!("cs_5_1"));
            assert!(code.is_ok_and(|c| !c.is_empty()), "GATHER_HLSL compiles");
        }
        let code = crate::host::compile(&remap_source(), s!("remap"), s!("cs_5_1"));
        assert!(code.is_ok_and(|c| !c.is_empty()), "REMAP_HLSL with REAL_VERTS compiles");
    }
}
