//! (#127 DXR-2, second part) The host build of one bottom-level structure
//! from a title's triangle list (`victory_shader::bvh::triangle_list`).
//! [`Builder`]: the game path's (`VICTORY_DXR=1`) builds, on a queue of their own.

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
    made.ok_or_else(windows::core::Error::empty)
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
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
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
    let align = |n: u64| n.next_multiple_of(u64::from(D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BYTE_ALIGNMENT));
    let bytes = align(sizes.ResultDataMaxSizeInBytes);
    if bytes == 0 {
        return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
    }
    let result = buffer(device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE)?;
    let scratch = buffer(device, D3D12_HEAP_TYPE_DEFAULT, align(sizes.ScratchDataSizeInBytes.max(1)), D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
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
                Ok(Self { device, queue, allocator, list, fence, signalled: 0, pending: Vec::new(), built: Default::default(), top: None, query, check: None, checked: None })
            }
        };
        make().inspect_err(|e| tracing::info!("dxr: no host builds ({e})")).ok()
    }

    /// Builds each `(address, triangles)` in one list, then (with
    /// `instances`) a top level of those whose bottom level is built, named
    /// by the host's address, and `rays` (each for a bottom level) traced
    /// through it, those whose bottom level is built (a self-check, read at
    /// the next call). `None` while the last run is still on the card (try
    /// again later); else `(built, failed)`.
    pub(crate) fn build<'a>(
        &mut self,
        lists: impl IntoIterator<Item = (u64, &'a [[[f32; 3]; 3]])>,
        instances: &[crate::dxr::Instance],
        rays: &[(u64, crate::dxr_trace::Ray)],
    ) -> Option<(u64, u64)> {
        // SAFETY: a live fence.
        if unsafe { self.fence.GetCompletedValue() } < self.signalled {
            return None;
        }
        if let Some(c) = self.check.take() {
            self.checked = c.read().ok().map(|w| (w.iter().filter(|&&h| h == 1).count() as u32, c.count));
        }
        self.pending.clear();
        let (mut built, mut failed) = (0, 0);
        // SAFETY: the last run is done (fence above), so its allocator and list are free.
        let ok = unsafe { self.allocator.Reset().and_then(|()| self.list.Reset(&self.allocator, None)) };
        if ok.is_err() {
            return Some((0, 0));
        }
        for (address, vertices) in lists {
            match build_blas(&self.device, &self.list, vertices) {
                Ok(Some((blas, pending))) => {
                    self.built.insert(address, blas);
                    self.pending.push(pending);
                    built += 1;
                }
                Ok(None) => {}
                Err(_) => failed += 1,
            }
        }
        // After the bottom levels' barriers, so it reads them built.
        let descs: Vec<[u64; 8]> = instances.iter().filter_map(|i| self.built.get(&i.bottom).map(|b| i.desc(b.address))).collect();
        let mut top_ok = true;
        match build_tlas(&self.device, &self.list, &descs) {
            Ok(Some((top, pending))) => {
                let aimed: Vec<_> = rays.iter().filter(|(b, _)| self.built.contains_key(b)).map(|&(_, r)| r).collect();
                if let (Ok(q), false) = (&self.query, aimed.is_empty()) {
                    self.check = q.check(&self.device, &self.list, top.address, &aimed).ok();
                }
                self.top = Some(top);
                self.pending.push(pending);
            }
            Ok(None) => {}
            Err(_) => top_ok = false,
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
        }
        if !top_ok {
            self.top = None;
            self.check = None;
        }
        Some((built, failed))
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
        assert_eq!(b.build([(0x1_0000_0000, one), (0x1_0000_0100, &[][..])], &[], &[]), Some((1, 0)));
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
        assert_eq!(b.build([(0x1_0000_0200, one)], &named, &rays), Some((1, 0)));
        unsafe { b.fence.SetEventOnCompletion(b.signalled, windows::Win32::Foundation::HANDLE::default()) }.unwrap();
        let top = b.top.as_ref().unwrap();
        assert_eq!(top.instances, 2);
        assert!(top.address != 0 && top.bytes > 0 && top.bytes % 256 == 0);
        // SAFETY: a live device.
        unsafe { b.device.GetDeviceRemovedReason() }.unwrap();
        assert_eq!(b.built.len(), 2);
        assert!(b.bytes() > 0);
        // The next call reads the self-check (where the kernel compiled).
        assert_eq!(b.checked, None);
        assert_eq!(b.build([], &[], &[]), Some((0, 0)));
        if b.query.is_ok() {
            assert_eq!(b.checked, Some((1, 2)));
        }
    }
}
