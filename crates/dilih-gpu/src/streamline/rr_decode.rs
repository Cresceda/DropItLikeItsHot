//! The decode pass of DLSS Ray Reconstruction's guides ([`super::rr`]): the
//! title's G-buffer holds its normal as 24-bit octahedral bytes, roughness as
//! smoothness and the specular albedo encoded; ray reconstruction takes world
//! normals in `[-1, 1]` with roughness in their alpha (packed) and linear
//! specular albedo. A compute shader of ours, run on the host list just
//! before the evaluation, writes both into textures of ours (RGBA16F, the
//! scene's size), which are tagged in place of the targets.
//!
//! The math is here twice: in the shader, and in Rust ([`oct24`],
//! [`specular`], [`roughness`]) for the tests, which check it against the
//! title's encoding ([`title_oct24`], [`title_specular`]) as its pixel
//! shaders do it. Keep the two alike.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use super::rr::{GbufferMap, NormalCode, SpecularCode};

/// A side of the square of pixels a thread group decodes.
const GROUP: u32 = 8;
/// The words of the shader's constants ([`constants`]).
pub(crate) const WORDS: usize = 8;
/// Descriptor heaps in turn: one per evaluation, none rewritten while a
/// frame in flight may still read it.
const HEAPS: usize = 16;
/// Views in a heap: the normals', roughness's and specular targets, then
/// the two outputs.
const VIEWS: u32 = 5;

/// The state the outputs are in between passes and when tagged.
pub(crate) const READ: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

const ROOT: &str = "RootConstants(num32BitConstants=8, b0), DescriptorTable(SRV(t0, numDescriptors=3), UAV(u0, numDescriptors=2))";

/// The shader (constants as [`constants`] lays them out).
const SOURCE: &str = r#"
cbuffer Constants : register(b0)
{
    uint width;
    uint height;
    uint normal_code;   // 0 oct24, 1 unorm, 2 raw
    uint rough_channel; // 0..3
    uint rough_smooth;  // 1: the channel is 1 - roughness
    uint specular_code; // 0 sqrt, 1 raw (not written)
    uint pad0;
    uint pad1;
};
Texture2D<float4> normals_in : register(t0);
Texture2D<float4> rough_in : register(t1);
Texture2D<float4> specular_in : register(t2);
RWTexture2D<float4> normal_roughness_out : register(u0);
RWTexture2D<float4> specular_out : register(u1);

// The title's 24-bit octahedral normal: green, blue, alpha bytes; 12 bits
// of u, then 12 of v, low byte first.
float3 oct24(float4 t)
{
    uint3 b = (uint3)round(saturate(t.yzw) * 255.0);
    uint u = b.x | ((b.y & 15u) << 8);
    uint v = (b.y >> 4) | (b.z << 4);
    float2 e = float2(u, v) * (2.0 / 4095.0) - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float f = saturate(-n.z);
    n.x += n.x >= 0.0 ? -f : f;
    n.y += n.y >= 0.0 ? -f : f;
    return normalize(n);
}

[RootSignature(DILIH_RR_ROOT)]
[numthreads(8, 8, 1)]
void dilih_rr_decode(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= width || id.y >= height)
        return;
    float4 t = normals_in[id.xy];
    float3 n = normal_code == 0 ? oct24(t) : (normal_code == 1 ? normalize(t.xyz * 2.0 - 1.0) : t.xyz);
    float4 r4 = rough_in[id.xy];
    float r = rough_channel == 0 ? r4.x : (rough_channel == 1 ? r4.y : (rough_channel == 2 ? r4.z : r4.w));
    if (rough_smooth != 0)
        r = 1.0 - r;
    normal_roughness_out[id.xy] = float4(n, saturate(r));
    if (specular_code == 0)
    {
        float3 s = saturate(specular_in[id.xy].rgb);
        float3 a = 1.0 - s * s;
        specular_out[id.xy] = float4(1.0 - a * a, 1.0);
    }
}
"#;

#[cfg(test)]
/// The normal of the title's 24-bit octahedral bytes in the green, blue and
/// alpha channels of `t` (UNORM values), as the shader decodes it.
pub fn oct24(t: [f32; 4]) -> [f32; 3] {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    let (b0, b1, b2) = (byte(t[1]), byte(t[2]), byte(t[3]));
    let u = b0 | ((b1 & 15) << 8);
    let v = (b1 >> 4) | (b2 << 4);
    let (mut x, mut y) = (u as f32 * (2.0 / 4095.0) - 1.0, v as f32 * (2.0 / 4095.0) - 1.0);
    let z = 1.0 - x.abs() - y.abs();
    let f = (-z).clamp(0.0, 1.0);
    x += if x >= 0.0 { -f } else { f };
    y += if y >= 0.0 { -f } else { f };
    normalize([x, y, z])
}

