//! (#127 DXR-2, second part) The host build of one bottom-level structure
//! from a title's triangle list (`dilih_shader::bvh::triangle_list`).
//! [`Builder`]: the game path's (`DILIH_DXR=1`) builds, on a queue of their own.

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

/// A built bottom level: what the top level names and the VRAM it holds.
pub(crate) struct Blas {
    pub(crate) result: ID3D12Resource,
    /// The result's GPU address, for the instance descriptions.
    pub(crate) address: u64,
    /// The result's size, for the VRAM count.
    pub(crate) bytes: u64,
    pub(crate) triangles: u32,
}

/// What the list reads while it runs (scratch, vertex upload): drop it after the list's fence.
pub(crate) type Pending = [ID3D12Resource; 2];

pub(crate) fn buffer(device: &ID3D12Device5, heap: D3D12_HEAP_TYPE, bytes: u64, state: D3D12_RESOURCE_STATES) -> windows::core::Result<ID3D12Resource> {
    let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        // Upload and readback heaps take no UAV flag; the build writes result and scratch as UAVs.
        Flags: if heap == D3D12_HEAP_TYPE_DEFAULT { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation; committed buffers are 64 KiB aligned (the structures need 256).
    unsafe { device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }?;
    let made = made.ok_or_else(windows::core::Error::empty)?;
    crate::host::vidbook::book(device, &made, crate::host::vidbook::Kind::DxrBuild);
    Ok(made)
}

/// Records the build of `vertices` (non-indexed, opaque) on `list`, then a UAV
/// barrier on the result. No triangles: `Ok(None)` (D3D12 takes no empty geometry).
pub(crate) fn build_blas(
    device: &ID3D12Device5,
    list: &ID3D12GraphicsCommandList4,
    vertices: &[[[f32; 3]; 3]],
) -> windows::core::Result<Option<(Blas, Pending)>> {
    if vertices.is_empty() {
        return Ok(None);
    }
    let too_many = || windows::core::Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG);
    let triangles = u32::try_from(vertices.len()).map_err(|_| too_many())?;
    let vertex_count = triangles.checked_mul(3).ok_or_else(too_many)?;
    let upload = upload(device, vertices)?;
    let geometry = D3D12_RAYTRACING_GEOMETRY_DESC {
        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
        Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                Transform3x4: 0,
                IndexFormat: DXGI_FORMAT_UNKNOWN,
                VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                IndexCount: 0,
                VertexCount: vertex_count,
                IndexBuffer: 0,
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                    // SAFETY: a live buffer.
                    StartAddress: unsafe { upload.GetGPUVirtualAddress() },
                    StrideInBytes: 12,
                },
            },
        },
    };
    let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
        // Compacted at the builder's next run ([`Sizes`]).
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE
            | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION,
        NumDescs: 1,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: &raw const geometry },
    };
    let (result, address, bytes, scratch) = record(device, list, &inputs)?;
    Ok(Some((Blas { result, address, bytes, triangles }, [scratch, upload])))
}

/// A built top level: `instances` over the host's bottom levels.
pub(crate) struct Tlas {
    pub(crate) result: ID3D12Resource,
    pub(crate) address: u64,
    pub(crate) bytes: u64,
    pub(crate) instances: u32,
}

/// (#127, `DILIH_DXR_SPLICE`) The address of the last top level whose run is known finished, for
/// title programs a splice traces through (`dilih_shader::emit::SLOT_DXR_TLAS`); 0 for none.
static PUBLISHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// See [`PUBLISHED`].
pub(crate) fn published() -> u64 {
    PUBLISHED.load(std::sync::atomic::Ordering::Acquire)
}

/// (#127, hit identity) Triangles the triangle buffer holds (8 bytes each: 64 MiB): what spliced
/// traces clamp their reads to (dilih_shader's `TRIS`).
const TRIS: u32 = dilih_shader::emit::DXR_TRIS;

/// The triangle buffer's address once made (0 before): what a spliced trace reads a hit
/// triangle's object word and primitive index from (`dilih_shader::emit::SLOT_DXR_TRIS`).
static TRIS_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// (#127, candidate stream, `DILIH_DXR_STREAM`) The buffer of title triangle node pointers,
/// one per triangle of the triangle buffer (same places), once made (0 before).
static NODES_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether the builder keeps each triangle's title node pointer (`DILIH_DXR_STREAM=1`): a
/// candidate stream names the hit triangle to the title's own code by it (32 MiB of VRAM).
fn stream_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("DILIH_DXR_STREAM"))
}

