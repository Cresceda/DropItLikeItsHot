//! Highlights of the upscaled picture, before the title's own tone mapping
//! (both live, off unless set; nothing is recorded while both are off).
//!
//! The title is told the display is SDR (`dilih_hle::modules::display`), so it
//! tone-maps to 8 bits itself and our present only copies. Its exposure is
//! automatic and follows the light of the scene (`PS_CalculateExposure`), so
//! where the shade and rooms are dark (the traced bounce light, the ambient
//! band) it opens up and sunlit white clothes, light wood and windows seen
//! from inside run off the top of its curve: flat white. A pass of ours right
//! after DLSS (Super Resolution or Ray Reconstruction) writes its output, the
//! linear HDR colour the title's post-processing reads, changes that colour:
//!
//! - `DILIH_EXPOSURE_BIAS=<stops>` (-4 to 4): the colour times `2^stops`. If
//!   the title measures its exposure from this colour it takes the bias back
//!   within a few seconds (the picture fades back): that itself says where
//!   it measures.
//! - `DILIH_HIGHLIGHT_ROLLOFF=<knee>[,<white>]`: luminance above `knee` times
//!   the picture's mean (the geometric mean of the frame before, measured by
//!   the same pass) bends over and never passes `white` times it (`4 * knee`
//!   when left out); the hue is kept. Below the knee nothing changes, so the
//!   title's exposure, set by the mid tones, hardly moves.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

const GROUP: u32 = 8;
const WORDS: usize = 8;
const HEAPS: usize = 16;
const VIEWS: u32 = 2;
/// Three slots of the mean's sums (two words each): one written, one read,
/// one cleared for the next pass.
const SLOTS: u32 = 3;

const ROOT: &str = "RootConstants(num32BitConstants=8, b0), DescriptorTable(UAV(u0, numDescriptors=2))";

const SOURCE: &str = r#"
cbuffer Constants : register(b0)
{
    uint width;
    uint height;
    float scale;
    float knee;   // multiples of the mean; 0: no roll-off
    float white;
    uint slot;    // this pass's slot of the sums
    uint fresh;   // the slot before holds the frame before
    uint pad0;
};
RWTexture2D<float4> colour : register(u0);
// Per slot: the sum of the groups' mean log2 luminance (x 1024, two's complement), the groups.
RWByteAddressBuffer sums : register(u1);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);
groupshared float group_log[64];
groupshared uint group_n[64];