#[cfg(test)]
/// The normal `rgb * 2 - 1`, normalized.
pub fn unorm(t: [f32; 4]) -> [f32; 3] {
    normalize([t[0] * 2.0 - 1.0, t[1] * 2.0 - 1.0, t[2] * 2.0 - 1.0])
}

#[cfg(test)]
/// The linear specular albedo (F0) of one channel of the title's encoding.
pub fn specular(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let a = 1.0 - t * t;
    1.0 - a * a
}

#[cfg(test)]
/// Roughness from a channel's value.
pub fn roughness(value: f32, smooth: bool) -> f32 {
    (if smooth { 1.0 - value } else { value }).clamp(0.0, 1.0)
}

#[cfg(test)]
fn normalize(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 0.0 { [v[0] / l, v[1] / l, v[2] / l] } else { v }
}

#[cfg(test)]
/// The title's encoding of a unit normal (its G-buffer pixel shaders): the
/// octahedral projection, 12 bits per axis (`2047.5 * o + 2047.5`,
/// truncated), the 24 bits as three bytes, as the UNORM green, blue and
/// alpha a target holds (red: whatever, here 0).
pub fn title_oct24(n: [f32; 3]) -> [f32; 4] {
    let l1 = n[0].abs() + n[1].abs() + n[2].abs();
    let (x, y, z) = (n[0] / l1, n[1] / l1, n[2] / l1);
    let (ox, oy) = if z >= 0.0 {
        (x, y)
    } else {
        let sign = |v: f32| if v >= 0.0 { 1.0 } else { -1.0 };
        ((1.0 - y.abs()) * sign(x), (1.0 - x.abs()) * sign(y))
    };
    let u = (2047.5 * ox + 2047.5) as u32;
    let v = (2047.5 * oy + 2047.5) as u32;
    let bits = u | (v << 12);
    let byte = |shift: u32| ((bits >> shift) & 255) as f32 / 255.0;
    [0.0, byte(0), byte(8), byte(16)]
}

#[cfg(test)]
/// The title's encoding of one channel of F0.
pub fn title_specular(f0: f32) -> f32 {
    (1.0 - (1.0 - f0).sqrt()).sqrt()
}

/// The shader's constants for `map` over a `size` scene.
pub(crate) fn constants(map: &GbufferMap, size: [u32; 2]) -> [u32; WORDS] {
    let normal_code = match map.normal_code {
        NormalCode::Oct24 => 0,
        NormalCode::Unorm => 1,
        NormalCode::Raw => 2,
    };
    let specular_code = match map.specular_code {
        SpecularCode::Sqrt => 0,
        SpecularCode::Raw => 1,
    };
    [
        size[0],
        size[1],
        normal_code,
        u32::from(map.roughness.channel.min(3)),
        u32::from(map.roughness.smooth),
        specular_code,
        0,
        0,
    ]
}

fn source() -> String {
    format!("#define DILIH_RR_ROOT \"{ROOT}\"\n{SOURCE}")
}

/// The compiled pass.
struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// The pass once it is made; the first ask starts making it on a thread of
/// its own (until then the upscaling falls back to super resolution), and a
/// pass that fails to make stays absent (said once).
fn pass() -> Option<&'static Pass> {
    static MADE: OnceLock<Option<Pass>> = OnceLock::new();
    static STARTED: AtomicBool = AtomicBool::new(false);
    if let Some(made) = MADE.get() {
        return made.as_ref();
    }
    if !STARTED.swap(true, Ordering::AcqRel) {
        let spawned = std::thread::Builder::new().name("dilih-rr-decode-compile".into()).spawn(|| {
            let _ = MADE.set(make());
        });
        if spawned.is_err() {
            let _ = MADE.set(None);
        }
    }
    None
}

fn make() -> Option<Pass> {
    let host = crate::host::host()?;
    let code = match crate::host::compile(&source(), s!("dilih_rr_decode"), s!("cs_5_1")) {
        Ok(code) => code,
        Err(e) => {
            tracing::warn!(error = %e, "DLSS Ray Reconstruction: the guide decode shader did not compile");
            return None;
        }
    };
    // SAFETY: the code's own bytes, the root signature inside it; plain creations.
    let made = unsafe {
        host.device.CreateRootSignature::<ID3D12RootSignature>(0, &code).and_then(|root| {
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let pso = host.device.CreateComputePipelineState::<ID3D12PipelineState>(&desc)?;
            Ok(Pass { root, pso })
        })
    };
    match made {
        Ok(pass) => {
            tracing::info!("DLSS Ray Reconstruction: the guide decode pass is made");
            Some(pass)
        }
        Err(e) => {
            tracing::warn!(error = %e, "DLSS Ray Reconstruction: the guide decode pass was not made");
            None
        }
    }
}