/// (#127, hit identity) The triangle buffer and the node pointers' buffer (made once asked),
/// shared by the builder's bottom levels, placed from the start up ([`Builder`]), and the
/// decode pass's ([`crate::dxr_decode`]), placed from the end down: triangles used at each end.
struct Identity {
    tris: ID3D12Resource,
    nodes: Option<ID3D12Resource>,
    low: u32,
    high: u32,
    /// (The end's ranges given back: free (first, triangles), and waiting out the grace with the
    /// frame they were given back in: title work in flight may still read them.)
    free: Vec<(u32, u32)>,
    waiting: std::collections::VecDeque<(u64, u32, u32)>,
}

/// Gives the end's range `[first, first + n)` back ([`identity_room`] places there again once
/// [`GRACE`] frames have passed).
pub(crate) fn identity_free(first: u32, n: u32) {
    if let Some(id) = IDENTITY.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        id.waiting.push_back((crate::frame::current(), first, n));
    }
}

static IDENTITY: std::sync::Mutex<Option<Identity>> = std::sync::Mutex::new(None);

/// The identity buffers (made at the first call; the node pointers' too where `nodes`), and
/// room for `n` triangles from the start (`high`: from the end): their first triangle, `None`
/// when made but full, or not made.
pub(crate) fn identity_room(device: &ID3D12Device5, n: u32, nodes: bool, high: bool) -> Option<(ID3D12Resource, Option<ID3D12Resource>, u32)> {
    let mut g = IDENTITY.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        let tris = buffer(device, D3D12_HEAP_TYPE_DEFAULT, u64::from(TRIS) * 8, D3D12_RESOURCE_STATE_COMMON).ok()?;
        // SAFETY: a live buffer.
        TRIS_AT.store(unsafe { tris.GetGPUVirtualAddress() }, std::sync::atomic::Ordering::Release);
        *g = Some(Identity { tris, nodes: None, low: 0, high: TRIS, free: Vec::new(), waiting: Default::default() });
    }
    let id = g.as_mut()?;
    if nodes && id.nodes.is_none() {
        let made = buffer(device, D3D12_HEAP_TYPE_DEFAULT, u64::from(TRIS) * 4, D3D12_RESOURCE_STATE_COMMON).ok()?;
        // SAFETY: a live buffer.
        NODES_AT.store(unsafe { made.GetGPUVirtualAddress() }, std::sync::atomic::Ordering::Release);
        id.nodes = Some(made);
    }
    if n == 0 {
        return None;
    }
    if high {
        let now = crate::frame::current();
        while id.waiting.front().is_some_and(|w| now.saturating_sub(w.0) > GRACE as u64) {
            let (_, f, k) = id.waiting.pop_front().expect("just looked");
            id.free.push((f, k));
        }
        // The smallest free range that fits, the rest of it kept free.
        if let Some(at) = id.free.iter().enumerate().filter(|(_, r)| r.1 >= n).min_by_key(|(_, r)| r.1).map(|(k, _)| k) {
            let (f, k) = id.free.swap_remove(at);
            if k > n {
                id.free.push((f + n, k - n));
            }
            return Some((id.tris.clone(), id.nodes.clone(), f));
        }
    }
    if id.high - id.low < n {
        return None;
    }
    let first = if high {
        id.high -= n;
        id.high
    } else {
        id.low += n;
        id.low - n
    };
    Some((id.tris.clone(), id.nodes.clone(), first))
}

/// The identity buffers once made: the triangle buffer and the node pointers' (if made).
pub(crate) fn identity_buffers() -> Option<(ID3D12Resource, Option<ID3D12Resource>)> {
    IDENTITY.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|i| (i.tris.clone(), i.nodes.clone()))
}

/// See [`NODES_AT`]; the triangle buffer's small stand-in before it is made.
pub(crate) fn nodes_at() -> u64 {
    match NODES_AT.load(std::sync::atomic::Ordering::Acquire) {
        0 => tris_at(),
        at => at,
    }
}

/// See [`TRIS_AT`]; before the builder has made it, a small zeroed buffer of its own (no ray hits
/// then, and a miss reads triangle 0): a root view at address 0 would be read anyway (run D32:
/// the device was removed during loading).
pub(crate) fn tris_at() -> u64 {
    match TRIS_AT.load(std::sync::atomic::Ordering::Acquire) {
        0 => {
            static SMALL: std::sync::OnceLock<Option<ID3D12Resource>> = std::sync::OnceLock::new();
            SMALL
                .get_or_init(|| {
                    use windows::core::Interface;
                    let device = crate::host::host()?.device.cast::<ID3D12Device5>().ok()?;
                    buffer(&device, D3D12_HEAP_TYPE_DEFAULT, 1 << 16, D3D12_RESOURCE_STATE_COMMON).ok()
                })
                .as_ref()
                // SAFETY: a live buffer.
                .map_or(0, |b| unsafe { b.GetGPUVirtualAddress() })
        }
        at => at,
    }
}

