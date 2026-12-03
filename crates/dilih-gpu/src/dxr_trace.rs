//! (#127 DXR-3, first part) The shadow ray query kernel: rays against a host
//! top level ([`crate::dxr_build::Tlas`]), accept the first hit and stop,
//! yes/no out. Compiled at run time by `dxcompiler.dll` (the newest Windows
//! SDK's, else the DLL search path's), loaded only when asked for, so the
//! game needs neither the DLL nor a blob unless `DILIH_DXR=1`. Nothing
//! dispatches it from the title's shadow programs yet; [`Check`] traces rays
//! of our own through it, read back later.

use windows::Win32::Graphics::Direct3D::Dxc::{CLSID_DxcCompiler, DxcBuffer, IDxcCompiler3, IDxcResult};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, PCWSTR, w};

/// Root: t0 the top level, t1 the rays, u0 one word per ray (1 hit, 0 miss), b0 the ray count.
const SOURCE: &str = r#"
#define RS "SRV(t0), SRV(t1), UAV(u0), RootConstants(num32BitConstants=1, b0)"
struct Ray { float3 origin; float tmin; float3 direction; float tmax; };
RaytracingAccelerationStructure scene : register(t0);
StructuredBuffer<Ray> rays : register(t1);
RWStructuredBuffer<uint> hits : register(u0);
cbuffer C : register(b0) { uint count; };
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint i : SV_DispatchThreadID) {
    if (i >= count) return;
    Ray r = rays[i];
    RayDesc d;
    d.Origin = r.origin; d.TMin = r.tmin; d.Direction = r.direction; d.TMax = r.tmax;
    RayQuery<RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> q;
    q.TraceRayInline(scene, RAY_FLAG_NONE, 0xFF, d);
    // A non-opaque instance's triangles come as candidates: they block too.
    while (q.Proceed()) q.CommitNonOpaqueTriangleHit();
    hits[i] = q.CommittedStatus() == COMMITTED_TRIANGLE_HIT ? 1 : 0;
}
"#;

/// One ray as the kernel reads it (32 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ray {
    pub(crate) origin: [f32; 3],
    pub(crate) tmin: f32,
    pub(crate) direction: [f32; 3],
    pub(crate) tmax: f32,
}

/// Where `dxcompiler.dll` is looked for: next to the newest SDK `dxil.dll`
/// (it signs with that one), else by name.
fn compiler_path() -> Vec<u16> {
    let path = dilih_shader::emit::validator::Validator::default_path()
        .map(|p| p.with_file_name("dxcompiler.dll"))
        .filter(|p| p.exists())
        .map_or_else(|| "dxcompiler.dll".into(), |p| p.into_os_string());
    path.to_string_lossy().encode_utf16().chain([0]).collect()
}

/// `source`'s `main` for `profile`, compiled by `dxcompiler.dll` and signed.
pub(crate) fn compile(source: &str, profile: PCWSTR) -> Result<Vec<u8>, String> {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let name = compiler_path();
    // SAFETY: a NUL-terminated name; the module stays loaded (never freed),
    // so the compiler's code outlives every object it makes.
    let compiler: IDxcCompiler3 = unsafe {
        let module = LoadLibraryW(PCWSTR(name.as_ptr())).map_err(|e| format!("no dxcompiler.dll: {e}"))?;
        let create = GetProcAddress(module, windows::core::s!("DxcCreateInstance")).ok_or("dxcompiler.dll lacks DxcCreateInstance")?;
        let create: unsafe extern "system" fn(*const windows::core::GUID, *const windows::core::GUID, *mut *mut core::ffi::c_void) -> windows::core::HRESULT =
            std::mem::transmute(create);
        let mut made = std::ptr::null_mut();
        create(&CLSID_DxcCompiler, &IDxcCompiler3::IID, &mut made).ok().map_err(|e| format!("DxcCreateInstance: {e}"))?;
        IDxcCompiler3::from_raw(made)
    };
    let buffer = DxcBuffer { Ptr: source.as_ptr().cast(), Size: source.len(), Encoding: 65001 };
    let args = [w!("-E"), w!("main"), w!("-T"), profile];
    // SAFETY: the source and arguments live through the call; then the
    // result's own blobs, read while they are alive.
    unsafe {
        let result: IDxcResult = compiler.Compile(&buffer, Some(&args), None).map_err(|e| format!("Compile: {e}"))?;
        if result.GetStatus().map_err(|e| e.to_string())?.is_err() {
            let text = result
                .GetErrorBuffer()
                .map(|b| String::from_utf8_lossy(std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize())).into_owned())
                .unwrap_or_default();
            return Err(format!("compile failed: {}", text.trim()));
        }
        let blob = result.GetResult().map_err(|e| e.to_string())?;
        let mut bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()).to_vec();
        if bytes.len() < 20 {
            return Err("compile gave no container".into());
        }
        // Unsigned when the compiler found no dxil.dll: sign it as our own containers are.
        dilih_shader::emit::sign(&mut bytes);
        Ok(bytes)
    }
}