/// Our outputs (normals with roughness, specular albedo) at a size, and
/// the descriptor heaps the passes take in turn.
struct Outputs {
    size: [u32; 2],
    normal_roughness: ID3D12Resource,
    specular: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Outputs {}

static OUTPUTS: Mutex<Option<Outputs>> = Mutex::new(None);
/// Outputs of another size, replaced, with the moment they were: recorded
/// lists and the card may still name them ([`GONE_MS`], [`GONE_FRAMES`]).
static REPLACED: Mutex<Vec<(u64, Outputs)>> = Mutex::new(Vec::new());
const GONE_MS: u64 = 2000;
const GONE_FRAMES: u64 = 16;
struct Heaps(Vec<ID3D12DescriptorHeap>);
// SAFETY: as above.
unsafe impl Send for Heaps {}
static HEAP_LIST: Mutex<Heaps> = Mutex::new(Heaps(Vec::new()));
static NEXT_HEAP: AtomicUsize = AtomicUsize::new(0);

fn output(device: &ID3D12Device, size: [u32; 2]) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation into our own out value.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &desc,
            READ,
            None,
            &mut made,
        )?;
    }
    made.ok_or_else(windows::core::Error::empty)
}

/// A G-buffer target's format as the pass views it: its bytes as they are
/// (typeless and sRGB RGBA8 as UNORM).
fn view_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match format {
        DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
        other => other,
    }
}

/// The decoded guides: normals with roughness (packed), and the specular
/// albedo if it was decoded; both in [`READ`], `size` from the top left.
pub(crate) struct Decoded {
    pub normal_roughness: ID3D12Resource,
    pub specular: Option<ID3D12Resource>,
}