/// Builder runs a replaced result is kept for (see `Builder::graveyard`): runs come with the
/// mirror's lines (seconds apart), or each frame with `DILIH_DXR_SPLICE`: 32 frames is still
/// many more than the title's frames in flight.
const GRACE: usize = 32;

/// Records the build of a top level from instance descriptions (64 bytes
/// each, bottom levels already the host's addresses), then a UAV barrier.
/// None: `Ok(None)`.
pub(crate) fn build_tlas(
    device: &ID3D12Device5,
    list: &ID3D12GraphicsCommandList4,
    descs: &[[u64; 8]],
) -> windows::core::Result<Option<(Tlas, Pending)>> {
    if descs.is_empty() {
        return Ok(None);
    }
    let instances = u32::try_from(descs.len()).map_err(|_| windows::core::Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG))?;
    let upload = upload(device, descs)?;
    let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
        NumDescs: instances,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        // SAFETY: a live buffer (committed: 16-byte aligned as the descriptions need).
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: unsafe { upload.GetGPUVirtualAddress() } },
    };
    let (result, address, bytes, scratch) = record(device, list, &inputs)?;
    Ok(Some((Tlas { result, address, bytes, instances }, [scratch, upload])))
}

/// An upload buffer holding `data`, written once before the list runs.
pub(crate) fn upload<T: Copy>(device: &ID3D12Device5, data: &[T]) -> windows::core::Result<ID3D12Resource> {
    let size = size_of_val(data);
    let upload = buffer(device, D3D12_HEAP_TYPE_UPLOAD, size as u64, D3D12_RESOURCE_STATE_GENERIC_READ)?;
    // SAFETY: a mapped upload buffer of `size` bytes.
    unsafe {
        let mut at = std::ptr::null_mut();
        upload.Map(0, None, Some(&mut at))?;
        std::ptr::copy_nonoverlapping(data.as_ptr().cast::<u8>(), at.cast::<u8>(), size);
        upload.Unmap(0, None);
    }
    Ok(upload)
}

/// Sizes, makes the result and scratch, and records the build of `inputs`
/// and a UAV barrier on the result: (result, its address, its size, scratch).
fn record(
    device: &ID3D12Device5,
    list: &ID3D12GraphicsCommandList4,
    inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
) -> windows::core::Result<(ID3D12Resource, u64, u64, ID3D12Resource)> {
    let mut sizes = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: `inputs` and what it points at are alive for the call.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(inputs, &mut sizes) };
    let bytes = aligned(sizes.ResultDataMaxSizeInBytes);
    if bytes == 0 {
        return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
    }
    let result = buffer(device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE)?;
    let scratch = buffer(device, D3D12_HEAP_TYPE_DEFAULT, aligned(sizes.ScratchDataSizeInBytes.max(1)), D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
    // SAFETY: live buffers.
    let (address, scratch_address) = unsafe { (result.GetGPUVirtualAddress(), scratch.GetGPUVirtualAddress()) };
    let build = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
        DestAccelerationStructureData: address,
        Inputs: *inputs,
        SourceAccelerationStructureData: 0,
        ScratchAccelerationStructureData: scratch_address,
    };
    // SAFETY: an open list; the buffers outlive its run via the caller's
    // structure and `Pending`; the barrier borrows `result` (transmute_copy:
    // no reference taken, none dropped).
    unsafe {
        list.BuildRaytracingAccelerationStructure(&build, None);
        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: std::mem::transmute_copy(&result),
                }),
            },
        }]);
    }
    Ok((result, address, bytes, scratch))
}

/// The compacted sizes of the bottom levels a run built, read once it is done.
struct Sizes {
    _written: ID3D12Resource,
    back: ID3D12Resource,
    /// (title address, the result's GPU address) per size, in order.
    of: Vec<(u64, u64)>,
}

