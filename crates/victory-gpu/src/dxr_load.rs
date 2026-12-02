//! (#127, `VICTORY_DXR_NATIVE_BUILD=1`, off by default; with `VICTORY_DXR_DECODE`) The title's
//! bottom levels written on the card from its build inputs, in place of its builder (whose
//! dispatches cost tens to hundreds of milliseconds a frame while the world streams in, run D53):
//! each triangle gets a lone leaf in input order (node `1 + t`): dwords 0-8 its three vertices,
//! 9-11 zero, 12 its geometry's object word, 13 its index in its geometry (`-1` inactive), 14 `-1`,
//! 15 `9` (`0` inactive); node 0 the header (version 6, the bottom-level mark, dword 3 the leaves,
//! dword 12 the root, dword 13 the leaves' byte offset 64); after the leaves the box tree the
//! title's walks that stay emulated cull with. The decode pass then reads it as it reads the
//! builder's ([`crate::dxr_decode`]).
//!
//! Ported from Prometheus 0.6 exp1 (GPL-3.0-or-later, as this layer), `hwrt/load.rs`: the load
//! and tree passes. Changed here: dword 12 per geometry (its index << 8 and its opaque flag;
//! Prometheus wrote 1 everywhere: every hit then named geometry 0's object and every triangle was
//! opaque, so cut-out leaves would have cast solid shadows), a postbuild answer (the compacted or
//! current size the title asks the builder for, which a structure left out of the builder's call
//! would not get), and the passes made on a thread of their own.

use windows::Win32::Graphics::Direct3D12::*;

use crate::dxr_decode::{ARENAS, GROUP};

/// The input vertex in leaf slots 0, 1, 2 of a lone leaf (dword 15 = 9): input order.
const SLOT_ORDER: [u32; 3] = [0, 1, 2];

const LOAD_HEAD: &str = r#"
#define COHERENT
#define RS "RootConstants(num32BitConstants=24, b0), UAV(u0), UAV(u1), UAV(u2), UAV(u3), UAV(u4), UAV(u5), UAV(u6), UAV(u7), SRV(t0)"
cbuffer G : register(b0) {
    uint triangles; uint first_leaf; uint entries; uint object;
    uint vb_page; uint vb_off; uint stride; uint vformat;
    uint ib_page; uint ib_off; uint iformat; uint tr_page;
    uint tr_off; uint dest_page; uint dest_off; uint header;
    uint order0; uint order1; uint order2; uint unused;
    uint post_page; uint post_off; uint post_value; uint unused2;
};
"#;

const ACCESS: &str = r#"
COHERENT RWByteAddressBuffer a0 : register(u0);
COHERENT RWByteAddressBuffer a1 : register(u1);
COHERENT RWByteAddressBuffer a2 : register(u2);
COHERENT RWByteAddressBuffer a3 : register(u3);
COHERENT RWByteAddressBuffer a4 : register(u4);
COHERENT RWByteAddressBuffer a5 : register(u5);
COHERENT RWByteAddressBuffer a6 : register(u6);
COHERENT RWByteAddressBuffer a7 : register(u7);
// (page, copy, offset of the page in it, 0), sorted by page.
ByteAddressBuffer table : register(t0);

bool find(uint page, out uint slot, out uint offset) {
    uint lo = 0;
    uint hi = entries;
    slot = 0xff;
    offset = 0;
    while (lo < hi) {
        uint mid = (lo + hi) >> 1;
        uint4 e = table.Load4(16 * mid);
        if (e.x == page) {
            slot = e.y;
            offset = e.z;
            return e.y < 8;
        }
        if (e.x < page) { lo = mid + 1; } else { hi = mid; }
    }
    return false;
}

