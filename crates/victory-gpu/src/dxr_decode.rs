//! (#127, `VICTORY_DXR_DECODE=1`, off by default) Bottom levels built on the card in the frame the
//! title builds them: at the title's call of its builder's batched build, after the builder's
//! dispatches on the same list, a decode pass writes each new bottom level's leaf triangles as
//! the host's builder takes them and the host builds its own of them there. No copy back to the
//! CPU, no CPU walk, no wait for a later builder run ([`crate::dxr`]'s mirror stays for what this
//! does not cover, and leaves alone what it does).
//!
//! Ported from Prometheus 0.6 exp1 (GPL-3.0-or-later, as this layer): `victory-gpu/src/dxr.rs`
//! (the builder's wrappers, the build descriptions' layout, the sizes the builder tells the
//! title), `hwrt/decode.rs` (the decode pass: one thread a leaf node, the linear layout, broken
//! triangles collapsed to a point) and `hwrt/host.rs` (the recording at the builder's place).
//! Adapted here: no top levels of ours at the builder's call (the same-frame top level,
//! [`crate::dxr_frame`], names these bottom levels through its table); the pass also writes the
//! hit identity the spliced walks read (the triangle buffer's object word and primitive index,
//! the node pointers), at the bottom level's place in the identity buffers
//! ([`crate::dxr_build::identity_room`], from the end down).
//!
//! The layout (Prometheus `hwrt/mirror.rs`): the title's bottom level holds its leaves from its
//! header's dword 13 (bytes, 64-aligned), dword 3 of them, one or two triangles a 64-byte leaf
//! (the second when bit 7 of dword 12 is set). Host primitive `2n + k` is leaf `n`'s triangle
//! `k`: its title node pointer `((dword13 / 64 + n) << 3) | k`, its object word dword 12, its
//! primitive index dword 13 (k = 0) or 14 (k = 1). Its vertices in the node test's order
//! (`victory_shader::bvh::triangle_vertices`), so the host's barycentrics and facing are the
//! title's.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_UNKNOWN};
use windows::core::Interface;

/// Whether the decode path is on: `VICTORY_DXR_DECODE=1` with `VICTORY_DXR=1`.
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_DXR_DECODE") && crate::switch::on("VICTORY_DXR"))
}

// ---- The build descriptions (Prometheus `dxr.rs`) ----

/// `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC` as the title passes it (48 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BuildDesc {
    dest: u64,
    inputs: Inputs,
    source: u64,
}