impl Sizes {
    /// Records the sizes of the results at `of` (built, behind their UAV
    /// barriers) and their copy to a readback buffer.
    fn record(device: &ID3D12Device5, list: &ID3D12GraphicsCommandList4, of: Vec<(u64, u64)>) -> windows::core::Result<Self> {
        let bytes = 8 * of.len() as u64;
        let written = buffer(device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
        let back = buffer(device, D3D12_HEAP_TYPE_READBACK, bytes, D3D12_RESOURCE_STATE_COPY_DEST)?;
        let sources: Vec<u64> = of.iter().map(|&(_, at)| at).collect();
        // SAFETY: an open list; `Sizes` keeps both buffers until the run is done.
        unsafe {
            list.EmitRaytracingAccelerationStructurePostbuildInfo(
                &D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                    DestBuffer: written.GetGPUVirtualAddress(),
                    InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
                },
                &sources,
            );
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(&written),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    }),
                },
            }]);
            list.CopyResource(&back, &written);
        }
        Ok(Self { _written: written, back, of })
    }

    /// (title address, result address, compacted bytes) of a run that is done.
    fn read(&self) -> windows::core::Result<Vec<(u64, u64, u64)>> {
        // SAFETY: a readback buffer of one u64 per entry, written by the run.
        unsafe {
            let mut at = std::ptr::null_mut();
            self.back.Map(0, None, Some(&mut at))?;
            let sizes = std::slice::from_raw_parts(at.cast::<u64>(), self.of.len()).to_vec();
            self.back.Unmap(0, None);
            Ok(self.of.iter().zip(sizes).map(|(&(title, at), n)| (title, at, n)).collect())
        }
    }
}

/// Bytes of title structures copied from the card's copies of title memory
/// in a run, read once it is done.
struct Fetch {
    back: ID3D12Resource,
    /// The copies read from, kept until the run is done.
    _from: Vec<ID3D12Resource>,
    /// (title address, bytes) per structure, in order.
    of: Vec<(u64, u64)>,
}

/// A part of a structure: the copy holding it, the offset there, the bytes.
pub(crate) type Piece = (ID3D12Resource, u64, u64);

impl Fetch {
    /// Records the copy of each structure's pieces, one after the other, into
    /// a readback buffer. The copies are buffers in the common state that
    /// the host's lists use too: this queue's copy promotes them to a copy
    /// source on its own, and buffers may be read on one queue while another
    /// writes them (no transition here that the other queue would see).
    fn record(device: &ID3D12Device5, list: &ID3D12GraphicsCommandList4, of: Vec<(u64, Vec<Piece>)>) -> windows::core::Result<Self> {
        let bytes: u64 = of.iter().flat_map(|(_, p)| p).map(|p| p.2).sum();
        let back = buffer(device, D3D12_HEAP_TYPE_READBACK, bytes.max(1), D3D12_RESOURCE_STATE_COPY_DEST)?;
        let (mut at, mut from, mut sizes) = (0, Vec::new(), Vec::new());
        for (address, pieces) in of {
            sizes.push((address, pieces.iter().map(|p| p.2).sum()));
            for (copy, offset, len) in pieces {
                // SAFETY: an open list; `_from` and `back` live until the run is done.
                unsafe { list.CopyBufferRegion(&back, at, &copy, offset, len) };
                at += len;
                from.push(copy);
            }
        }
        Ok(Self { back, _from: from, of: sizes })
    }

    /// (title address, its bytes) of a run that is done.
    fn read(&self) -> windows::core::Result<Vec<(u64, Vec<u8>)>> {
        let total: u64 = self.of.iter().map(|o| o.1).sum();
        // SAFETY: a readback buffer of `total` bytes, written by the run.
        let all = unsafe {
            let mut at = std::ptr::null_mut();
            self.back.Map(0, None, Some(&mut at))?;
            let all = std::slice::from_raw_parts(at.cast::<u8>(), total as usize).to_vec();
            self.back.Unmap(0, None);
            all
        };
        let mut at = 0;
        Ok(self.of.iter().map(|&(address, n)| {
            at += n as usize;
            (address, all[at - n as usize..at].to_vec())
        }).collect())
    }
}

fn aligned(bytes: u64) -> u64 {
    bytes.next_multiple_of(u64::from(D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BYTE_ALIGNMENT))
}

/// Records the compacting copy of `blas` into a buffer of `size` bytes and a
/// UAV barrier on it. The caller keeps the old result until the run is done.
fn compact(device: &ID3D12Device5, list: &ID3D12GraphicsCommandList4, blas: &Blas, size: u64) -> windows::core::Result<Blas> {
    let bytes = aligned(size);
    let result = buffer(device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE)?;
    // SAFETY: an open list; both results live until the run is done.
    let address = unsafe {
        let address = result.GetGPUVirtualAddress();
        list.CopyRaytracingAccelerationStructure(address, blas.address, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT);
        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::transmute_copy(&result) }),
            },
        }]);
        address
    };
    Ok(Blas { result, address, bytes, triangles: blas.triangles })
}