uint ld(uint page, uint off) {
    page += off >> 16;
    off &= 0xffff;
    uint s;
    uint o;
    if (!find(page, s, o)) {
        return 0;
    }
    uint at = o + off;
    [forcecase] switch (s) {
        case 0: return a0.Load(at);
        case 1: return a1.Load(at);
        case 2: return a2.Load(at);
        case 3: return a3.Load(at);
        case 4: return a4.Load(at);
        case 5: return a5.Load(at);
        case 6: return a6.Load(at);
        default: return a7.Load(at);
    }
}

void st(uint page, uint off, uint v) {
    page += off >> 16;
    off &= 0xffff;
    uint s;
    uint o;
    if (!find(page, s, o)) {
        return;
    }
    uint at = o + off;
    [forcecase] switch (s) {
        case 0: a0.Store(at, v); break;
        case 1: a1.Store(at, v); break;
        case 2: a2.Store(at, v); break;
        case 3: a3.Store(at, v); break;
        case 4: a4.Store(at, v); break;
        case 5: a5.Store(at, v); break;
        case 6: a6.Store(at, v); break;
        default: a7.Store(at, v); break;
    }
}
"#;

const LOAD_BODY: &str = r#"
float snorm16(uint x) {
    return max(float(int(x << 16) >> 16) / 32767.0, -1.0);
}

float3 vertex(uint i, out bool known) {
    uint off = vb_off + i * stride;
    known = true;
    [forcecase] switch (vformat) {
        case 6: return asfloat(uint3(ld(vb_page, off), ld(vb_page, off + 4), ld(vb_page, off + 8)));
        case 16: return float3(asfloat(ld(vb_page, off)), asfloat(ld(vb_page, off + 4)), 0.0);
        case 10: {
            uint a = ld(vb_page, off);
            uint b = ld(vb_page, off + 4);
            return float3(f16tof32(a & 0xffff), f16tof32(a >> 16), f16tof32(b & 0xffff));
        }
        case 34: {
            uint a = ld(vb_page, off);
            return float3(f16tof32(a & 0xffff), f16tof32(a >> 16), 0.0);
        }
        case 13: {
            uint a = ld(vb_page, off);
            uint b = ld(vb_page, off + 4);
            return float3(snorm16(a & 0xffff), snorm16(a >> 16), snorm16(b & 0xffff));
        }
        case 37: {
            uint a = ld(vb_page, off);
            return float3(snorm16(a & 0xffff), snorm16(a >> 16), 0.0);
        }
        case 2: return asfloat(uint3(ld(vb_page, off), ld(vb_page, off + 4), ld(vb_page, off + 8)));
        case 11: {
            uint a = ld(vb_page, off);
            uint b = ld(vb_page, off + 4);
            return float3(a & 0xffff, a >> 16, b & 0xffff) / 65535.0;
        }
        case 35: {
            uint a = ld(vb_page, off);
            return float3(float(a & 0xffff) / 65535.0, float(a >> 16) / 65535.0, 0.0);
        }
        case 28: {
            uint a = ld(vb_page, off);
            return float3(a & 0xff, (a >> 8) & 0xff, (a >> 16) & 0xff) / 255.0;
        }
        case 49: {
            uint a = ld(vb_page, off);
            return float3(float(a & 0xff) / 255.0, float((a >> 8) & 0xff) / 255.0, 0.0);
        }
        case 31: {
            uint a = ld(vb_page, off);
            return float3(max(float(int(a << 24) >> 24) / 127.0, -1.0), max(float(int(a << 16) >> 24) / 127.0, -1.0), max(float(int(a << 8) >> 24) / 127.0, -1.0));
        }
        case 51: {
            uint a = ld(vb_page, off);
            return float3(max(float(int(a << 24) >> 24) / 127.0, -1.0), max(float(int(a << 16) >> 24) / 127.0, -1.0), 0.0);
        }
        case 24: {
            uint a = ld(vb_page, off);
            return float3(a & 0x3ff, (a >> 10) & 0x3ff, (a >> 20) & 0x3ff) / 1023.0;
        }
        default:
            known = false;
            return float3(0, 0, 0);
    }
}