/// Records the decode of `inputs` (host textures of the normals', roughness's
/// and specular targets, in a state a compute shader reads them in) into
/// `list` for a `size` scene. Leaves the list's heaps, root signature and
/// pipeline changed: the caller says it recorded.
pub(crate) fn record(
    list: &ID3D12GraphicsCommandList,
    inputs: [&ID3D12Resource; 3],
    map: &GbufferMap,
    size: [u32; 2],
) -> Result<Decoded, &'static str> {
    let pass = pass().ok_or("the guide decode pass is not made (yet)")?;
    let host = crate::host::host().ok_or("no host device")?;
    let device = &host.device;
    let (normal_roughness, specular) = {
        let mut outputs = OUTPUTS.lock().unwrap_or_else(|e| e.into_inner());
        if outputs.as_ref().is_none_or(|o| o.size != size) {
            let n = output(device, size).map_err(|_| "no texture for the decoded guides")?;
            let s = output(device, size).map_err(|_| "no texture for the decoded guides")?;
            let old = outputs.replace(Outputs { size, normal_roughness: n, specular: s });
            let mut replaced = REPLACED.lock().unwrap_or_else(|e| e.into_inner());
            replaced.retain(|(at, _)| !crate::host::long_ago(*at, GONE_MS, GONE_FRAMES));
            replaced.extend(old.map(|o| (crate::host::moment(), o)));
        }
        let o = outputs.as_ref().ok_or("no texture for the decoded guides")?;
        (o.normal_roughness.clone(), o.specular.clone())
    };
    let heap = {
        let mut heaps = HEAP_LIST.lock().unwrap_or_else(|e| e.into_inner());
        while heaps.0.len() < HEAPS {
            // SAFETY: plain creation.
            let made = unsafe {
                device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: VIEWS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
            };
            heaps.0.push(made.map_err(|_| "no descriptor heap for the guide decode")?);
        }
        heaps.0[NEXT_HEAP.fetch_add(1, Ordering::Relaxed) % HEAPS].clone()
    };
    let words = constants(map, size);
    let decode_specular = map.specular_code != SpecularCode::Raw;
    // SAFETY: an open list; views of live textures in a heap no frame in
    // flight reads (taken in turn); the outputs go from READ to unordered
    // access and back around the dispatch.
    unsafe {
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let cpu = heap.GetCPUDescriptorHandleForHeapStart();
        let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + i * step };
        for (i, input) in inputs.iter().enumerate() {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: view_format(input.GetDesc().Format),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
            };
            device.CreateShaderResourceView(Some(*input), Some(&desc), at(i));
        }
        for (i, out) in [&normal_roughness, &specular].into_iter().enumerate() {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
            };
            device.CreateUnorderedAccessView(Some(out), None::<&ID3D12Resource>, Some(&desc), at(3 + i));
        }
        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        list.ResourceBarrier(&[
            crate::host::transition(&normal_roughness, READ, uav),
            crate::host::transition(&specular, READ, uav),
        ]);
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.SetComputeRootSignature(&pass.root);
        list.SetPipelineState(&pass.pso);
        list.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, heap.GetGPUDescriptorHandleForHeapStart());
        list.Dispatch(size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1);
        list.ResourceBarrier(&[
            crate::host::transition(&normal_roughness, uav, READ),
            crate::host::transition(&specular, uav, READ),
        ]);
    }
    Ok(Decoded { normal_roughness, specular: decode_specular.then_some(specular) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn angle(a: [f32; 3], b: [f32; 3]) -> f32 {
        (a[0] * b[0] + a[1] * b[1] + a[2] * b[2]).clamp(-1.0, 1.0).acos()
    }

    /// Unit vectors over the sphere (a Fibonacci spiral) and the axes.
    fn directions() -> Vec<[f32; 3]> {
        let mut all = vec![[0.0, 0.0, 1.0], [0.0, 0.0, -1.0], [1.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, -1.0, 0.0]];
        let n = 4000;
        for i in 0..n {
            let z = 1.0 - 2.0 * (i as f32 + 0.5) / n as f32;
            let r = (1.0 - z * z).sqrt();
            let phi = i as f32 * 2.399_963;
            all.push([r * phi.cos(), r * phi.sin(), z]);
        }
        all
    }

    #[test]
    fn the_title_normals_come_back() {
        // 12 bits an axis, truncated: within a fifth of a degree everywhere.
        let mut worst = 0.0f32;
        for n in directions() {
            let back = oct24(title_oct24(n));
            let len = (back[0] * back[0] + back[1] * back[1] + back[2] * back[2]).sqrt();
            assert!((len - 1.0).abs() < 1e-5, "{n:?} -> {back:?}");
            worst = worst.max(angle(n, back));
        }
        assert!(worst < 0.003, "worst {worst} rad");
        // Up and down exactly in z's sign; the bytes are low byte first.
        assert!(oct24(title_oct24([0.0, 0.0, 1.0]))[2] > 0.9999);
        assert!(oct24(title_oct24([0.0, 0.0, -1.0]))[2] < -0.9999);
        let bits = 4095u32 | (2048 << 12);
        let t = [0.0, (bits & 255) as f32 / 255.0, ((bits >> 8) & 255) as f32 / 255.0, (bits >> 16) as f32 / 255.0];
        let x = oct24(t);
        assert!(x[0] > 0.9999 && x[1].abs() < 1e-3, "{x:?}");
    }

    #[test]
    fn empty_bytes_decode_to_a_unit_normal() {
        // A cleared target (zeros): u = v = 0, the folded corner, straight down.
        let n = oct24([0.0; 4]);
        assert!(n[2] < -0.9999 && n[0].abs() < 1e-6 && n[1].abs() < 1e-6, "{n:?}");
    }

    #[test]
    fn unorm_normals_are_signed() {
        let n = unorm([0.5, 0.5, 1.0, 0.0]);
        assert!((n[2] - 1.0).abs() < 1e-6);
        let n = unorm([0.0, 0.5, 0.5, 1.0]);
        assert!((n[0] + 1.0).abs() < 1e-6);
    }

    #[test]
    fn specular_albedo_comes_back() {
        for i in 0..=100 {
            let f0 = i as f32 / 100.0;
            assert!((specular(title_specular(f0)) - f0).abs() < 1e-5, "{f0}");
        }
        // Dielectric 4 %: stored near 0.144; 8-bit storage keeps it within 0.5 %.
        let stored = (title_specular(0.04) * 255.0).round() / 255.0;
        assert!((specular(stored) - 0.04).abs() < 0.002);
        assert_eq!(specular(0.0), 0.0);
        assert_eq!(specular(1.0), 1.0);
    }

    #[test]
    fn roughness_from_smoothness() {
        assert_eq!(roughness(0.25, true), 0.75);
        assert_eq!(roughness(0.25, false), 0.25);
        assert_eq!(roughness(1.5, false), 1.0);
    }

    #[test]
    fn constants_follow_the_map() {
        let w = constants(&GbufferMap::DEFAULT, [1707, 960]);
        assert_eq!(w, [1707, 960, 0, 0, 1, 0, 0, 0]);
        let m = GbufferMap::parse("normals=3/unorm,specular=2/raw,roughness=a").unwrap();
        assert_eq!(constants(&m, [8, 8]), [8, 8, 1, 3, 0, 1, 0, 0]);
    }

    #[test]
    fn the_shader_is_whole() {
        let s = source();
        assert!(s.contains(&format!("#define DILIH_RR_ROOT \"{ROOT}\"")));
        assert!(s.contains("void dilih_rr_decode("));
        // The same constants as the Rust decode.
        assert!(s.contains("2.0 / 4095.0") && s.contains("(b.y & 15u) << 8") && s.contains("(b.z << 4)"));
        assert!(s.contains(&format!("[numthreads({GROUP}, {GROUP}, 1)]")));
        assert_eq!(view_format(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB), DXGI_FORMAT_R8G8B8A8_UNORM);
    }
}