[RootSignature(DILIH_HL_ROOT)]
[numthreads(8, 8, 1)]
void dilih_highlights(uint3 id : SV_DispatchThreadID, uint3 gid : SV_GroupID, uint gi : SV_GroupIndex)
{
    bool inside = id.x < width && id.y < height;
    float4 c = inside ? colour[id.xy] : float4(0, 0, 0, 0);
    float3 rgb = any(isnan(c.rgb)) || any(isinf(c.rgb)) ? float3(0, 0, 0) : max(c.rgb, 0.0);
    float l = dot(rgb, LUMA);
    group_log[gi] = inside ? log2(max(l, 1e-6)) : 0.0;
    group_n[gi] = inside ? 1u : 0u;
    GroupMemoryBarrierWithGroupSync();
    for (uint s = 32; s > 0; s >>= 1)
    {
        if (gi < s)
        {
            group_log[gi] += group_log[gi + s];
            group_n[gi] += group_n[gi + s];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (gi == 0 && group_n[0] > 0)
    {
        int mean = (int)round(group_log[0] / float(group_n[0]) * 1024.0);
        uint was;
        sums.InterlockedAdd(slot * 8, asuint(mean), was);
        sums.InterlockedAdd(slot * 8 + 4, 1u, was);
    }
    if (gi == 0 && gid.x == 0 && gid.y == 0)
        sums.Store2(((slot + 1) % 3) * 8, uint2(0, 0));
    if (!inside)
        return;
    uint before = (slot + 2) % 3;
    uint groups = sums.Load(before * 8 + 4);
    if (knee > 0.0 && fresh != 0 && groups > 0)
    {
        float mean = exp2(float(asint(sums.Load(before * 8))) / 1024.0 / float(groups));
        float k = knee * mean;
        float w = white * mean;
        if (l > k)
        {
            float x = l - k;
            rgb *= (k + x / (1.0 + x / (w - k))) / l;
        }
    }
    colour[id.xy] = float4(rgb * scale, c.a);
}
"#;

fn source() -> String {
    format!("#define DILIH_HL_ROOT \"{ROOT}\"\n{SOURCE}")
}

/// `DILIH_EXPOSURE_BIAS`: stops, as f32 bits; 0 off.
static BIAS: crate::live::Switch = crate::live::Switch::new("DILIH_EXPOSURE_BIAS", bias_word);
/// `DILIH_HIGHLIGHT_ROLLOFF`: knee (low half) and white (high half), f32 bits; 0 off.
static ROLLOFF: crate::live::Switch = crate::live::Switch::new("DILIH_HIGHLIGHT_ROLLOFF", rolloff_word);

fn bias_word(text: Option<&str>) -> u64 {
    u64::from(parse_bias(text.unwrap_or_default()).to_bits())
}

fn rolloff_word(text: Option<&str>) -> u64 {
    text.and_then(parse_rolloff).map_or(0, |(knee, white)| u64::from(white.to_bits()) << 32 | u64::from(knee.to_bits()))
}

/// Stops between -4 and 4; anything else (or unset) 0.
fn parse_bias(text: &str) -> f32 {
    text.trim().parse::<f32>().ok().filter(|v| v.is_finite()).map_or(0.0, |v| v.clamp(-4.0, 4.0))
}

/// `<knee>[,<white>]`, multiples of the mean: a knee over 0, a white above it
/// (`4 * knee` when left out, at least `1.01 * knee`).
fn parse_rolloff(text: &str) -> Option<(f32, f32)> {
    let mut parts = text.split(',').map(|p| p.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0));
    let knee = parts.next().flatten()?;
    let white = parts.next().flatten().unwrap_or(4.0 * knee).max(1.01 * knee);
    Some((knee, white))
}

/// The settings now: the colour's scale, and the knee and white (0, 0: none).
fn settings() -> (f32, (f32, f32)) {
    let stops = f32::from_bits(BIAS.get() as u32);
    let word = ROLLOFF.get();
    (stops.exp2(), (f32::from_bits(word as u32), f32::from_bits((word >> 32) as u32)))
}

/// The shader's roll-off of luminance `l` (same units as `knee` and `white`).
#[cfg(test)]
fn roll(l: f32, knee: f32, white: f32) -> f32 {
    if l <= knee {
        return l;
    }
    let x = l - knee;
    knee + x / (1.0 + x / (white - knee))
}

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    /// The mean's sums ([`SLOTS`] slots of two words).
    sums: ID3D12Resource,
    heaps: Vec<ID3D12DescriptorHeap>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// Made on a thread of its own at the first ask (until then nothing is
/// recorded); one that fails stays absent (said once).
fn pass() -> Option<&'static Pass> {
    static MADE: OnceLock<Option<Pass>> = OnceLock::new();
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if let Some(made) = MADE.get() {
        return made.as_ref();
    }
    if !STARTED.swap(true, Ordering::AcqRel) {
        let spawned = std::thread::Builder::new().name("dilih-highlights-compile".into()).spawn(|| {
            let _ = MADE.set(make());
        });
        if spawned.is_err() {
            let _ = MADE.set(None);
        }
    }
    None
}