uint index(uint k) {
    if (iformat == 42 || iformat == 39) {
        return ld(ib_page, ib_off + 4 * k);
    }
    if (iformat == 57 || iformat == 53) {
        uint b = ib_off + 2 * k;
        uint w = ld(ib_page, b & ~3u);
        return (b & 2) != 0 ? w >> 16 : w & 0xffff;
    }
    return k;
}

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint t = id.x;
    if (header != 0xffffffff && t == 0) {
        uint h = dest_off;
        st(dest_page, h, 6u | 0x80000000u);
        [unroll] for (uint q = 1; q < 16; q++) {
            st(dest_page, h + 4 * q, 0);
        }
        st(dest_page, h + 12, header);
        st(dest_page, h + 48, header > 0 ? (1u << 3) : 0u);
        st(dest_page, h + 52, 64);
    }
    // (DILIH) The compacted or current size a postbuild description asked for: ours.
    if (post_page != 0xffffffff && t == 0) {
        st(post_page, post_off, post_value);
        st(post_page, post_off + 4, 0);
    }
    if (t >= triangles) {
        return;
    }
    float3 p[3];
    bool ok = true;
    [unroll] for (uint c = 0; c < 3; c++) {
        bool known;
        p[c] = vertex(index(3 * t + c), known);
        ok = ok && known;
    }
    if (tr_page != 0xffffffff) {
        float m[12];
        [unroll] for (uint k = 0; k < 12; k++) {
            m[k] = asfloat(ld(tr_page, tr_off + 4 * k));
        }
        [unroll] for (uint c = 0; c < 3; c++) {
            float3 v = p[c];
            p[c] = float3(m[0] * v.x + m[1] * v.y + m[2] * v.z + m[3],
                          m[4] * v.x + m[5] * v.y + m[6] * v.z + m[7],
                          m[8] * v.x + m[9] * v.y + m[10] * v.z + m[11]);
        }
    }
    bool active = ok && !isnan(p[0].x) && !isnan(p[1].x) && !isnan(p[2].x);
    uint leaf = dest_off + 64 * (first_leaf + t);
    uint order[3] = { order0, order1, order2 };
    [unroll] for (uint s = 0; s < 3; s++) {
        float3 v = p[order[s]];
        st(dest_page, leaf + 12 * s, asuint(v.x));
        st(dest_page, leaf + 12 * s + 4, asuint(v.y));
        st(dest_page, leaf + 12 * s + 8, asuint(v.z));
    }
    st(dest_page, leaf + 36, 0);
    st(dest_page, leaf + 40, 0);
    st(dest_page, leaf + 44, 0);
    st(dest_page, leaf + 48, object & ~0x80u);
    st(dest_page, leaf + 52, active ? t : 0xffffffff);
    st(dest_page, leaf + 56, 0xffffffff);
    st(dest_page, leaf + 60, active ? 9u : 0u);
}
"#;

const TREE_HEAD: &str = r#"
// Levels in one group read what other threads of it wrote.
#define COHERENT globallycoherent
#define RS "RootConstants(num32BitConstants=8, b0), UAV(u0), UAV(u1), UAV(u2), UAV(u3), UAV(u4), UAV(u5), UAV(u6), UAV(u7), SRV(t0)"
cbuffer G : register(b0) {
    uint triangles; uint entries; uint dest_page; uint dest_off;
    uint mode; uint level; uint pad0; uint pad1;
};
"#;

const TREE_BODY: &str = r#"
static const uint NONE = 0xffffffff;

float3 load3(uint at) {
    float3 v;
    [loop] for (uint j = 0; j < 3; j++) {
        v[j] = asfloat(ld(dest_page, at + 4 * j));
    }
    return v;
}

void store3(uint at, float3 v) {
    [loop] for (uint j = 0; j < 3; j++) {
        st(dest_page, at + 4 * j, asuint(v[j]));
    }
}