/// Bottom levels, and a top level over them, built on a direct queue of
/// their own: nothing of the title's waits on them yet (nothing traced).
pub(crate) struct Builder {
    device: ID3D12Device5,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList4,
    fence: ID3D12Fence,
    /// The last value signalled, and what that run still reads.
    signalled: u64,
    pending: Vec<Pending>,
    /// Results replaced in the last run (compacted or rebuilt), kept until it is done.
    retired: Vec<ID3D12Resource>,
    /// (#127, `DILIH_DXR_SPLICE`) Results replaced in the last [`GRACE`] runs (bottom levels and
    /// top levels): a published top level ([`published`]) may still be traced by title work in
    /// flight on another queue, naming them.
    graveyard: std::collections::VecDeque<Vec<ID3D12Resource>>,
    /// (#127) The table of built bottom levels changed (a new one, a compaction): published at
    /// the start of the next run, once what it names is whole.
    table_stale: bool,
    /// (#127, hit identity) Each built bottom level's first triangle in the identity buffers
    /// ([`identity_room`]: 8 bytes a triangle, its node's dword at byte 48 and its primitive
    /// index; with `DILIH_DXR_STREAM` its title node pointer too), by title address.
    bases: std::collections::HashMap<u64, u32>,
    /// The compacted sizes of the last run's new bottom levels.
    sizes: Option<Sizes>,
    /// Bottom levels compacted, and the bytes that saved, in all.
    pub(crate) compacted: (u64, u64),
    /// The built ones by the title's address.
    pub(crate) built: std::collections::HashMap<u64, Blas>,
    /// The last top level built, kept until the next replaces it.
    pub(crate) top: Option<Tlas>,
    /// The shadow ray query kernel (DXR-3), or why there is none; nothing dispatches it yet.
    pub(crate) query: Result<crate::dxr_trace::Shadows, String>,
    /// The self-check rays of the last run, read once it is done.
    check: Option<crate::dxr_trace::Check>,
    /// The last self-check read: (hit, rays).
    pub(crate) checked: Option<(u32, u32)>,
    /// The structures the last run copied from the card, read once it is done.
    fetch: Option<Fetch>,
    /// Structures whose copy from the card failed (recorded, run or read), not yet counted.
    pub(crate) lost: u64,
}