/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS` (24 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Inputs {
    top: bool,
    flags: u32,
    count: u32,
    pointers: bool,
    descs: u64,
}

/// `D3D12_RAYTRACING_GEOMETRY_DESC` (56 bytes): what a bottom level's size follows from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Geometry {
    Triangles { flags: u32, index_format: u32, vertex_format: u32, indices: u32, vertices: u32, transform: u64, index_buffer: u64, vertex_buffer: u64, vertex_stride: u64 },
    Boxes { flags: u32, count: u64 },
}

const BUILD_DESC_BYTES: usize = 48;
const INPUTS_BYTES: usize = 24;
const GEOMETRY_DESC_BYTES: usize = 56;
/// One element of the batched array: the description, then postbuild infos (count, address).
const ELEMENT_BYTES: usize = 80;
const PERFORM_UPDATE: u32 = 0x20;
/// Elements of one batched build looked at, at most.
const ELEMENTS_MOST: usize = 4096;

fn dword(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn qword(b: &[u8], at: usize) -> u64 {
    u64::from(dword(b, at)) | u64::from(dword(b, at + 4)) << 32
}

impl BuildDesc {
    fn parse(b: &[u8]) -> Option<Self> {
        (b.len() >= BUILD_DESC_BYTES).then_some(())?;
        Some(Self { dest: qword(b, 0), inputs: Inputs::parse(&b[8..])?, source: qword(b, 32) })
    }

    fn plausible(&self) -> bool {
        let address = |a: u64| a != 0 && a < 1 << 40 && a.is_multiple_of(256);
        address(self.dest)
            && self.inputs.flags < 0x100
            && self.inputs.count < 1 << 24
            && (self.inputs.count == 0 || self.inputs.descs != 0)
            && (self.source == 0 || address(self.source))
            && (self.inputs.flags & PERFORM_UPDATE == 0 || self.source != 0)
    }
}

impl Inputs {
    fn parse(b: &[u8]) -> Option<Self> {
        (b.len() >= INPUTS_BYTES).then_some(())?;
        let (kind, layout) = (dword(b, 0), dword(b, 12));
        (kind <= 1 && layout <= 1).then_some(())?;
        Some(Self { top: kind == 0, flags: dword(b, 4), count: dword(b, 8), pointers: layout == 1, descs: qword(b, 16) })
    }

    /// What the builder's size follows from (kind, flags, each geometry's kind, flags, formats
    /// and counts; not its addresses).
    fn key(&self, geometries: &[Geometry]) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (self.top, self.flags, self.count).hash(&mut h);
        for g in geometries {
            match *g {
                Geometry::Triangles { flags, index_format, vertex_format, indices, vertices, .. } => {
                    (0u8, flags, index_format, vertex_format, indices, vertices).hash(&mut h)
                }
                Geometry::Boxes { flags, count } => (1u8, flags, count).hash(&mut h),
            }
        }
        h.finish()
    }
}

impl Geometry {
    fn parse(b: &[u8]) -> Option<Self> {
        (b.len() >= GEOMETRY_DESC_BYTES).then_some(())?;
        let flags = dword(b, 4);
        match dword(b, 0) {
            0 => Some(Self::Triangles {
                flags,
                transform: qword(b, 8),
                index_format: dword(b, 16),
                vertex_format: dword(b, 20),
                indices: dword(b, 24),
                vertices: dword(b, 28),
                index_buffer: qword(b, 32),
                vertex_buffer: qword(b, 40),
                vertex_stride: qword(b, 48),
            }),
            1 => Some(Self::Boxes { flags, count: qword(b, 8) }),
            _ => None,
        }
    }

    /// Its triangles (none for boxes).
    fn triangles(&self) -> u64 {
        match *self {
            // DXGI_FORMAT_UNKNOWN (0): no index buffer.
            Geometry::Triangles { index_format, indices, vertices, .. } => u64::from(if index_format == 0 { vertices } else { indices } / 3),
            Geometry::Boxes { .. } => 0,
        }
    }
}

/// `len` bytes of committed title memory at `at`.
fn title_bytes(at: u64, len: usize) -> Option<Vec<u8>> {
    if at == 0 || len == 0 || !crate::texture::committed(at as *const u8, len) {
        return None;
    }
    // SAFETY: committed memory, read while the title's calling thread waits in a wrapper below.
    Some(unsafe { std::slice::from_raw_parts(at as *const u8, len) }.to_vec())
}

/// A bottom level's geometry descriptions, all or none.
fn geometries(inputs: &Inputs) -> Option<Vec<Geometry>> {
    if inputs.top {
        return Some(Vec::new());
    }
    let n = inputs.count as usize;
    if n == 0 || n > 4096 {
        return None;
    }
    if inputs.pointers {
        let pointers = title_bytes(inputs.descs, 8 * n)?;
        (0..n).map(|k| Geometry::parse(&title_bytes(qword(&pointers, 8 * k), GEOMETRY_DESC_BYTES)?)).collect()
    } else {
        title_bytes(inputs.descs, GEOMETRY_DESC_BYTES * n)?.chunks_exact(GEOMETRY_DESC_BYTES).map(Geometry::parse).collect()
    }
}

// ---- The builder's methods ----

const BATCHED_SYMBOL: &str = "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList6@@IPEBUD3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2@@@Z";
const PREBUILD_SYMBOL: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@QEAAXPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS@@PEBUD3D12XBOX_XDXR_STREAM_DESC@@PEAUD3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO@@@Z";

/// The copy method, by name and class only (its return type and arguments are not part of the
/// match, as Prometheus found for the rehydration's).
const COPY_PREFIX: &str = "?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@QEAA";

type Batched = extern "system" fn(*mut c_void, *mut c_void, u32, *const c_void);
type Prebuild = extern "system" fn(*mut c_void, *const c_void, *const c_void, *mut u64);
/// A method of up to six integer or pointer arguments (the object first) and what it returns.
type Plain = extern "system" fn(*mut c_void, usize, usize, usize, usize, usize) -> isize;

/// The builder's own methods, where the title's imports pointed.
static REAL: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
const BATCHED: usize = 0;
const PREBUILD: usize = 1;
const COPY: usize = 2;

/// Whether the native build is on too (`VICTORY_DXR_NATIVE_BUILD=1`, [`crate::dxr_load`]).
pub fn native_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| on() && crate::switch::on("VICTORY_DXR_NATIVE_BUILD"))
}

/// The address to bind instead of the builder's method `symbol` (at `real`), with the decode
/// path on (the title's own import of `XboxBvhBuilder.dll` otherwise).
pub fn hook(symbol: &str, real: usize) -> Option<usize> {
    if !on() {
        return None;
    }
    let (which, wrapper) = match symbol {
        BATCHED_SYMBOL => (BATCHED, batched as *const () as usize),
        PREBUILD_SYMBOL => (PREBUILD, prebuild as *const () as usize),
        s if s.starts_with(COPY_PREFIX) => (COPY, copy as *const () as usize),
        _ => return None,
    };
    REAL[which].store(real, Ordering::Relaxed);
    // (The load pass is made on a thread of its own from now on.)
    if native_on() {
        let _ = crate::dxr_load::loader();
    }
    Some(wrapper)
}

/// `XboxBvhBuilder::CopyRaytracingAccelerationStructure` (a list, the destination, the source,
/// the mode): a clone (0) or compaction (1) keeps the structure's layout, so the copy shares the
/// source's host build; a copy of a structure the native build wrote is written again from the
/// same inputs instead (the builder's copy may not know our header).
extern "system" fn copy(this: *mut c_void, list: usize, dest: usize, source: usize, mode: usize, more: usize) -> isize {
    let keeps = (mode as u32) < 2;
    if keeps
        && native_on()
        && let Some(n) = NATIVE_INPUTS.lock().unwrap_or_else(|e| e.into_inner()).get(&(source as u64)).cloned()
    {
        let dest = dest as u64;
        let at = crate::list::external(list as crate::object::This, Box::new(move |host| record_native(host, dest, n, None)));
        if at {
            return 0;
        }
    }
    let real = REAL[COPY].load(Ordering::Relaxed);
    let result = if real == 0 {
        0
    } else {
        // SAFETY: the method the title imported, with the title's arguments.
        let real: Plain = unsafe { std::mem::transmute(real) };
        real(this, list, dest, source, mode, more)
    };
    if keeps {
        let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(bufs) = s.entries.get(&(source as u64)).map(|e| e.bufs.clone()) {
            s.entries.insert(dest as u64, Entry { bufs, builds: 0 });
            s.dirty = true;
            COUNTS[SHARED].fetch_add(1, Ordering::Relaxed);
        }
    }
    result
}

/// The largest sizes the builder told the title, by input shape (at most [`TOLD`]).
#[derive(Default)]
struct Told {
    sizes: HashMap<u64, u64>,
    order: VecDeque<u64>,
}

const TOLD: usize = 4096;
static TOLD_SIZES: std::sync::LazyLock<Mutex<Told>> = std::sync::LazyLock::new(Mutex::default);
/// Title prebuild calls without and with a stream description (a size is asked again only in
/// the form the title was seen to use).
static STREAMS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `XboxBvhBuilder::GetRaytracingAccelerationStructurePrebuildInfo`: what it says, remembered.
extern "system" fn prebuild(this: *mut c_void, inputs: *const c_void, stream: *const c_void, info: *mut u64) {
    let real = REAL[PREBUILD].load(Ordering::Relaxed);
    if real == 0 {
        return;
    }
    // SAFETY: the builder's method, with the title's arguments.
    let real: Prebuild = unsafe { std::mem::transmute(real) };
    real(this, inputs, stream, info);
    STREAMS[usize::from(!stream.is_null())].fetch_add(1, Ordering::Relaxed);
    let read = title_bytes(inputs as u64, INPUTS_BYTES).as_deref().and_then(Inputs::parse);
    let key = read.as_ref().and_then(|i| Some(i.key(&geometries(i)?)));
    if let (Some(key), Some(size)) = (key, title_bytes(info as u64, 8).map(|b| qword(&b, 0))) {
        let mut t = TOLD_SIZES.lock().unwrap_or_else(|e| e.into_inner());
        if t.sizes.insert(key, size).is_none() {
            t.order.push_back(key);
            if t.order.len() > TOLD
                && let Some(old) = t.order.pop_front()
            {
                t.sizes.remove(&old);
            }
        }
    }
}

/// The most bytes a bottom level of `inputs` (at title address `at`) takes, as the builder says:
/// remembered, else asked again (only where the title asks without a stream description).
fn max_size(this: *mut c_void, inputs: &Inputs, geometries: &[Geometry], at: u64) -> Option<u64> {
    let told = TOLD_SIZES.lock().unwrap_or_else(|e| e.into_inner()).sizes.get(&inputs.key(geometries)).copied();
    let size = match told {
        Some(size) => size,
        None => {
            let real = REAL[PREBUILD].load(Ordering::Relaxed);
            if real == 0 || STREAMS[0].load(Ordering::Relaxed) == 0 || STREAMS[1].load(Ordering::Relaxed) != 0 {
                return None;
            }
            let mut info = [0u64; 3];
            // SAFETY: the builder's method, with the builder the title calls and its inputs.
            let real: Prebuild = unsafe { std::mem::transmute(real) };
            real(this, at as *const c_void, std::ptr::null(), info.as_mut_ptr());
            info[0]
        }
    };
    (size != 0 && size < 1 << 32).then_some(size)
}

/// One bottom level a batched build makes: where, its nodes (64 bytes each, the builder's size),
/// its triangles (its geometry's).
#[derive(Clone, Copy, Debug)]
struct Bottom {
    dest: u64,
    nodes: u32,
    triangles: u32,
}

/// (`VICTORY_DXR_NATIVE_BUILD`) A bottom level written from its build inputs: its geometries'
/// dispatches, triangles in all, and the title memory the load pass reads.
#[derive(Clone, Debug)]
struct Native {
    geometries: Vec<crate::dxr_load::Geometry>,
    triangles: u32,
    ranges: Vec<(u64, u64)>,
}

/// The inputs of the bottom levels the native build wrote, by address (a copy of one is written
/// again from them), at most [`NATIVE_MOST`].
static NATIVE_INPUTS: std::sync::LazyLock<Mutex<HashMap<u64, Native>>> = std::sync::LazyLock::new(Mutex::default);
const NATIVE_MOST: usize = 1 << 15;

/// What a batched build's bottom level gets: the decode pass after the builder's dispatches, or
/// the native build in their place (the element's place in the array, its postbuild answer's
/// title address, and the decode it falls back to if the array cannot be cut).
enum Made {
    Decode(Bottom),
    Native { k: usize, dest: u64, native: Native, post: Option<u64>, fallback: Bottom },
}

/// The native build of a bottom level with geometries `gs`, if the load pass reads them (all
/// triangles, formats it knows, inputs on the card), its layout fits in the `size` bytes the
/// builder told the title, and its postbuild descriptions (at `posts`, `n` of them) ask at most
/// one compacted or current size (the answer's title address), all on the card now.
fn native_of(dest: u64, gs: &[Geometry], size: u64, n: u32, posts: u64) -> Option<(Native, Option<u64>)> {
    if crate::dxr_load::loader().is_none() || crate::shadow::in_buffer(dest, 1).is_some() {
        return None;
    }
    let post = match n {
        0 => None,
        1 => {
            let b = title_bytes(posts, 16)?;
            // D3D12_..._POSTBUILD_INFO: COMPACTED_SIZE (0) or CURRENT_SIZE (3), 8 bytes each.
            matches!(dword(&b, 8), 0 | 3).then_some(qword(&b, 0))?.into()
        }
        _ => return None,
    };
    let mut out = Native { geometries: Vec::new(), triangles: 0, ranges: Vec::new() };
    for (k, g) in gs.iter().enumerate() {
        let Geometry::Triangles { flags, index_format, vertex_format, indices, vertices, transform, index_buffer, vertex_buffer, vertex_stride } = *g else {
            return None;
        };
        if !crate::dxr_load::supported(vertex_format, index_format) || vertex_buffer == 0 || (index_format != 0 && index_buffer == 0) {
            return None;
        }
        let index_bytes = match index_format {
            0 => 0,
            42 | 39 => 4,
            _ => 2,
        };
        let triangles = if index_format == 0 { vertices } else { indices } / 3;
        out.geometries.push(crate::dxr_load::Geometry {
            triangles,
            first_leaf: 1 + out.triangles,
            vertex_buffer,
            stride: u32::try_from(vertex_stride).ok()?,
            vertex_format,
            index_buffer,
            index_format,
            transform,
            object: (k as u32) << 8 | (flags & 1),
        });
        out.triangles = out.triangles.checked_add(triangles)?;
        out.ranges.push((vertex_buffer, u64::from(vertices.max(1)) * vertex_stride.max(4)));
        if index_format != 0 {
            out.ranges.push((index_buffer, u64::from(indices) * index_bytes));
        }
        if transform != 0 {
            out.ranges.push((transform, 48));
        }
    }
    let bytes = u64::from(crate::dxr_load::nodes_with_tree(out.triangles)) * 64;
    if out.triangles == 0 || bytes > size || out.triangles > MOST_NODES {
        return None;
    }
    // The inputs and the answer's slot on the card now (the structure's own pages are taken when
    // the load pass is recorded).
    for &(start, len) in out.ranges.iter().chain(post.map(|p| (p, 8)).iter()) {
        let (_, _, missing) = crate::memory::on_card(start, len, ARENAS)?;
        if missing > 0 {
            return None;
        }
    }
    Some((out, post))
}

/// The bottom levels of a batched build's array (read before the builder's call).
fn bottoms(this: *mut c_void, n: u32, descs: u64) -> Vec<Made> {
    let Some(bytes) = title_bytes(descs, ELEMENTS_MOST.min(n as usize) * ELEMENT_BYTES) else {
        COUNTS[NO_DESCS].fetch_add(1, Ordering::Relaxed);
        return Vec::new();
    };
    let mut out = Vec::new();
    for (k, e) in bytes.chunks_exact(ELEMENT_BYTES).enumerate() {
        let Some(desc) = BuildDesc::parse(e).filter(BuildDesc::plausible) else { continue };
        if desc.inputs.top {
            continue;
        }
        let Some(gs) = geometries(&desc.inputs) else {
            COUNTS[NO_SIZE].fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let triangles: u64 = gs.iter().map(Geometry::triangles).sum();
        // (The inputs at byte 8 of the element: what the builder is asked about.)
        let Some(size) = max_size(this, &desc.inputs, &gs, descs + (k * ELEMENT_BYTES + 8) as u64) else {
            COUNTS[NO_SIZE].fetch_add(1, Ordering::Relaxed);
            continue;
        };
        if post_early() {
            answer_bound(dword(e, 48), qword(e, 56), size);
        }
        let nodes = (size / 64).min(u64::from(MOST_NODES));
        if triangles == 0 || nodes < 2 {
            continue;
        }
        let fallback = Bottom { dest: desc.dest, nodes: nodes as u32, triangles: triangles.min(nodes) as u32 };
        let made = native_on()
            .then(|| native_of(desc.dest, &gs, size, dword(e, 48), qword(e, 56)))
            .flatten()
            .map(|(native, post)| Made::Native { k, dest: desc.dest, native, post, fallback });
        if native_on() && made.is_none() {
            COUNTS[NATIVE_KEPT].fetch_add(1, Ordering::Relaxed);
        }
        out.push(made.unwrap_or(Made::Decode(fallback)));
    }
    out
}

/// The batched array without the elements at `left_out` (those the native build writes), and how
/// many are left.
fn without(n: u32, descs: u64, left_out: &[usize]) -> Option<(Vec<u8>, u32)> {
    let bytes = title_bytes(descs, ELEMENTS_MOST.min(n as usize) * ELEMENT_BYTES)?;
    let kept: Vec<u8> = bytes.chunks_exact(ELEMENT_BYTES).enumerate().filter(|(k, _)| !left_out.contains(k)).flat_map(|(_, e)| e.iter().copied()).collect();
    let count = (kept.len() / ELEMENT_BYTES) as u32;
    Some((kept, count))
}

/// `XboxBvhBuilder::BuildRaytracingAccelerationStructureBatched2X`: the builder's dispatches,
/// then on the same list, for each bottom level of it, the decode pass and the host's build.
extern "system" fn batched(this: *mut c_void, list: *mut c_void, n: u32, descs: *const c_void) {
    let made = bottoms(this, n, descs as u64);
    // (VICTORY_DXR_NATIVE_BUILD) The builder's call without the bottom levels the native build
    // writes (all or none: the array as the title made it when it cannot be cut).
    let left_out: Vec<usize> = made.iter().filter_map(|m| if let Made::Native { k, .. } = m { Some(*k) } else { None }).collect();
    let kept = if left_out.is_empty() || n as usize > ELEMENTS_MOST { None } else { without(n, descs as u64, &left_out) };
    let real = REAL[BATCHED].load(Ordering::Relaxed);
    if real != 0 {
        // SAFETY: the method the title imported, with the title's arguments (or the title's
        // elements but those the native build writes, in memory of ours that lives through the
        // call).
        let real: Batched = unsafe { std::mem::transmute(real) };
        match &kept {
            Some((_, 0)) => {}
            Some((elements, count)) => real(this, list, *count, elements.as_ptr().cast()),
            None => real(this, list, n, descs),
        }
    }
    for m in made {
        let work: crate::list::External = match m {
            Made::Native { dest, native, post, .. } if kept.is_some() => {
                let mut inputs = NATIVE_INPUTS.lock().unwrap_or_else(|e| e.into_inner());
                if inputs.len() < NATIVE_MOST || inputs.contains_key(&dest) {
                    inputs.insert(dest, native.clone());
                }
                drop(inputs);
                if let Some(at) = post.filter(|_| post_early()) {
                    answer_now(at, u64::from(crate::dxr_load::nodes_with_tree(native.triangles)) * 64);
                }
                Box::new(move |host| record_native(host, dest, native, post))
            }
            Made::Native { fallback, .. } | Made::Decode(fallback) => {
                NATIVE_INPUTS.lock().unwrap_or_else(|e| e.into_inner()).remove(&fallback.dest);
                Box::new(move |host| record(host, fallback))
            }
        };
        if !crate::list::external(list as crate::object::This, work) {
            COUNTS[NO_LIST].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// `VICTORY_DXR_POST_EARLY=1` (with `VICTORY_DXR_NATIVE_BUILD=1`): the compacted size a native
/// build will answer is put into the title's answer slot at the title's call, not only by the load
/// pass on the card. The title reads that slot a frame or two after it asks, without looking
/// whether the answer came, takes memory of that size and has the structure copied there; our
/// submissions land up to two frames late, so it read the slot's old value (another structure's
/// size) and the copy wrote over the neighbours (docs/fork-ray-tracing.md, "Known gaps"): their
/// triangles, as decoded, were others' or torn, and the ray-traced light near them darkened.
fn post_early() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DXR_POST_EARLY").is_some_and(|v| v == "1"))
}

/// (`VICTORY_DXR_POST_EARLY`, the builder's own builds) The compacted or current size each of
/// an element's `n` postbuild descriptions at `posts` asks for, answered at the title's call with
/// `bound`, the most the builder said the structure takes: never less than the answer it will
/// give, so the place the title takes for the copy holds it, whenever the builder's answer comes.
fn answer_bound(n: u32, posts: u64, bound: u64) {
    if n == 0 || n > 8 {
        return;
    }
    let Some(b) = title_bytes(posts, 16 * n as usize) else { return };
    for k in 0..n as usize {
        // D3D12_..._POSTBUILD_INFO_DESC: the answer's address, then its kind: COMPACTED_SIZE (0)
        // or CURRENT_SIZE (3), 8 bytes each.
        let slot = qword(&b, 16 * k);
        if matches!(dword(&b, 16 * k + 8), 0 | 3) {
            answer_now(slot, bound);
            note_slot(slot);
        } else {
            free_slot(slot);
        }
    }
}

/// (`VICTORY_DXR_KEEP_ANSWERS=1`, with `VICTORY_DXR_POST_EARLY=1`; after Prometheus 0.6's
/// `keep_answers`, GPL-3.0) The answer slots written at the title's call ([`answer_now`]), and
/// their span. The builder's own store of a compacted size comes back with what shaders wrote,
/// frames later, by when the slot may hold the answer for another structure; and its size stage
/// can answer from a header the build stage had not stored yet (too small). Kept out of title
/// memory where it lands on a slot of ours.
static SLOTS: Mutex<std::collections::BTreeSet<u64>> = Mutex::new(std::collections::BTreeSet::new());
static SPAN: [AtomicU64; 2] = [AtomicU64::new(u64::MAX), AtomicU64::new(0)];

fn keep_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| post_early() && std::env::var_os("VICTORY_DXR_KEEP_ANSWERS").is_some_and(|v| v == "1"))
}

/// `VICTORY_SLOT_COPY_LATE=1` (with `VICTORY_DXR_POST_EARLY=1`): a title buffer copy out of an
/// answer slot ([`is_size_slot`]) is made once its list has run, behind the builder's answer, not
/// at submission (Prometheus 0.6 / Whiplash AMD #66, GPL-3.0: with the builder barrier, copies
/// longer than their target 56 of 975 -> 0).
fn slot_copy_late() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| post_early() && std::env::var_os("VICTORY_SLOT_COPY_LATE").is_some_and(|v| v == "1"))
}

/// Whether `len` bytes at `at` touch an answer slot of ours, with [`slot_copy_late`].
pub(crate) fn is_size_slot(at: u64, len: u64) -> bool {
    if len == 0 || len > 4096 || !slot_copy_late() {
        return false;
    }
    if at >= SPAN[1].load(Ordering::Relaxed) || at + len <= SPAN[0].load(Ordering::Relaxed) {
        return false;
    }
    SLOTS.lock().unwrap_or_else(|e| e.into_inner()).range(at.saturating_sub(7)..at + len).next().is_some()
}

fn note_slot(slot: u64) {
    if keep_on() || slot_copy_late() {
        SLOTS.lock().unwrap_or_else(|e| e.into_inner()).insert(slot);
        SPAN[0].fetch_min(slot, Ordering::Relaxed);
        SPAN[1].fetch_max(slot + 8, Ordering::Relaxed);
    }
}

fn free_slot(slot: u64) {
    if (keep_on() || slot_copy_late()) && slot < SPAN[1].load(Ordering::Relaxed) {
        SLOTS.lock().unwrap_or_else(|e| e.into_inner()).remove(&slot);
    }
}

/// Before what shaders wrote goes into title memory at `at` (`title` what was read there,
/// `merged` the same with their bytes in): the bytes of slots holding an answer of ours stay as
/// they are. `None` if `merged` is right as it is.
pub(crate) fn keep_answers(at: usize, title: &[u8], merged: &[u8]) -> Option<Vec<u8>> {
    if !keep_on() {
        return None;
    }
    let (from, to) = (at as u64, (at + merged.len().min(title.len())) as u64);
    if from >= SPAN[1].load(Ordering::Relaxed) || to <= SPAN[0].load(Ordering::Relaxed) {
        return None;
    }
    let slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    let mut kept: Option<Vec<u8>> = None;
    for &slot in slots.range(from.saturating_sub(7)..to) {
        let (a, b) = ((slot.max(from) - from) as usize, ((slot + 8).min(to) - from) as usize);
        if merged[a..b] == title[a..b] {
            continue;
        }
        kept.get_or_insert_with(|| merged.to_vec())[a..b].copy_from_slice(&title[a..b]);
    }
    kept
}

/// Stores `size` at title address `at` (a postbuild answer: 8 bytes), if that memory is there.
fn answer_now(at: u64, size: u64) {
    if at == 0 || !at.is_multiple_of(8) || !crate::texture::committed(at as *const u8, 8) {
        return;
    }
    // SAFETY: committed title memory of 8 aligned bytes the title gave as the answer's place; the
    // title's thread waits in this wrapper, and the load pass writes the same value later.
    unsafe { std::ptr::write_volatile(at as *mut u64, size) };
    static EARLY: AtomicU64 = AtomicU64::new(0);
    let n = EARLY.fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() || n.is_multiple_of(1000) {
        tracing::info!(n, size, "dxr decode: compacted sizes answered at the title's call (VICTORY_DXR_POST_EARLY)");
    }
}

/// (`VICTORY_DXR_NATIVE_BUILD`) At the builder's place in a title list: the load pass writing the
/// title's bottom level at `dest` from its inputs (and the postbuild answer), its box tree, then
/// the decode pass and the host's build of it as for the builder's.
fn record_native(host: &crate::host::HostList, dest: u64, n: Native, post: Option<u64>) -> bool {
    let Some(l) = crate::dxr_load::loader() else {
        COUNTS[NATIVE_FAILED].fetch_add(1, Ordering::Relaxed);
        return false;
    };
    let nodes = crate::dxr_load::nodes_with_tree(n.triangles);
    let bytes = u64::from(nodes) * 64;
    crate::memory::take(host, dest, bytes);
    let mut pages = crate::dxr_load::Pages::default();
    for &(start, len) in std::iter::once(&(dest, bytes)).chain(n.ranges.iter()).chain(post.map(|p| (p, 8)).iter()) {
        let ok = crate::memory::on_card(start, len, ARENAS).is_some_and(|(copies, table, missing)| (start != dest || missing == 0) && pages.add(start, &copies, &table));
        if !ok {
            COUNTS[NATIVE_FAILED].fetch_add(1, Ordering::Relaxed);
            return false;
        }
    }
    let table = pages.bytes();
    let Some((up, data, cap)) = upload_take(table.len().max(16) as u64) else {
        COUNTS[NATIVE_FAILED].fetch_add(1, Ordering::Relaxed);
        return false;
    };
    // SAFETY: a fresh mapping of at least that many bytes; an open list; the copies live, read
    // and written as the builder's dispatches use them.
    unsafe {
        std::ptr::copy_nonoverlapping(table.as_ptr(), data, table.len());
        let table_gpu = up.GetGPUVirtualAddress();
        host.list.ResourceBarrier(&[uav_barrier()]);
        for (k, g) in n.geometries.iter().enumerate() {
            let first = k == 0;
            crate::dxr_load::record(&host.list, l, &pages, table_gpu, dest, g, first.then_some(n.triangles), if first { post.map(|p| (p, bytes as u32)) } else { None });
        }
        host.list.ResourceBarrier(&[uav_barrier()]);
        crate::dxr_load::record_tree(&host.list, l, &pages, table_gpu, dest, n.triangles);
    }
    host.keep(&up);
    upload_give(up, data, cap);
    COUNTS[NATIVE].fetch_add(1, Ordering::Relaxed);
    // The decode pass reads it as it reads the builder's: lone leaves, one triangle each.
    record(host, Bottom { dest, nodes, triangles: n.triangles });
    true
}

// ---- The decode pass (Prometheus `hwrt/decode.rs`) ----

/// Copies of title memory one pass reads, at most.
pub(crate) const ARENAS: usize = 8;
pub(crate) const GROUP: u32 = 64;
/// Leaf nodes one pass decodes, at most.
const MOST_NODES: u32 = 65535 * GROUP;

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=8, b0), UAV(u0), UAV(u1), UAV(u2), UAV(u3), UAV(u4), UAV(u5), UAV(u6), UAV(u7), UAV(u8), SRV(t0), UAV(u9), UAV(u10)"
cbuffer Job : register(b0) {
    uint slots;   // threads: leaf nodes from the header's dword 13
    uint start;   // the structure's byte in its first page
    uint pages;   // entries of the page table
    uint base;    // its first host primitive's place in the identity buffers
    uint nodes_on; // 1: the node pointers' buffer is bound (u10)
    uint pad0; uint pad1; uint pad2;
};
RWByteAddressBuffer arena0 : register(u0);
RWByteAddressBuffer arena1 : register(u1);
RWByteAddressBuffer arena2 : register(u2);
RWByteAddressBuffer arena3 : register(u3);
RWByteAddressBuffer arena4 : register(u4);
RWByteAddressBuffer arena5 : register(u5);
RWByteAddressBuffer arena6 : register(u6);
RWByteAddressBuffer arena7 : register(u7);
RWByteAddressBuffer vertices : register(u8);
ByteAddressBuffer table : register(t0);
// The hit identity: 8 bytes a host primitive (object word, primitive index); 4 (title pointer).
RWByteAddressBuffer tris : register(u9);
RWByteAddressBuffer nodes : register(u10);

uint4 arena_load(uint slot, uint at) {
    [forcecase] switch (slot) {
        case 0: return arena0.Load4(at);
        case 1: return arena1.Load4(at);
        case 2: return arena2.Load4(at);
        case 3: return arena3.Load4(at);
        case 4: return arena4.Load4(at);
        case 5: return arena5.Load4(at);
        case 6: return arena6.Load4(at);
        case 7: return arena7.Load4(at);
        default: return uint4(0, 0, 0, 0);
    }
}

// 16 bytes at byte `offset` of the structure (16-aligned: never across a page).
bool load16(uint offset, out uint4 v) {
    uint a = start + offset;
    uint page = a >> 16;
    v = uint4(0, 0, 0, 0);
    if (page >= pages) return false;
    uint2 e = table.Load2(page * 8);
    if (e.x > 7) return false;
    v = arena_load(e.x, e.y + (a & 0xffff));
    return true;
}

void put(uint slot, uint3 a, uint3 b, uint3 c) {
    uint at = slot * 36;
    vertices.Store3(at, a);
    vertices.Store3(at + 12, b);
    vertices.Store3(at + 24, c);
}

void identity(uint slot, uint object, uint prim, uint pointer) {
    tris.Store2((base + slot) * 8, uint2(object, prim));
    if (nodes_on != 0) nodes.Store((base + slot) * 4, pointer);
}

uint3 vertex(uint w[16], uint v) {
    return uint3(w[3 * v], w[3 * v + 1], w[3 * v + 2]);
}

// Inside the header's bounds (1 % of them and 1 cm to spare), or finite where they do not read.
bool inside(float3 p, float3 lo, float3 hi, bool bounded) {
    if (!all(abs(p) < 1e30)) return false;
    float3 pad = 0.01 * (hi - lo) + 0.01;
    return !bounded || (all(p >= lo - pad) && all(p <= hi + pad));
}

// A triangle the title's walk could never reach or no ray can hit sensibly (not finite, outside
// its header's bounds, no area, an edge longer than the bounds' diagonal) becomes a zero-area
// point at one of its vertices that is inside, else the bounds' centre, else `empty`: still a
// primitive, so primitive n stays leaf n / 2 ("vertex explosions" ruled out).
void clean(inout uint3 a, inout uint3 b, inout uint3 c, float3 lo, float3 hi, bool bounded, uint3 empty) {
    float3 p = asfloat(a);
    float3 q = asfloat(b);
    float3 r = asfloat(c);
    bool ip = inside(p, lo, hi, bounded);
    bool iq = inside(q, lo, hi, bounded);
    bool ir = inside(r, lo, hi, bounded);
    bool bad = !(ip && iq && ir);
    if (!bad) {
        float3 e0 = q - p;
        float3 e1 = r - p;
        float3 e2 = r - q;
        float longest = max(dot(e0, e0), max(dot(e1, e1), dot(e2, e2)));
        float3 n = cross(e0, e1);
        bad = longest == 0.0 || dot(n, n) <= 1e-12 * longest * longest;
        if (bounded) {
            float3 d = hi - lo;
            bad = bad || longest > dot(d, d) * 1.0001 + 1e-4;
        }
    }
    if (bad) {
        uint3 at = ip ? a : (iq ? b : (ir ? c : (bounded ? asuint(0.5 * (lo + hi)) : empty)));
        a = at;
        b = at;
        c = at;
    }
}

// Triangle k (0 or 1) of the leaf: the vertex neither barycentric weighs, then I's, then J's.
void emit_triangle(uint w[16], uint k, uint slot, float3 lo, float3 hi, bool bounded, uint3 empty) {
    uint id = w[15] >> (8 * k);
    uint i = id & 3;
    uint j = (id >> 2) & 3;
    uint first = (3 - i - j) & 3;
    uint map = k == 0 ? 0x210 : 0x231;
    uint3 a = vertex(w, (map >> (4 * first)) & 0xf);
    uint3 b = vertex(w, (map >> (4 * i)) & 0xf);
    uint3 c = vertex(w, (map >> (4 * j)) & 0xf);
    clean(a, b, c, lo, hi, bounded, empty);
    put(slot, a, b, c);
}

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint n = id.x;
    if (n >= slots) return;
    uint4 h0; uint4 h1; uint4 h2; uint4 h3;
    bool ok = load16(0, h0);
    bool corner_ok = load16(16, h1);
    bool more = load16(32, h2);
    ok = load16(48, h3) && ok;
    // Empty slots sit at the bounds' corner (dwords 4-6), so they do not widen the host's bounds.
    float3 corner = asfloat(h1.xyz);
    if (!corner_ok || any(isnan(corner)) || any(isinf(corner))) corner = float3(0, 0, 0);
    uint3 empty = asuint(corner);
    float3 lo = asfloat(h1.xyz);
    float3 hi = float3(asfloat(h1.w), asfloat(h2.x), asfloat(h2.y));
    bool bounded = more && corner_ok && all(abs(lo) < 1e30) && all(abs(hi) < 1e30) && all(lo <= hi);
    uint count = h0.w;
    uint first = h3.y >> 6;
    uint node = first + n;
    // A version-6 bottom level (the bottom-level mark, not packed) with 64-aligned leaves.
    bool headed = ok && (h0.x & 0xFFFF) == 6 && ((h0.x >> 16) & 0x8100) == 0x8000;
    bool leaf = headed && (h3.y & 63) == 0 && n < count;
    uint w[16];
    [unroll] for (uint q = 0; q < 16; q++) w[q] = 0;
    if (leaf) {
        uint4 a; uint4 b; uint4 c; uint4 d;
        bool got = load16(node * 64, a);
        got = load16(node * 64 + 16, b) && got;
        got = load16(node * 64 + 32, c) && got;
        got = load16(node * 64 + 48, d) && got;
        w[0] = a.x; w[1] = a.y; w[2] = a.z; w[3] = a.w;
        w[4] = b.x; w[5] = b.y; w[6] = b.z; w[7] = b.w;
        w[8] = c.x; w[9] = c.y; w[10] = c.z; w[11] = c.w;
        w[12] = d.x; w[13] = d.y; w[14] = d.z; w[15] = d.w;
        leaf = got;
    }
    if (leaf) {
        emit_triangle(w, 0, 2 * n, lo, hi, bounded, empty);
        identity(2 * n, w[12], w[13], node << 3);
    } else {
        put(2 * n, empty, empty, empty);
        identity(2 * n, 0, 0, 0);
    }
    if (leaf && (w[12] & 0x80) != 0) {
        emit_triangle(w, 1, 2 * n + 1, lo, hi, bounded, empty);
        identity(2 * n + 1, w[12], w[14], (node << 3) | 1);
    } else {
        put(2 * n + 1, empty, empty, empty);
        identity(2 * n + 1, 0, 0, 0);
    }
}
"#;

struct Decoder {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

impl Decoder {
    fn new(device: &ID3D12Device5) -> Result<Self, String> {
        let bytes = crate::dxr_trace::compile(SOURCE, windows::core::w!("cs_6_5"))?;
        // SAFETY: the container holds the root signature too; both read during the calls.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &bytes).map_err(|e| format!("root signature: {e}"))?;
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                    ..Default::default()
                })
                .map_err(|e| format!("pipeline: {e}"))?;
            Ok(Self { root, pso })
        }
    }
}

// ---- The host's bottom levels (Prometheus `hwrt/host.rs`, cut down) ----

/// A host build's buffers and its place in the identity buffers, shared by the title addresses a
/// copy of the structure named (a clone, a compaction) and given back once none holds them: the
/// buffers wait out [`GRACE`] frames (title work in flight may read them), the identity range too
/// ([`crate::dxr_build::identity_free`]).
struct Bufs {
    result: ID3D12Resource,
    result_bytes: u64,
    scratch: ID3D12Resource,
    scratch_bytes: u64,
    vertices: ID3D12Resource,
    vertex_bytes: u64,
    base: u32,
    capacity: u32,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Bufs {}
// SAFETY: as above.
unsafe impl Sync for Bufs {}

impl Bufs {
    fn bytes(&self) -> u64 {
        self.result_bytes + self.scratch_bytes + self.vertex_bytes
    }
}

impl Drop for Bufs {
    fn drop(&mut self) {
        BYTES.fetch_sub(self.bytes(), Ordering::Relaxed);
        crate::dxr_build::identity_free(self.base, self.capacity);
        let frame = crate::frame::current();
        GRAVE.lock().unwrap_or_else(|e| e.into_inner()).push_back((frame, [self.result.clone(), self.scratch.clone(), self.vertices.clone()]));
    }
}

/// The VRAM the host builds of this path hold.
static BYTES: AtomicU64 = AtomicU64::new(0);
/// Buffers given back, with the frame.
static GRAVE: Mutex<VecDeque<(u64, [ID3D12Resource; 3])>> = Mutex::new(VecDeque::new());

/// (`VICTORY_DECODE_UPLOAD_POOL=1`) Upload buffers of the decode and load passes' tables, given
/// back after their list was recorded and taken again [`GRACE`] frames later (the card is done
/// with them by then): (frame given back, buffer, its mapping, its bytes). Without it each build
/// made a buffer of its own (a committed resource, made resident: a kernel allocation and a wait
/// for the paging fence on the recording thread, tens of builds a frame).
static UPLOADS: Mutex<VecDeque<(u64, ID3D12Resource, usize, u64)>> = Mutex::new(VecDeque::new());
/// The most buffers [`UPLOADS`] keeps.
const UPLOADS_MOST: usize = 4096;

fn upload_pool() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DECODE_UPLOAD_POOL").is_some_and(|v| v == "1"))
}

/// An upload buffer of at least `bytes`, mapped: one given back long enough ago, else a new one
/// (with the pool: of a power-of-two size, at least 64 KiB). Its bytes come back.
fn upload_take(bytes: u64) -> Option<(ID3D12Resource, *mut u8, u64)> {
    if upload_pool() {
        let frame = crate::frame::current();
        let mut pool = UPLOADS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = pool.iter().position(|(given, _, _, cap)| frame.saturating_sub(*given) > GRACE && *cap >= bytes) {
            let (_, buffer, data, cap) = pool.remove(i).expect("found");
            return Some((buffer, data as *mut u8, cap));
        }
    }
    let cap = if upload_pool() { bytes.max(64 << 10).next_power_of_two() } else { bytes };
    let (buffer, data) = crate::host::host().and_then(|h| h.upload_buffer(cap))?;
    Some((buffer, data, cap))
}

/// Gives an upload buffer back to the pool (with it; else it is let go with the list).
fn upload_give(buffer: ID3D12Resource, data: *mut u8, cap: u64) {
    if !upload_pool() {
        return;
    }
    let mut pool = UPLOADS.lock().unwrap_or_else(|e| e.into_inner());
    if pool.len() < UPLOADS_MOST {
        pool.push_back((crate::frame::current(), buffer, data as usize, cap));
    }
}

/// A title bottom level's host build (its buffers reused by a later build of the same address
/// that fits, while no copy shares them).
struct Entry {
    bufs: std::sync::Arc<Bufs>,
    builds: u32,
}

#[derive(Default)]
struct State {
    decoder: Option<Result<Decoder, String>>,
    entries: HashMap<u64, Entry>,
    /// The table of entries changed since [`crate::dxr_frame`] last published it.
    dirty: bool,
}

static STATE: std::sync::LazyLock<Mutex<State>> = std::sync::LazyLock::new(Mutex::default);

/// Frames a replaced buffer is kept for.
const GRACE: u64 = 32;

/// The VRAM the host's decoded bottom levels may take (`VICTORY_DXR_DECODE_MB`, default 2048).
fn budget() -> u64 {
    static MB: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MB.get_or_init(|| std::env::var("VICTORY_DXR_DECODE_MB").ok().and_then(|v| v.parse().ok()).unwrap_or(2048)) << 20
}

/// Counters since the start: bottom levels decoded and built, buffers reused, failures by why;
/// written by the native build, left to the builder, the native build's failures, copies shared.
static COUNTS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];
const BUILT: usize = 0;
const REUSED: usize = 1;
const NO_DESCS: usize = 2;
const NO_SIZE: usize = 3;
const NO_LIST: usize = 4;
const NO_PAGES: usize = 5;
const OVER_BUDGET: usize = 6;
const NO_IDENTITY: usize = 7;
const FAILED: usize = 8;
const NATIVE: usize = 9;
const NATIVE_KEPT: usize = 10;
const NATIVE_FAILED: usize = 11;
const SHARED: usize = 12;

/// The line's counters (see [`COUNTS`]); and the entries and their MB.
pub(crate) fn counts() -> ([u64; 13], usize, u64) {
    let s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    (COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed)), s.entries.len(), BYTES.load(Ordering::Relaxed) >> 20)
}

/// Whether the title bottom level at `address` has a host build of this path.
pub(crate) fn has(address: u64) -> bool {
    on() && STATE.lock().unwrap_or_else(|e| e.into_inner()).entries.contains_key(&address)
}

/// The decoded bottom levels for the same-frame top level's table: (title address, host
/// address, first triangle in the identity buffers), when they changed since the last call (or
/// `always`).
pub(crate) fn entries(always: bool) -> Option<Vec<(u64, u64, u32)>> {
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !std::mem::take(&mut s.dirty) && !always {
        return None;
    }
    let leave_out = no_dynamic();
    // SAFETY: live buffers.
    Some(
        s.entries
            .iter()
            .map(|(&t, e)| (t, if leave_out && e.builds > 1 { 0 } else { unsafe { e.bufs.result.GetGPUVirtualAddress() } }, e.bufs.base))
            .collect(),
    )
}

/// (Diagnostics) `VICTORY_DXR_NO_DYNAMIC=1`: bottom levels the title built more than once (its
/// animated ones: characters, rebuilt every frame) take no host address in the table, so their
/// instances are inactive in the same-frame top level: whether their host builds are what darkens
/// the ray-traced light near them.
fn no_dynamic() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DXR_NO_DYNAMIC").is_some_and(|v| v == "1"))
}

fn card_buffer(device: &ID3D12Device5, bytes: u64, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    crate::dxr_build::buffer(device, D3D12_HEAP_TYPE_DEFAULT, bytes.max(256), state).ok()
}

pub(crate) fn uav_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
    }
}

/// At the builder's place in a title list: the decode pass over the bottom level `b` and the
/// host's build of it. Whether anything was recorded (the title's state is then set again).
fn record(host: &crate::host::HostList, b: Bottom) -> bool {
    let Some(device) = crate::host::host().and_then(|h| h.device.cast::<ID3D12Device5>().ok()) else { return false };
    let Ok(list4) = host.list.cast::<ID3D12GraphicsCommandList4>() else { return false };
    let Some((arenas, table, missing)) = crate::memory::on_card(b.dest, u64::from(b.nodes) * 64, ARENAS) else {
        COUNTS[NO_PAGES].fetch_add(1, Ordering::Relaxed);
        return false;
    };
    let _ = missing;
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let s = &mut *guard;
    if s.decoder.is_none() {
        let made = Decoder::new(&device);
        if let Err(e) = &made {
            tracing::warn!("dxr decode: the pass cannot be made: {e} (VICTORY_DXR_DECODE=1)");
        }
        s.decoder = Some(made);
    }
    let frame = crate::frame::current();
    {
        let mut grave = GRAVE.lock().unwrap_or_else(|e| e.into_inner());
        while grave.front().is_some_and(|(f, _)| frame.saturating_sub(*f) > GRACE) {
            grave.pop_front();
        }
    }
    let slots = b.triangles;
    let primitives = 2 * slots;
    let vertex_bytes = u64::from(primitives) * 36;
    let geometry = D3D12_RAYTRACING_GEOMETRY_DESC {
        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
        Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                Transform3x4: 0,
                IndexFormat: DXGI_FORMAT_UNKNOWN,
                VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                IndexCount: 0,
                VertexCount: 3 * primitives,
                IndexBuffer: 0,
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: 0, StrideInBytes: 12 },
            },
        },
    };
    // A first build fast-trace; a bottom level built again (the title's dynamic ones, every
    // frame) fast-build.
    let again = s.entries.get(&b.dest).is_some_and(|e| e.builds > 0);
    let flags = if again {
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD
    } else {
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE
    };
    let mut inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
        Flags: flags,
        NumDescs: 1,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: &geometry },
    };
    let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: inputs naming a live description.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info) };
    // Its own buffers again where no copy shares them and they fit.
    let fits = |e: &Entry| {
        let b = &e.bufs;
        std::sync::Arc::strong_count(&e.bufs) == 1
            && b.result_bytes >= info.ResultDataMaxSizeInBytes
            && b.scratch_bytes >= info.ScratchDataSizeInBytes
            && b.vertex_bytes >= vertex_bytes
            && b.capacity >= primitives
    };
    let reuse = s.entries.get(&b.dest).is_some_and(fits);
    if reuse {
        COUNTS[REUSED].fetch_add(1, Ordering::Relaxed);
    } else {
        let need = info.ResultDataMaxSizeInBytes + info.ScratchDataSizeInBytes + vertex_bytes;
        let freed = s.entries.get(&b.dest).filter(|e| std::sync::Arc::strong_count(&e.bufs) == 1).map_or(0, |e| e.bufs.bytes());
        if BYTES.load(Ordering::Relaxed).saturating_sub(freed) + need > budget() {
            COUNTS[OVER_BUDGET].fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let place = crate::dxr_build::identity_room(&device, primitives, true, true).map(|(_, _, first)| (first, primitives));
        let Some((base, capacity)) = place else {
            COUNTS[NO_IDENTITY].fetch_add(1, Ordering::Relaxed);
            return false;
        };
        let (Some(result), Some(scratch), Some(vertices)) = (
            card_buffer(&device, info.ResultDataMaxSizeInBytes, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE),
            card_buffer(&device, info.ScratchDataSizeInBytes, D3D12_RESOURCE_STATE_COMMON),
            card_buffer(&device, vertex_bytes, D3D12_RESOURCE_STATE_COMMON),
        ) else {
            COUNTS[FAILED].fetch_add(1, Ordering::Relaxed);
            return false;
        };
        let builds = s.entries.get(&b.dest).map_or(0, |e| e.builds);
        let new = Bufs {
            result,
            result_bytes: info.ResultDataMaxSizeInBytes,
            scratch,
            scratch_bytes: info.ScratchDataSizeInBytes,
            vertices,
            vertex_bytes,
            base,
            capacity,
        };
        BYTES.fetch_add(new.bytes(), Ordering::Relaxed);
        // (The old one, if no copy holds it, is given back as it drops.)
        s.entries.insert(b.dest, Entry { bufs: std::sync::Arc::new(new), builds });
        s.dirty = true;
    }
    let (tris, nodes) = crate::dxr_build::identity_buffers().map_or((None, None), |(t, n)| (Some(t), n));
    let (Some(tris), Some(Ok(decoder))) = (tris, s.decoder.as_ref()) else {
        COUNTS[FAILED].fetch_add(1, Ordering::Relaxed);
        return false;
    };
    let Some((up, data, cap)) = upload_take(table.len().max(16) as u64) else {
        COUNTS[FAILED].fetch_add(1, Ordering::Relaxed);
        return false;
    };
    // SAFETY: a fresh mapping of at least that many bytes.
    unsafe { std::ptr::copy_nonoverlapping(table.as_ptr(), data, table.len()) };
    let entry = s.entries.get_mut(&b.dest).expect("just placed");
    entry.builds += 1;
    let e = entry.bufs.clone();
    // SAFETY: live buffers.
    let (vertex_gpu, result_gpu, scratch_gpu, table_gpu, tris_gpu) = unsafe {
        (e.vertices.GetGPUVirtualAddress(), e.result.GetGPUVirtualAddress(), e.scratch.GetGPUVirtualAddress(), up.GetGPUVirtualAddress(), tris.GetGPUVirtualAddress())
    };
    let nodes_gpu = nodes.as_ref().map(|n| {
        // SAFETY: a live buffer.
        unsafe { n.GetGPUVirtualAddress() }
    });
    let constants = [slots, (b.dest & 0xffff) as u32, (table.len() / 8) as u32, e.base, u32::from(nodes_gpu.is_some()), 0, 0, 0];
    let mut geometry = geometry;
    // (The union's triangle form, set above; writing a field needs no unsafe.)
    geometry.Anonymous.Triangles.VertexBuffer.StartAddress = vertex_gpu;
    inputs.Anonymous.pGeometryDescs = &geometry;
    // The vertex buffer in this list: first used in its common state (the pass's view promotes
    // it); after a build in the same list it was left readable.
    let fresh = host.first_use(vertex_gpu as usize ^ 0x5157_0000_0000_0000);
    // SAFETY: an open list; live buffers of the sizes the prebuild info and the job name, kept
    // with the list below.
    unsafe {
        let list = &host.list;
        // The builder's stores, and an earlier build's reading, first.
        list.ResourceBarrier(&[uav_barrier()]);
        if !fresh {
            list.ResourceBarrier(&[crate::host::transition(&e.vertices, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        }
        list.SetComputeRootSignature(&decoder.root);
        list.SetPipelineState(&decoder.pso);
        list.SetComputeRoot32BitConstants(0, 8, constants.as_ptr().cast(), 0);
        for k in 0..ARENAS {
            // An unused slot names one that is (never read: no table entry has it).
            list.SetComputeRootUnorderedAccessView(1 + k as u32, arenas.get(k).or(arenas.first()).copied().unwrap_or(vertex_gpu));
        }
        list.SetComputeRootUnorderedAccessView(1 + ARENAS as u32, vertex_gpu);
        list.SetComputeRootShaderResourceView(2 + ARENAS as u32, table_gpu);
        list.SetComputeRootUnorderedAccessView(3 + ARENAS as u32, tris_gpu);
        list.SetComputeRootUnorderedAccessView(4 + ARENAS as u32, nodes_gpu.unwrap_or(tris_gpu));
        list.Dispatch(slots.div_ceil(GROUP), 1, 1);
        list.ResourceBarrier(&[
            uav_barrier(),
            crate::host::transition(&e.vertices, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
        ]);
        list4.BuildRaytracingAccelerationStructure(
            &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: result_gpu,
                Inputs: inputs,
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: scratch_gpu,
            },
            None,
        );
        list.ResourceBarrier(&[uav_barrier()]);
    }
    host.keep(&up);
    upload_give(up, data, cap);
    host.keep(&e.vertices);
    host.keep(&e.result);
    host.keep(&e.scratch);
    host.keep(&tris);
    if let Some(n) = &nodes {
        host.keep(n);
    }
    COUNTS[BUILT].fetch_add(1, Ordering::Relaxed);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(dest: u64, top: bool, flags: u32, count: u32, descs: u64) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend(dest.to_le_bytes());
        b.extend(u32::from(!top).to_le_bytes());
        b.extend(flags.to_le_bytes());
        b.extend(count.to_le_bytes());
        b.extend(0u32.to_le_bytes());
        b.extend(descs.to_le_bytes());
        b.extend(0u64.to_le_bytes());
        b.extend(0x1_dc00_0000u64.to_le_bytes());
        b.extend([0u8; ELEMENT_BYTES - BUILD_DESC_BYTES]);
        b
    }

    #[test]
    fn a_bottom_level_build_description_parses() {
        let e = element(0x7_4015_e100, false, 4, 2, 0x1_0000_0000);
        assert_eq!(e.len(), ELEMENT_BYTES);
        let d = BuildDesc::parse(&e).unwrap();
        assert_eq!(d.dest, 0x7_4015_e100);
        assert!(!d.inputs.top && d.inputs.count == 2 && !d.inputs.pointers);
        assert!(d.plausible());
        // An update without a source is not.
        let u = BuildDesc::parse(&element(0x7_4015_e100, false, PERFORM_UPDATE, 2, 0x1_0000_0000)).unwrap();
        assert!(!u.plausible());
    }

    #[test]
    fn geometry_counts_its_triangles() {
        let mut g = vec![0u8; GEOMETRY_DESC_BYTES];
        g[16..20].copy_from_slice(&42u32.to_le_bytes()); // R32_UINT indices
        g[24..28].copy_from_slice(&300u32.to_le_bytes());
        g[28..32].copy_from_slice(&120u32.to_le_bytes());
        assert_eq!(Geometry::parse(&g).unwrap().triangles(), 100);
        g[16..20].copy_from_slice(&0u32.to_le_bytes()); // no index buffer: the vertices
        assert_eq!(Geometry::parse(&g).unwrap().triangles(), 40);
    }

    #[test]
    fn the_key_ignores_addresses_but_not_counts() {
        let i = Inputs { top: false, flags: 4, count: 1, pointers: false, descs: 0x1000 };
        let g = |n| Geometry::Triangles { flags: 1, index_format: 42, vertex_format: 2, indices: n, vertices: 9, transform: 0, index_buffer: 0x10, vertex_buffer: 0x20, vertex_stride: 12 };
        let j = Inputs { descs: 0x2000, ..i };
        assert_eq!(i.key(&[g(30)]), j.key(&[g(30)]));
        assert_ne!(i.key(&[g(30)]), i.key(&[g(33)]));
    }

    #[test]
    fn the_pass_compiles() {
        crate::dxr_trace::compile(SOURCE, windows::core::w!("cs_6_5")).unwrap();
    }
}