// Level `n`: its first node and nodes, its children's first node and count
// (`tree_levels` on the host).
void level_of(uint n, out uint first, out uint count, out uint child_first, out uint child_count) {
    child_first = 1;
    child_count = triangles;
    first = triangles + 1;
    count = (triangles + 3) / 4;
    [loop] for (uint i = 0; i < n; i++) {
        child_first = first;
        child_count = count;
        first += 2 * count;
        count = (count + 3) / 4;
    }
}

// Node `k` of a level.
void box_node(uint k, uint first, uint count, uint child_first, uint child_count, bool leaves) {
    uint node = first + 2 * k;
    uint at = dest_off + 64 * node;
    float3 all_lo = float3(1e30, 1e30, 1e30);
    float3 all_hi = float3(-1e30, -1e30, -1e30);
    [loop] for (uint c = 0; c < 4; c++) {
        uint ci = 4 * k + c;
        uint pointer = NONE;
        float3 lo = asfloat(uint3(0x7fc00000u, 0x7fc00000u, 0x7fc00000u));
        float3 hi = lo;
        float3 ul = float3(1e30, 1e30, 1e30);
        float3 uh = float3(-1e30, -1e30, -1e30);
        bool any_box = false;
        if (ci < child_count && leaves) {
            // A leaf: its triangle's box, unless inactive (dword 15 = 0).
            uint leaf = child_first + ci;
            uint l = dest_off + 64 * leaf;
            if (ld(dest_page, l + 60) != 0) {
                [loop] for (uint q = 0; q < 3; q++) {
                    float3 v = load3(l + 12 * q);
                    ul = min(ul, v);
                    uh = max(uh, v);
                }
                any_box = true;
                pointer = leaf << 3;
            }
        } else if (ci < child_count) {
            // A box node of the level below: the union of its children's boxes.
            uint child = child_first + 2 * ci;
            uint b0 = dest_off + 64 * child + 16;
            [loop] for (uint q = 0; q < 4; q++) {
                float3 l2 = load3(b0 + 24 * q);
                float3 h2 = load3(b0 + 24 * q + 12);
                if (!any(isnan(l2)) && !any(isnan(h2))) {
                    ul = min(ul, l2);
                    uh = max(uh, h2);
                    any_box = true;
                }
            }
            if (any_box) {
                pointer = (child << 3) | 5;
            }
        }
        if (any_box) {
            lo = ul;
            hi = uh;
            all_lo = min(all_lo, lo);
            all_hi = max(all_hi, hi);
        }
        st(dest_page, at + 4 * c, pointer);
        store3(at + 16 + 24 * c, lo);
        store3(at + 28 + 24 * c, hi);
    }
    // The root (the one node of the last level): its bounds and pointer into
    // the header (dwords 4-9, 12).
    if (count == 1) {
        store3(dest_off + 16, all_lo);
        store3(dest_off + 28, all_hi);
        st(dest_page, dest_off + 48, (node << 3) | 5);
    }
}

[RootSignature(RS)]
[numthreads(256, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    uint first;
    uint count;
    uint child_first;
    uint child_count;
    level_of(level, first, count, child_first, child_count);
    if (mode == 0) {
        if (id.x < count) {
            box_node(id.x, first, count, child_first, child_count, level == 0);
        }
        return;
    }
    bool leaves = level == 0;
    [loop] while (true) {
        for (uint k = gi; k < count; k += 256) {
            box_node(k, first, count, child_first, child_count, leaves);
        }
        if (count <= 1) {
            break;
        }
        DeviceMemoryBarrierWithGroupSync();
        child_first = first;
        child_count = count;
        first += 2 * count;
        count = (count + 3) / 4;
        leaves = false;
    }
}
"#;
/// The passes' root signatures and pipelines: the load pass, the tree pass.
pub(crate) struct Loader {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    tree_root: ID3D12RootSignature,
    tree_pso: ID3D12PipelineState,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Loader {}
// SAFETY: as above.
unsafe impl Sync for Loader {}

fn pipeline(device: &ID3D12Device5, code: &[u8]) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
    // SAFETY: the compiled code's own bytes; the root signature is inside it.
    unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, code).map_err(|e| format!("root signature: {e}"))?;
        let pso: ID3D12PipelineState = device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })
            .map_err(|e| format!("pipeline: {e}"))?;
        Ok((root, pso))
    }
}