impl Builder {
    /// `None` where the device has no `ID3D12Device5`.
    pub(crate) fn new(device: &ID3D12Device) -> Option<Self> {
        let make = || -> windows::core::Result<Self> {
            use windows::core::Interface;
            let device: ID3D12Device5 = device.cast()?;
            // SAFETY: plain creation; the list starts closed so `build` can reset it.
            unsafe {
                let queue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })?;
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                let list: ID3D12GraphicsCommandList4 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                list.Close()?;
                let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
                let query = crate::dxr_trace::Shadows::new(&device);
                Ok(Self { device, queue, allocator, list, fence, signalled: 0, pending: Vec::new(), retired: Vec::new(), graveyard: Default::default(), table_stale: false, bases: Default::default(), sizes: None, compacted: (0, 0), built: Default::default(), top: None, query, check: None, checked: None, fetch: None, lost: 0 })
            }
        };
        make().inspect_err(|e| tracing::info!("dxr: no host builds ({e})")).ok()
    }

    /// Builds each `(address, triangles)` in one list, then (with
    /// `instances`) a top level of those whose bottom level is built, named
    /// by the host's address, and `rays` (each for a bottom level) traced
    /// through it, those whose bottom level is built (a self-check, read at
    /// the next call), and the `fetch` pieces of structures copied from the
    /// card ([`Builder::fetched`] once done). `None` while the last run is
    /// still on the card (try again later); else `(built, failed)`.
    pub(crate) fn build<'a>(
        &mut self,
        lists: impl IntoIterator<Item = (u64, &'a [[[f32; 3]; 3]], &'a [u32], &'a [u32], &'a [(u32, u8)])>,
        instances: &[crate::dxr::Instance],
        rays: &[(u64, crate::dxr_trace::Ray)],
        fetch: Vec<(u64, Vec<Piece>)>,
        top: bool,
    ) -> Option<(u64, u64)> {
        // SAFETY: a live fence.
        if unsafe { self.fence.GetCompletedValue() } < self.signalled {
            return None;
        }
        if let Some(c) = self.check.take() {
            self.checked = c.read().ok().map(|w| (w.iter().filter(|&&h| h == 1).count() as u32, c.count));
        }
        let sizes = self.sizes.take().and_then(|s| s.read().ok()).unwrap_or_default();
        self.pending.clear();
        // (#127) The last run is done: its top level is whole, and title work may trace it from
        // now on; what it replaced waits out the grace.
        PUBLISHED.store(self.top.as_ref().map_or(0, |t| t.address), std::sync::atomic::Ordering::Release);
        self.graveyard.push_back(std::mem::take(&mut self.retired));
        while self.graveyard.len() > GRACE {
            self.graveyard.pop_front();
        }
        // (#127, same-frame top level) The table of built bottom levels for the title queue's
        // pass, now that every run that built or moved one is done; the table it replaces
        // waits out the grace.
        if self.table_stale {
            let entries: Vec<(u64, u64, u32)> =
                self.built.iter().map(|(&t, b)| (t, b.address, self.bases.get(&t).copied().unwrap_or(0))).collect();
            if let Some(old) = crate::dxr_frame::publish(&self.device, &entries) {
                self.retired.push(old);
            }
            self.table_stale = false;
        }
        let (mut built, mut failed) = (0, 0);
        // SAFETY: the last run is done (fence above), so its allocator and list are free.
        let ok = unsafe { self.allocator.Reset().and_then(|()| self.list.Reset(&self.allocator, None)) };
        if ok.is_err() {
            self.lost += fetch.len() as u64;
            return Some((0, 0));
        }
        // Those the last run built go into buffers of their compacted size (unless rebuilt since).
        for (title, at, size) in sizes {
            let smaller = |b: &&Blas| b.address == at && size > 0 && aligned(size) < b.bytes;
            let Some(old) = self.built.get(&title).filter(smaller) else { continue };
            if let Ok(new) = compact(&self.device, &self.list, old, size) {
                self.compacted = (self.compacted.0 + 1, self.compacted.1 + old.bytes - new.bytes);
                if let Some(old) = self.built.insert(title, new) {
                    self.retired.push(old.result);
                }
                self.table_stale = true;
            }
        }
        let mut new = Vec::new();
        for (address, vertices, objects, prims, ids) in lists {
            match build_blas(&self.device, &self.list, vertices) {
                Ok(Some((blas, pending))) => {
                    new.push((address, blas.address));
                    if let Some(old) = self.built.insert(address, blas) {
                        self.retired.push(old.result);
                    }
                    self.pending.push(pending);
                    built += 1;
                    if let Some(base) = self.add_tris(vertices.len(), objects, prims, ids) {
                        self.bases.insert(address, base);
                    }
                    self.table_stale = true;
                }
                Ok(None) => {}
                Err(_) => failed += 1,
            }
        }
        if !new.is_empty() {
            self.sizes = Sizes::record(&self.device, &self.list, new).ok();
        }
        // After the bottom levels' barriers, so it reads them built.
        // (#127) Without `top` (a run between the mirror's lines while the same-frame top level
        // is what traces read) no top level: the last one stays.
        let descs: Vec<[u64; 8]> = if top {
            instances.iter().filter_map(|i| self.built.get(&i.bottom).map(|b| i.desc(b.address))).collect()
        } else {
            Vec::new()
        };
        let mut top_ok = true;
        match if top { build_tlas(&self.device, &self.list, &descs) } else { Ok(None) } {
            Ok(Some((top, pending))) => {
                let aimed: Vec<_> = rays.iter().filter(|(b, _)| self.built.contains_key(b)).map(|&(_, r)| r).collect();
                if let (Ok(q), false) = (&self.query, aimed.is_empty()) {
                    self.check = q.check(&self.device, &self.list, top.address, &aimed).ok();
                }
                if let Some(old) = self.top.replace(top) {
                    self.retired.push(old.result);
                }
                self.pending.push(pending);
            }
            // The last top level may name results retired in this run.
            Ok(None) => top_ok = !top || self.retired.is_empty(),
            Err(_) => top_ok = false,
        }
        if !fetch.is_empty() {
            let n = fetch.len() as u64;
            self.fetch = Fetch::record(&self.device, &self.list, fetch).inspect_err(|_| self.lost += n).ok();
        }
        // SAFETY: an open list; `pending` keeps what it reads until the fence passes.
        let run = unsafe {
            self.list.Close().map(|()| {
                use windows::core::Interface;
                self.queue.ExecuteCommandLists(&[Some(self.list.cast().unwrap())]);
                self.signalled += 1;
                self.queue.Signal(&self.fence, self.signalled)
            })
        };
        if !matches!(run, Ok(Ok(()))) {
            failed += built;
            built = 0;
            top_ok = false;
            self.sizes = None;
            self.lost += self.fetch.take().map_or(0, |f| f.of.len() as u64);
        }
        if !top_ok {
            if let Some(old) = self.top.take() {
                self.retired.push(old.result);
            }
            self.check = None;
        }
        Some((built, failed))
    }

    /// (#127, hit identity) Appends `n` triangles' (node dword at byte 48, primitive index) to
    /// the triangle buffer by a copy in this run: where the first lies, `None` once full.
    fn add_tris(&mut self, n: usize, objects: &[u32], prims: &[u32], ids: &[(u32, u8)]) -> Option<u32> {
        let n32 = u32::try_from(n).ok().filter(|&k| k > 0)?;
        let (tris, nodes, base) = identity_room(&self.device, n32, stream_on(), false)?;
        let words: Vec<u32> = (0..n).flat_map(|k| [objects.get(k).copied().unwrap_or(0), prims.get(k).copied().unwrap_or(0)]).collect();
        let up = upload(&self.device, &words).ok()?;
        // SAFETY: an open list; the upload buffer waits out the grace in `retired`.
        unsafe { self.list.CopyBufferRegion(&tris, u64::from(base) * 8, &up, 0, u64::from(n32) * 8) };
        self.retired.push(up);
        // (#127, candidate stream) Their title node pointers at the same places.
        if let Some(nodes) = nodes {
            let words: Vec<u32> = (0..n).map(|k| ids.get(k).map_or(0, |i| i.0)).collect();
            if let Ok(up) = upload(&self.device, &words) {
                // SAFETY: an open list; the upload buffer waits out the grace in `retired`.
                unsafe { self.list.CopyBufferRegion(&nodes, u64::from(base) * 4, &up, 0, u64::from(n32) * 4) };
                self.retired.push(up);
            }
        }
        Some(base)
    }

    /// The structures the last run copied from the card, with their bytes
    /// (each once); `None` while it is still on the card.
    pub(crate) fn fetched(&mut self) -> Option<Vec<(u64, Vec<u8>)>> {
        // SAFETY: a live fence.
        if unsafe { self.fence.GetCompletedValue() } < self.signalled {
            return None;
        }
        let Some(f) = self.fetch.take() else { return Some(Vec::new()) };
        Some(f.read().inspect_err(|_| self.lost += f.of.len() as u64).unwrap_or_default())
    }

    /// Whether a run copies structures from the card that are not read yet.
    pub(crate) fn fetching(&self) -> bool {
        self.fetch.is_some()
    }

    /// The VRAM the built ones hold.
    pub(crate) fn bytes(&self) -> u64 {
        self.built.values().map(|b| b.bytes).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::Interface;

    #[test]
    fn empty_list_builds_nothing() {
        let Some(host) = crate::host::host() else { return };
        let Ok(device) = host.device.cast::<ID3D12Device5>() else { return };
        // SAFETY: a list of the test's own, never executed.
        let list: ID3D12GraphicsCommandList4 = unsafe {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap()
        };
        assert!(build_blas(&device, &list, &[]).unwrap().is_none());
    }

    /// Two triangles build on the card (skipped where it has no ray tracing).
    #[test]
    fn two_triangles_build_a_bottom_level() {
        let Some(host) = crate::host::host() else {
            eprintln!("dxr_build: skipped, no host device");
            return;
        };
        let Ok(device) = host.device.cast::<ID3D12Device5>() else {
            eprintln!("dxr_build: skipped, no ID3D12Device5");
            return;
        };
        let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        // SAFETY: a plain query.
        let ok = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut o5).cast(), size_of_val(&o5) as u32) };
        if ok.is_err() || o5.RaytracingTier.0 < D3D12_RAYTRACING_TIER_1_0.0 {
            eprintln!("dxr_build: skipped, the card has no ray tracing tier 1.0");
            return;
        }
        let triangles = [[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], [[1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]]];
        // SAFETY: a list, a queue and a fence of the test's own; waited on before anything is dropped.
        let (blas, pending) = unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList4 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let built = build_blas(&device, &list, &triangles).unwrap().unwrap();
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            // No event: returns when the fence is there.
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            device.GetDeviceRemovedReason().unwrap();
            built
        };
        // SAFETY: a live buffer.
        let scratch = unsafe { pending[0].GetDesc() }.Width;
        eprintln!("dxr_build: built, {} bytes, scratch {scratch} bytes", blas.bytes);
        assert_ne!(blas.address, 0);
        assert_eq!(blas.triangles, 2);
        assert!(blas.bytes > 0 && blas.bytes % 256 == 0 && blas.bytes < 1 << 20);
        assert!(scratch > 0 && scratch < 1 << 20);
    }

    /// The builder runs two lists on its queue, one after the other.
    #[test]
    fn the_builder_builds_and_waits_for_its_last_run() {
        let Some(host) = crate::host::host() else { return };
        let Some(mut b) = Builder::new(&host.device) else { return };
        let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        // SAFETY: a plain query.
        let ok = unsafe { b.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut o5).cast(), size_of_val(&o5) as u32) };
        if ok.is_err() || o5.RaytracingTier.0 < D3D12_RAYTRACING_TIER_1_0.0 {
            return;
        }
        let one: &[[[f32; 3]; 3]] = &[[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]];
        assert_eq!(b.build([(0x1_0000_0000, one, &[][..], &[][..], &[][..]), (0x1_0000_0100, &[][..], &[][..], &[][..], &[][..])], &[], &[], Vec::new(), true), Some((1, 0)));
        // SAFETY: a live fence; no event: returns when the value is there.
        unsafe { b.fence.SetEventOnCompletion(b.signalled, windows::Win32::Foundation::HANDLE::default()) }.unwrap();
        assert!(b.top.is_none());
        // A top level of two instances over built ones (one new in the same list), one over none.
        let identity = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let i = |bottom| crate::dxr::Instance { transform: identity, id: 0, mask: 0xFF, contribution: 0, flags: 0, bottom };
        let named = [i(0x1_0000_0000), i(0x1_0000_0200), i(0x1_0000_0100)];
        // Self-check rays: one down onto the triangle, one beside it, one for a bottom level not built (left out).
        let ray = |x: f32, bottom| (bottom, crate::dxr_trace::Ray { origin: [x, 0.25, 1.0], tmin: 0.0, direction: [0.0, 0.0, -1.0], tmax: 2.0 });
        let rays = [ray(0.25, 0x1_0000_0000), ray(5.0, 0x1_0000_0200), ray(0.25, 0x1_0000_0100)];
        assert_eq!(b.build([(0x1_0000_0200, one, &[][..], &[][..], &[][..])], &named, &rays, Vec::new(), true), Some((1, 0)));
        unsafe { b.fence.SetEventOnCompletion(b.signalled, windows::Win32::Foundation::HANDLE::default()) }.unwrap();
        let top = b.top.as_ref().unwrap();
        assert_eq!(top.instances, 2);
        assert!(top.address != 0 && top.bytes > 0 && top.bytes % 256 == 0);
        // SAFETY: a live device.
        unsafe { b.device.GetDeviceRemovedReason() }.unwrap();
        assert_eq!(b.built.len(), 2);
        assert!(b.bytes() > 0);
        // The second run traced through the first one's compacted copy, if it was smaller.
        let whole = b.bytes() + b.compacted.1;
        // The next call reads the self-check (where the kernel compiled).
        assert_eq!(b.checked, None);
        assert_eq!(b.build([], &[], &[], Vec::new(), true), Some((0, 0)));
        if b.query.is_ok() {
            assert_eq!(b.checked, Some((1, 2)));
        }
        // It compacted the second run's one: no top level names what it let go of.
        unsafe { b.fence.SetEventOnCompletion(b.signalled, windows::Win32::Foundation::HANDLE::default()) }.unwrap();
        eprintln!("dxr_build: {} compacted, {} bytes saved", b.compacted.0, b.compacted.1);
        assert_eq!(b.bytes() + b.compacted.1, whole);
        assert_eq!(b.top.is_none(), b.compacted.0 > 0);
        // A top level over the compacted ones.
        assert_eq!(b.build([], &named, &[], Vec::new(), true), Some((0, 0)));
        unsafe { b.fence.SetEventOnCompletion(b.signalled, windows::Win32::Foundation::HANDLE::default()) }.unwrap();
        unsafe { b.device.GetDeviceRemovedReason() }.unwrap();
        assert_eq!(b.top.as_ref().map(|t| t.instances), Some(2));
    }

    /// Pieces of two buffers come back as one structure's bytes, in order.
    #[test]
    fn the_builder_copies_structures_from_the_card() {
        let Some(host) = crate::host::host() else { return };
        let Some(mut b) = Builder::new(&host.device) else { return };
        let bytes: Vec<u8> = (0..64).collect();
        let (one, two) = (upload(&b.device, &bytes).unwrap(), upload(&b.device, &bytes).unwrap());
        assert_eq!(b.fetched(), Some(Vec::new()));
        let fetch = vec![(0x1_0000_0000, vec![(one, 4, 8), (two, 60, 4)])];
        assert_eq!(b.build([], &[], &[], fetch, true), Some((0, 0)));
        assert!(b.fetching());
        // SAFETY: a live fence; no event: returns when the value is there.
        unsafe { b.fence.SetEventOnCompletion(b.signalled, windows::Win32::Foundation::HANDLE::default()) }.unwrap();
        let want: Vec<u8> = (4..12).chain(60..64).collect();
        assert_eq!(b.fetched(), Some(vec![(0x1_0000_0000, want)]));
        assert!(!b.fetching());
    }
}