fn make() -> Option<Pass> {
    let device = &crate::host::host()?.device;
    let code = match crate::host::compile(&source(),s!("dilih_highlights"), s!("cs_5_1")) {
        Ok(code) => code,
        Err(e) => {
            tracing::warn!(error = %e, "highlights pass (DILIH_EXPOSURE_BIAS, DILIH_HIGHLIGHT_ROLLOFF): the shader did not compile");
            return None;
        }
    };
    // SAFETY: the code's own bytes, the root signature inside it; plain creations.
    let made = unsafe {
        (|| -> windows::core::Result<Pass> {
            let root = device.CreateRootSignature::<ID3D12RootSignature>(0, &code)?;
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let pso = device.CreateComputePipelineState::<ID3D12PipelineState>(&desc)?;
            let buffer = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 256,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut sums: Option<ID3D12Resource> = None;
            // (Committed: zeroed; a buffer in common state is promoted to unordered access on use.)
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &buffer,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut sums,
            )?;
            let mut heaps = Vec::with_capacity(HEAPS);
            for _ in 0..HEAPS {
                heaps.push(device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: VIEWS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })?);
            }
            Ok(Pass { root, pso, sums: sums.ok_or_else(windows::core::Error::empty)?, heaps })
        })()
    };
    match made {
        Ok(pass) => {
            tracing::info!("highlights pass (DILIH_EXPOSURE_BIAS, DILIH_HIGHLIGHT_ROLLOFF) is made");
            Some(pass)
        }
        Err(e) => {
            tracing::warn!(error = %e, "highlights pass (DILIH_EXPOSURE_BIAS, DILIH_HIGHLIGHT_ROLLOFF) was not made");
            None
        }
    }
}

/// The formats the pass reads and writes in place (typed loads of the
/// first are an optional feature the layer already needs: `hostcaps`).
fn takes(format: DXGI_FORMAT) -> bool {
    matches!(format, DXGI_FORMAT_R11G11B10_FLOAT | DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R32G32B32A32_FLOAT)
}

/// Passes recorded (the sums' slot) and the upscaling the last was for.
static RUNS: AtomicU64 = AtomicU64::new(0);
static LAST_ID: AtomicU64 = AtomicU64::new(0);
static NEXT_HEAP: AtomicUsize = AtomicUsize::new(0);

/// After DLSS wrote `output` (in unordered access, `size` from the top left)
/// for upscaling `id`: the pass, if a switch is on. Whether it recorded
/// (it changes the list's heaps, root signature and pipeline).
pub(crate) fn record(list: &ID3D12GraphicsCommandList, output: &ID3D12Resource, size: [u32; 2], id: u64) -> bool {
    let (scale, (knee, white)) = settings();
    if scale == 1.0 && knee == 0.0 {
        return false;
    }
    note(scale, knee, white);
    let Some(pass) = pass() else { return false };
    // SAFETY: a live texture.
    let format = unsafe { output.GetDesc() }.Format;
    if !takes(format) {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(format = format.0, "highlights pass: the upscaled colour's format is not one it takes; left as it is");
        }
        return false;
    }
    let Some(host) = crate::host::host() else { return false };
    let device = &host.device;
    // shortcut: slots follow the order passes are recorded in; lists recorded out of frame
    // order lose one frame's mean (the roll-off skips a frame), fine for a by-eye switch.
    let run = RUNS.fetch_add(1, Ordering::Relaxed);
    let fresh = LAST_ID.swap(id, Ordering::Relaxed) + 1 == id;
    let words: [u32; WORDS] =
        [size[0], size[1], scale.to_bits(), knee.to_bits(), white.to_bits(), (run % u64::from(SLOTS)) as u32, u32::from(fresh), 0];
    let heap = &pass.heaps[NEXT_HEAP.fetch_add(1, Ordering::Relaxed) % HEAPS];
    // SAFETY: an open list; views of live resources in a heap no frame in flight
    // reads (taken in turn); the output is in unordered access already.
    unsafe {
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let cpu = heap.GetCPUDescriptorHandleForHeapStart();
        let texture = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
        };
        device.CreateUnorderedAccessView(Some(output), None::<&ID3D12Resource>, Some(&texture), cpu);
        let raw = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: 64, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default() },
            },
        };
        device.CreateUnorderedAccessView(
            Some(&pass.sums),
            None::<&ID3D12Resource>,
            Some(&raw),
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + step },
        );
        list.ResourceBarrier(&[crate::dxr_decode::uav_barrier()]);
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.SetComputeRootSignature(&pass.root);
        list.SetPipelineState(&pass.pso);
        list.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, heap.GetGPUDescriptorHandleForHeapStart());
        list.Dispatch(size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1);
        list.ResourceBarrier(&[crate::dxr_decode::uav_barrier()]);
    }
    true
}