fn make(device: &ID3D12Device5) -> Result<Loader, String> {
    let code = crate::dxr_trace::compile(&[LOAD_HEAD, ACCESS, LOAD_BODY].concat(), windows::core::w!("cs_6_5"))?;
    let (root, pso) = pipeline(device, &code)?;
    let code = crate::dxr_trace::compile(&[TREE_HEAD, ACCESS, TREE_BODY].concat(), windows::core::w!("cs_6_5"))?;
    let (tree_root, tree_pso) = pipeline(device, &code)?;
    Ok(Loader { root, pso, tree_root, tree_pso })
}

/// The passes once made: compiled on a thread of their own from the first ask (Prometheus: a
/// compile in the builder's call stalled the title long enough to crash it), `None` until then.
pub(crate) fn loader() -> Option<&'static Loader> {
    static MADE: std::sync::OnceLock<Option<Loader>> = std::sync::OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    if let Some(l) = MADE.get() {
        return l.as_ref();
    }
    STARTED.call_once(|| {
        std::thread::spawn(|| {
            let made = crate::host::host()
                .and_then(|h| windows::core::Interface::cast::<ID3D12Device5>(&h.device).ok())
                .ok_or_else(|| "no ID3D12Device5".to_owned())
                .and_then(|d| make(&d));
            if let Err(e) = &made {
                tracing::warn!("dxr native build: the load pass cannot be made: {e} (VICTORY_DXR_NATIVE_BUILD=1)");
            }
            let _ = MADE.set(made.ok());
        });
    });
    None
}

/// Where title memory is on the card for the passes: the copies (at most [`ARENAS`]) and
/// `(page, copy, offset)` sorted by page.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Pages {
    pub(crate) copies: Vec<u64>,
    pub(crate) entries: Vec<[u32; 4]>,
}

impl Pages {
    /// Adds the pages of `[start, start + len)` as [`crate::memory::on_card`] gave them (`copies`,
    /// `table`: per page from the first, 8 bytes: slot, offset); false past [`ARENAS`] copies or
    /// where a page has no copy.
    pub(crate) fn add(&mut self, start: u64, copies: &[u64], table: &[u8]) -> bool {
        for (k, e) in table.chunks_exact(8).enumerate() {
            let slot = u32::from_le_bytes([e[0], e[1], e[2], e[3]]);
            let offset = u32::from_le_bytes([e[4], e[5], e[6], e[7]]);
            let Some(&gpu) = copies.get(slot as usize) else { return false };
            let at = match self.copies.iter().position(|&c| c == gpu) {
                Some(s) => s,
                None if self.copies.len() < ARENAS => {
                    self.copies.push(gpu);
                    self.copies.len() - 1
                }
                None => return false,
            };
            let page = (start >> 16) as u32 + k as u32;
            if !self.entries.iter().any(|e| e[0] == page) {
                self.entries.push([page, at as u32, offset, 0]);
            }
        }
        self.entries.sort_unstable_by_key(|e| e[0]);
        true
    }

    pub(crate) fn bytes(&self) -> Vec<u8> {
        self.entries.iter().flat_map(|e| e.iter().flat_map(|w| w.to_le_bytes())).collect()
    }
}