/// The compiled kernel and its root signature.
pub(crate) struct Shadows {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

impl Shadows {
    /// Compiles and makes the pipeline; why not where it can't (no
    /// `dxcompiler.dll`, no ray tracing tier 1.1).
    pub(crate) fn new(device: &ID3D12Device5) -> Result<Self, String> {
        let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        // SAFETY: a plain query.
        let ok = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut o5).cast(), size_of_val(&o5) as u32) };
        if ok.is_err() || o5.RaytracingTier.0 < D3D12_RAYTRACING_TIER_1_1.0 {
            return Err("no ray tracing tier 1.1".into());
        }
        // (`crate::hostcaps`) The driver's emulation (a GeForce GTX), or DILIH_PRETEND_GPU=pascal.
        if let Ok(device) = windows::core::Interface::cast::<ID3D12Device>(device)
            && !crate::hostcaps::rt_hardware(&device)
        {
            return Err("no ray-tracing hardware (the driver's emulation, or DILIH_PRETEND_GPU=pascal)".into());
        }
        let bytes = compile(SOURCE, w!("cs_6_5"))?;
        // SAFETY: the container holds the root signature too; both read during the calls.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &bytes).map_err(|e| format!("root signature: {e}"))?;
            let pso = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                    ..Default::default()
                })
                .map_err(|e| format!("pipeline: {e}"))?;
            Ok(Self { root, pso })
        }
    }

    /// Records the trace of `count` rays at `rays` against the top level at
    /// `top`, one word per ray to `hits` (a buffer in unordered-access state).
    pub(crate) fn record(&self, list: &ID3D12GraphicsCommandList4, top: u64, rays: u64, hits: u64, count: u32) {
        // SAFETY: an open list; the caller keeps the three buffers alive until it has run.
        unsafe {
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            list.SetComputeRootShaderResourceView(0, top);
            list.SetComputeRootShaderResourceView(1, rays);
            list.SetComputeRootUnorderedAccessView(2, hits);
            list.SetComputeRoot32BitConstant(3, count, 0);
            list.Dispatch(count.div_ceil(64), 1, 1);
        }
    }
}

/// Rays of our own traced through the kernel (a self-check), with the
/// buffers their run reads and writes until it is done.
pub(crate) struct Check {
    _rays: ID3D12Resource,
    _hits: ID3D12Resource,
    back: ID3D12Resource,
    pub(crate) count: u32,
}

impl Check {
    /// The words of a run that is done (fence passed): 1 hit, 0 miss.
    pub(crate) fn read(&self) -> windows::core::Result<Vec<u32>> {
        // SAFETY: a readback buffer of `count` words the run has written.
        unsafe {
            let mut at = std::ptr::null_mut();
            self.back.Map(0, None, Some(&mut at))?;
            let words = std::slice::from_raw_parts(at.cast::<u32>(), self.count as usize).to_vec();
            self.back.Unmap(0, None);
            Ok(words)
        }
    }
}

impl Shadows {
    /// Records the trace of `rays` against the top level at `top` and the
    /// copy of the words to a readback buffer ([`Check::read`] once run).
    pub(crate) fn check(&self, device: &ID3D12Device5, list: &ID3D12GraphicsCommandList4, top: u64, rays: &[Ray]) -> windows::core::Result<Check> {
        use crate::dxr_build::{buffer, upload};
        let count = u32::try_from(rays.len()).map_err(|_| windows::core::Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG))?;
        let up = upload(device, rays)?;
        let bytes = 4 * u64::from(count.max(1));
        let hits = buffer(device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
        let back = buffer(device, D3D12_HEAP_TYPE_READBACK, bytes, D3D12_RESOURCE_STATE_COPY_DEST)?;
        // SAFETY: an open list; `Check` keeps the buffers until the caller's fence passes.
        unsafe {
            self.record(list, top, up.GetGPUVirtualAddress(), hits.GetGPUVirtualAddress(), count);
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(&hits),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    }),
                },
            }]);
            list.CopyResource(&back, &hits);
        }
        Ok(Check { _rays: up, _hits: hits, back, count })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dxr_build::{build_blas, build_tlas};

    /// Rays against a unit square at z = 0 (two triangles), instanced once
    /// moved 2 in x: only the ones that reach it hit (skipped without tier 1.1 or dxcompiler.dll).
    #[test]
    fn shadow_rays_hit_only_what_they_reach() {
        let Some(host) = crate::host::host() else { return };
        let Ok(device) = host.device.cast::<ID3D12Device5>() else { return };
        let shadows = match Shadows::new(&device) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("dxr_trace: skipped, {e}");
                return;
            }
        };
        let square = [[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], [[1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]]];
        let ray = |origin: [f32; 3], direction: [f32; 3], tmax: f32| Ray { origin, tmin: 0.0, direction, tmax };
        let down = [0.0, 0.0, -1.0];
        let rays = [
            ray([2.25, 0.25, 1.0], down, 10.0),        // onto the moved square
            ray([0.25, 0.25, 1.0], down, 10.0),        // where it was before the move
            ray([2.75, 0.75, 1.0], [0.0, 0.0, 1.0], 10.0), // away from it
            ray([2.5, 0.5, 1.0], down, 0.5),           // stops short
            ray([2.9, 0.9, -1.0], [0.0, 0.0, 1.0], 10.0), // from below (opaque, no culling)
        ];
        // SAFETY: a list, a queue and buffers of the test's own; waited on before anything is dropped or read.
        let words: Vec<u32> = unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList4 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let (blas, _b) = build_blas(&device, &list, &square).unwrap().unwrap();
            let desc = crate::dxr::Instance {
                transform: [1.0, 0.0, 0.0, 2.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                id: 0,
                mask: 0xFF,
                contribution: 0,
                flags: 0,
                bottom: 0,
            }
            .desc(blas.address);
            let (top, _t) = build_tlas(&device, &list, &[desc]).unwrap().unwrap();
            let check = shadows.check(&device, &list, top.address, &rays).unwrap();
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            // No event: returns when the fence is there.
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            device.GetDeviceRemovedReason().unwrap();
            check.read().unwrap()
        };
        assert_eq!(words, [1, 0, 0, 0, 1]);
    }
}