/// A line when the settings change.
fn note(scale: f32, knee: f32, white: f32) {
    static LAST: Mutex<(f32, f32, f32)> = Mutex::new((1.0, 0.0, 0.0));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last != (scale, knee, white) {
        *last = (scale, knee, white);
        tracing::info!(
            stops = scale.log2(),
            knee,
            white,
            "highlights pass: the upscaled colour is scaled (DILIH_EXPOSURE_BIAS) and rolled off above knee x the mean (DILIH_HIGHLIGHT_ROLLOFF; 0: none)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switches_read_as_written() {
        assert_eq!(parse_bias("-1"), -1.0);
        assert_eq!(parse_bias(" 9 "), 4.0);
        assert_eq!(parse_bias("x"), 0.0);
        assert_eq!(parse_bias(""), 0.0);
        assert_eq!(parse_rolloff("2"), Some((2.0, 8.0)));
        assert_eq!(parse_rolloff("2, 6"), Some((2.0, 6.0)));
        assert_eq!(parse_rolloff("2,1"), Some((2.0, 2.02)));
        assert_eq!(parse_rolloff("0"), None);
        assert_eq!(parse_rolloff("-1,4"), None);
        assert_eq!(rolloff_word(None), 0);
        assert_eq!(bias_word(None), 0);
        let w = rolloff_word(Some("3,9"));
        assert_eq!((f32::from_bits(w as u32), f32::from_bits((w >> 32) as u32)), (3.0, 9.0));
        assert_eq!(f32::from_bits(bias_word(Some("-0.5")) as u32).exp2(), 0.5f32.sqrt());
    }

    #[test]
    fn the_roll_off_bends_over_and_stays_under_white() {
        let (knee, white) = (2.0, 8.0);
        // Below the knee: as it was.
        for l in [0.0, 0.5, 1.0, 2.0] {
            assert_eq!(roll(l, knee, white), l);
        }
        // Above: rising, under white, starting with slope 1 at the knee.
        let mut was = knee;
        for i in 1..2000 {
            let l = knee + i as f32 * 0.05;
            let r = roll(l, knee, white);
            assert!(r > was && r < white, "{l} -> {r}");
            was = r;
        }
        let slope = (roll(knee + 1e-3, knee, white) - knee) / 1e-3;
        assert!((slope - 1.0).abs() < 1e-2, "{slope}");
        assert!(roll(1e9, knee, white) > white - 1e-3);
    }

    #[test]
    fn the_shader_compiles() {
        let code = crate::host::compile(&source(), s!("dilih_highlights"), s!("cs_5_1"));
        assert!(code.is_ok_and(|c| !c.is_empty()));
    }

    #[test]
    fn the_shader_matches_the_rust() {
        assert!(SOURCE.contains("rgb *= (k + x / (1.0 + x / (w - k))) / l;"));
        assert!(SOURCE.contains("[numthreads(8, 8, 1)]") && GROUP == 8);
        assert!(SOURCE.contains("% 3") && SLOTS == 3);
        assert!(takes(DXGI_FORMAT_R11G11B10_FLOAT) && !takes(DXGI_FORMAT_R8G8B8A8_UNORM));
    }
}