/// One geometry's dispatch: its triangles from leaf `first_leaf`, its leaves' dword 12.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Geometry {
    pub(crate) triangles: u32,
    pub(crate) first_leaf: u32,
    pub(crate) vertex_buffer: u64,
    pub(crate) stride: u32,
    pub(crate) vertex_format: u32,
    pub(crate) index_buffer: u64,
    pub(crate) index_format: u32,
    /// 0: none.
    pub(crate) transform: u64,
    /// (DILIH) Its leaves' dword 12, the object word the title's programs add (shifted down 8) to
    /// the instance's contribution, and whose bit 0 marks an opaque triangle: the geometry's index
    /// << 8 and its opaque flag (Prometheus wrote 1 into every leaf: geometry 0, opaque).
    pub(crate) object: u32,
}

/// Records one geometry's dispatch into the structure at title address `dest`; `header`: the
/// structure's leaves when this dispatch writes the header too; `post`: a postbuild answer
/// (title address, value) this dispatch writes.
///
/// # Safety
/// An open list; `table` holds `pages.entries`; the copies live and in a state shaders may read
/// and write.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn record(list: &ID3D12GraphicsCommandList, l: &Loader, pages: &Pages, table: u64, dest: u64, g: &Geometry, header: Option<u32>, post: Option<(u64, u32)>) {
    let split = |a: u64| ((a >> 16) as u32, (a & 0xffff) as u32);
    let (vb_page, vb_off) = split(g.vertex_buffer);
    let (ib_page, ib_off) = split(g.index_buffer);
    let (tr_page, tr_off) = if g.transform == 0 { (u32::MAX, 0) } else { split(g.transform) };
    let (dest_page, dest_off) = split(dest);
    let (post_page, post_off, post_value) = post.map_or((u32::MAX, 0, 0), |(at, v)| (split(at).0, split(at).1, v));
    let c = [
        g.triangles, g.first_leaf, pages.entries.len() as u32, g.object,
        vb_page, vb_off, g.stride, g.vertex_format,
        ib_page, ib_off, g.index_format, tr_page,
        tr_off, dest_page, dest_off, header.unwrap_or(u32::MAX),
        SLOT_ORDER[0], SLOT_ORDER[1], SLOT_ORDER[2], 0,
        post_page, post_off, post_value, 0,
    ];
    // SAFETY: the caller's.
    unsafe {
        list.SetComputeRootSignature(&l.root);
        list.SetPipelineState(&l.pso);
        list.SetComputeRoot32BitConstants(0, c.len() as u32, c.as_ptr().cast(), 0);
        for k in 0..ARENAS {
            list.SetComputeRootUnorderedAccessView(1 + k as u32, pages.copies.get(k).or(pages.copies.first()).copied().unwrap_or(0));
        }
        list.SetComputeRootShaderResourceView(1 + ARENAS as u32, table);
        list.Dispatch(g.triangles.max(1).div_ceil(GROUP), 1, 1);
    }
}

/// The box levels over `triangles` lone leaves (nodes 1..=triangles), lower first, each (first
/// node, nodes, child level's first node, its count, children are leaves): 32-bit box nodes (two
/// node slots each) after the leaves, four children a node in input order.
pub(crate) fn tree_levels(triangles: u32) -> Vec<(u32, u32, u32, u32, bool)> {
    let mut out = Vec::new();
    let (mut next, mut child_first, mut child_count, mut leaves) = (triangles + 1, 1, triangles, true);
    while child_count > 0 {
        let count = child_count.div_ceil(4);
        out.push((next, count, child_first, child_count, leaves));
        if count == 1 {
            break;
        }
        child_first = next;
        child_count = count;
        next += 2 * count;
        leaves = false;
    }
    out
}

/// The 64-byte nodes a structure of `triangles` lone leaves takes with its box tree.
pub(crate) fn nodes_with_tree(triangles: u32) -> u32 {
    1 + triangles + 2 * tree_levels(triangles).iter().map(|l| l.1).sum::<u32>()
}

/// The tree pass's threads a group.
const TREE_GROUP: u32 = 256;
/// Structures of at most this many triangles get their whole tree from one group.
const ONE_GROUP_TRIANGLES: u32 = 16 * TREE_GROUP;

/// Records the box tree over the leaves the load pass wrote at `dest` (after [`record`] and a
/// barrier on the same list); a barrier behind it.
///
/// # Safety
/// As [`record`].
pub(crate) unsafe fn record_tree(list: &ID3D12GraphicsCommandList, l: &Loader, pages: &Pages, table: u64, dest: u64, triangles: u32) {
    let levels = tree_levels(triangles);
    let Some(&(_, leaf_nodes, ..)) = levels.first() else { return };
    let (dest_page, dest_off) = ((dest >> 16) as u32, (dest & 0xffff) as u32);
    let entries = pages.entries.len() as u32;
    // SAFETY: the caller's.
    unsafe {
        list.SetComputeRootSignature(&l.tree_root);
        list.SetPipelineState(&l.tree_pso);
        for k in 0..ARENAS {
            list.SetComputeRootUnorderedAccessView(1 + k as u32, pages.copies.get(k).or(pages.copies.first()).copied().unwrap_or(0));
        }
        list.SetComputeRootShaderResourceView(1 + ARENAS as u32, table);
        let mut from = 0u32;
        if triangles > ONE_GROUP_TRIANGLES {
            let c = [triangles, entries, dest_page, dest_off, 0, 0, 0, 0];
            list.SetComputeRoot32BitConstants(0, c.len() as u32, c.as_ptr().cast(), 0);
            list.Dispatch(leaf_nodes.div_ceil(TREE_GROUP), 1, 1);
            list.ResourceBarrier(&[crate::dxr_decode::uav_barrier()]);
            from = 1;
        }
        if (from as usize) < levels.len() {
            let c = [triangles, entries, dest_page, dest_off, 1, from, 0, 0];
            list.SetComputeRoot32BitConstants(0, c.len() as u32, c.as_ptr().cast(), 0);
            list.Dispatch(1, 1, 1);
        }
        list.ResourceBarrier(&[crate::dxr_decode::uav_barrier()]);
    }
}

/// The vertex formats the load pass reads (DXGI numbers) and the index formats (none, 32-bit,
/// 16-bit).
pub(crate) fn supported(vertex_format: u32, index_format: u32) -> bool {
    [6, 16, 10, 34, 13, 37, 2, 11, 35, 28, 49, 31, 51, 24].contains(&vertex_format) && [0, 42, 39, 57, 53].contains(&index_format)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tree_over_five_leaves_has_two_levels() {
        // Five leaves: a level of two nodes (four and one children), then the root.
        assert_eq!(tree_levels(5), vec![(6, 2, 1, 5, true), (10, 1, 6, 2, false)]);
        assert_eq!(nodes_with_tree(5), 1 + 5 + 2 * 3);
        assert_eq!(nodes_with_tree(1), 1 + 1 + 2);
    }

    #[test]
    fn pages_merge_copies_and_sort() {
        let mut p = Pages::default();
        let entry = |slot: u32, off: u32| [slot.to_le_bytes(), off.to_le_bytes()].concat();
        assert!(p.add(0x60 << 16, &[0x1000, 0x2000], &[entry(1, 0), entry(0, 0x10000)].concat()));
        assert!(p.add(0x50 << 16, &[0x2000], &entry(0, 0x30000)));
        assert_eq!(p.copies, vec![0x2000, 0x1000]);
        assert_eq!(p.entries, vec![[0x50, 0, 0x30000, 0], [0x60, 0, 0, 0], [0x61, 1, 0x10000, 0]]);
    }

    #[test]
    fn the_passes_compile() {
        crate::dxr_trace::compile(&[LOAD_HEAD, ACCESS, LOAD_BODY].concat(), windows::core::w!("cs_6_5")).unwrap();
        crate::dxr_trace::compile(&[TREE_HEAD, ACCESS, TREE_BODY].concat(), windows::core::w!("cs_6_5")).unwrap();
    }
}
