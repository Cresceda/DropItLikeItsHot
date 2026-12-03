//! The picture sharpened on its way to the screen (`DILIH_SHARPEN`, off unless set).
//!
//! `DILIH_SHARPEN=cas[:<0..1>]` or `nis[:<0..1>]` (the strength also in
//! `DILIH_SHARPEN_STRENGTH`; 0.5 when neither says) sharpens what the title's temporal pass
//! left soft. Both kinds used to run only where two presented planes are composed
//! (`crate::compose`: the Series S profile, whose interface is a plane of its own). On the
//! Series X profile the title presents one plane, its interface already on it, and that plane
//! was copied to the screen as it is: there was no sharpening at all, whatever the switches
//! said. Here the one plane is sharpened too, at one of two places:
//!
//! - in front of the title's interface composite ([`before_interface`]): the frame's last draw
//!   into the texture it presents blends the interface over the finished scene, so right
//!   before it the scene is sharpened in place and the interface goes over it untouched (its
//!   text and map keep their own edges, and what frame generation is given as the picture
//!   without the interface is the sharpened one). `DILIH_SHARPEN_EARLY=0`: never there;
//! - else at the present ([`record`]): a frame whose texture was not sharpened at the
//!   composite (none seen: videos, the first frames) goes through the pass on its way to the
//!   back buffer, its interface with it. Not while frame generation runs, which would be shown
//!   a picture that differs everywhere from the one without the interface.
//!
//! Only with `DILIH_SHARPEN` given. `DILIH_CAS` alone (the start script always sets it) still
//! means the two-plane compose only, so a run that did not ask looks as before.
//!
//! `cas` is a contrast-adaptive sharpen written here after the method AMD published as
//! FidelityFX CAS (see `CREDITS.md`): each pixel is moved away from the mean of its four
//! neighbours, by a weight that shrinks where the 3x3 block around it already reaches towards
//! black or white, so flat detail gains the most and hard edges (wires against the sky, text)
//! are not ringed. `sharpened` is the same arithmetic in Rust, which the tests hold the shader
//! to on the card. `nis` is NVIDIA's NVSharpen (`crate::nis`), unchanged.
//!
//! The picture is display-referred at both places. A UNORM texture's values are taken as their
//! square for the arithmetic (close to the light they stand for) and written back as the root,
//! which leaves an unsharpened pixel exactly as it was; one read through an sRGB view already
//! gives light and is written back with the sRGB curve. Float textures (HDR) and formats a
//! shader cannot write are left as they are.
//!
//! Cost on the card at 2560x1440: nine reads and one write a pixel and one copy of the
//! picture, about 0.1 to 0.2 ms on an RTX 5080-class card, and 15 MB of its memory.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, s};

use crate::host::{Host, HostList, transition};
use crate::nis::Sharpen;

/// What the single presented plane is sharpened with: `DILIH_SHARPEN` as written, nothing
/// without it. Read once; the settings menu's choice, once one is made, wins
/// (`crate::menu::live`), so both places below follow it from the next draw or present on.
pub(crate) fn choice() -> Sharpen {
    if let Some(chosen) = crate::menu::live::sharpen() {
        return chosen;
    }
    static CHOICE: OnceLock<Sharpen> = OnceLock::new();
    *CHOICE.get_or_init(|| {
        let var = |name: &str| std::env::var(name).ok();
        let c = choose(var("DILIH_SHARPEN").as_deref(), var("DILIH_SHARPEN_STRENGTH").as_deref());
        if c != Sharpen::Off {
            tracing::info!(choice = ?c, "DILIH_SHARPEN: a picture presented as one plane is sharpened too");
        }
        c
    })
}

/// [`choice`] from the values of `DILIH_SHARPEN` and `DILIH_SHARPEN_STRENGTH`: as the
/// two-plane compose reads them (`crate::nis::choose`), but for `DILIH_CAS`, which is not
/// asked here.
pub(crate) fn choose(sharpen: Option<&str>, strength: Option<&str>) -> Sharpen {
    match sharpen {
        Some(_) => crate::nis::choose(sharpen, strength, None),
        None => Sharpen::Off,
    }
}

/// How a plane of format `plane` is read for a back buffer of format `back`: the view's
/// format, and whether that view gives light (an sRGB view) rather than display-coded values.
/// `None`: the pair is not sharpened.
pub(crate) fn plan(plane: DXGI_FORMAT, back: DXGI_FORMAT) -> Option<(DXGI_FORMAT, bool)> {
    match (back, plane) {
        (DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM) => {
            Some((DXGI_FORMAT_R8G8B8A8_UNORM, false))
        }
        (DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB) => Some((DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, true)),
        (DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R10G10B10A2_TYPELESS | DXGI_FORMAT_R10G10B10A2_UNORM) => {
            Some((DXGI_FORMAT_R10G10B10A2_UNORM, false))
        }
        _ => None,
    }
}

/// The weight of each of the four neighbours where the block has all the room there is, from
/// the strength: -1/8 at 0 (a mild sharpen) to -1/5 at 1.
pub(crate) fn peak(strength: f32) -> f32 {
    -1.0 / (8.0 - 3.0 * strength.clamp(0.0, 1.0))
}

/// The pass's arithmetic for one pixel, on light values from 0 to 1: `block` is the pixel
/// (the fifth) and its eight neighbours, row by row. Each channel by itself, as in the shader.
/// The tests' reference for the shader.
#[cfg(test)]
pub(crate) fn sharpened(block: &[[f32; 3]; 9], peak: f32) -> [f32; 3] {
    let [a, b, c, d, e, f, g, h, i] = *block;
    let mut out = [0.0; 3];
    for k in 0..3 {
        // The least and the most of the cross, then of the whole block: summed, the cross
        // counts twice.
        let cross_least = b[k].min(d[k]).min(f[k]).min(h[k]).min(e[k]);
        let cross_most = b[k].max(d[k]).max(f[k]).max(h[k]).max(e[k]);
        let least = cross_least + cross_least.min(a[k]).min(c[k]).min(g[k]).min(i[k]);
        let most = cross_most + cross_most.max(a[k]).max(c[k]).max(g[k]).max(i[k]);
        // How far the block is from clipping at either end, against how bright it is.
        let room = (least.min(2.0 - most) / most.max(1e-5)).clamp(0.0, 1.0);
        let w = room.sqrt() * peak;
        out[k] = ((e[k] + (b[k] + d[k] + f[k] + h[k]) * w) / (1.0 + 4.0 * w)).clamp(0.0, 1.0);
    }
    out
}

/// The pass. Constants: the neighbours' weight ([`peak`]), whether the view gives light, the
/// picture's size.
const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), DescriptorTable(SRV(t0), UAV(u0))"
cbuffer Set : register(b0) { float peak; uint light_in; uint width; uint height; };
Texture2D<float4> picture : register(t0);
RWTexture2D<float4> sharpened : register(u0);

// A texel's value as light: a UNORM view holds display-coded values, taken as their square
// (undone exactly by the root below); an sRGB view already gives light.
float3 light(float3 c) {
    return light_in != 0 ? c : c * c;
}
float3 light_at(int2 p) {
    return light(picture.Load(int3(clamp(p, int2(0, 0), int2(width, height) - 1), 0)).rgb);
}
// Light as the target holds it: display-coded.
float3 coded(float3 c) {
    float3 out_;
    if (light_in == 0) {
        out_ = sqrt(c);
    } else {
        float3 curve = 1.055 * pow(max(c, 0.0031308), 1.0 / 2.4) - 0.055;
        out_ = lerp(c * 12.92, curve, step(0.0031308, c));
    }
    return out_;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void sharpen(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float4 centre = picture.Load(int3(p, 0));
    // a b c
    // d e f
    // g h i
    float3 a = light_at(p + int2(-1, -1)), b = light_at(p + int2(0, -1)), c = light_at(p + int2(1, -1));
    float3 d = light_at(p + int2(-1, 0)), e = light(centre.rgb), f = light_at(p + int2(1, 0));
    float3 g = light_at(p + int2(-1, 1)), h = light_at(p + int2(0, 1)), i = light_at(p + int2(1, 1));
    // The least and the most of the cross, then of the whole block: summed, the cross counts
    // twice.
    float3 least = min(min(min(b, d), min(f, h)), e);
    float3 most = max(max(max(b, d), max(f, h)), e);
    least += min(least, min(min(a, c), min(g, i)));
    most += max(most, max(max(a, c), max(g, i)));
    // How far the block is from clipping at either end, against how bright it is: all of the
    // weight where there is room, none where a neighbour already sits at black or white.
    float3 room = saturate(min(least, 2.0 - most) / max(most, 1e-5));
    float3 w = sqrt(room) * peak;
    float3 sharp = saturate((e + (b + d + f + h) * w) / (1.0 + 4.0 * w));
    sharpened[at.xy] = float4(coded(sharp), centre.a);
}
"#;

/// The pixels a thread group of the pass covers, each way.
const BLOCK: u32 = 8;

/// A compute pass: its root signature and pipeline.
struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

static CAS: OnceLock<Option<Pass>> = OnceLock::new();

/// The contrast-adaptive pass once it is made; the first ask starts making it on a thread of
/// its own (the picture is copied unsharpened until then), and one that fails to make stays
/// absent (said once).
fn cas_pass() -> Option<&'static Pass> {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if let Some(made) = CAS.get() {
        return made.as_ref();
    }
    if !STARTED.swap(true, Ordering::AcqRel) {
        let spawned = std::thread::Builder::new().name("dilih-sharpen-compile".into()).spawn(|| {
            let _ = CAS.set(make());
        });
        if spawned.is_err() {
            let _ = CAS.set(None);
        }
    }
    None
}

fn make() -> Option<Pass> {
    let host = crate::host::host()?;
    let began = std::time::Instant::now();
    let code = match crate::host::compile(SOURCE, s!("sharpen"), s!("cs_5_1")) {
        Ok(code) => code,
        Err(e) => {
            tracing::warn!(error = %e, "DILIH_SHARPEN=cas: the sharpen shader did not compile; no sharpening of a single plane");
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
            tracing::info!(ms = began.elapsed().as_secs_f64() * 1000.0, "DILIH_SHARPEN=cas: the sharpen pass is made");
            Some(pass)
        }
        Err(e) => {
            tracing::warn!(error = %e, "DILIH_SHARPEN=cas: the sharpen pass was not made; no sharpening of a single plane");
            None
        }
    }
}

/// What the passes keep between frames.
struct State {
    /// Per presenter slot (a present in flight keeps its own): the plane's view, then the
    /// target's.
    views: Vec<ID3D12DescriptorHeap>,
    /// The same pair for the pass in front of the interface composite, a ring: a title list
    /// recorded now has run long before its pair comes round again.
    early_views: Vec<ID3D12DescriptorHeap>,
    early_next: usize,
    /// The texture the sharpened picture is written into, with its size and format. One for
    /// every use: the card runs each pass and the copy after it before the next pass.
    target: Option<(ID3D12Resource, u32, u32, DXGI_FORMAT)>,
    /// Something of ours could not be made: nothing is sharpened from then on.
    failed: bool,
    /// A texture that is not sharpened was said.
    said: bool,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for State {}

static STATE: Mutex<State> =
    Mutex::new(State { views: Vec::new(), early_views: Vec::new(), early_next: 0, target: None, failed: false, said: false });

/// Pairs of views kept for the pass in front of the interface composite.
const EARLY_RING: usize = 8;

/// The host textures the title presents (their addresses; it has two, in turn), noted at
/// their presents, and for each the passes recorded in front of its interface composite that
/// its presents have not met yet.
static PRESENTED: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static PRESENTED_NEXT: AtomicU32 = AtomicU32::new(0);
static EARLY_DONE: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// For each: the frame (plus one) of its last pass in front of the interface composite (one a
/// frame: a second composite of the frame has the first one's interface under it), and its
/// presents since without one.
static EARLY_FRAME: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static EARLY_MISSED: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// Presents of a texture without a pass in front of its interface before it is sharpened at
/// the present instead: a frame shown again as it is was sharpened when it was drawn.
const EARLY_PATIENCE: u32 = 3;

/// Since the start: frames sharpened in front of the interface, at the present, and presents
/// of one plane copied unsharpened with the switch on.
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Counts a present of one plane (`which`: 0 sharpened in front of its interface, 1 at the
/// present, 2 copied unsharpened) and says the counts now and then.
fn counted(which: usize) {
    COUNTS[which].fetch_add(1, Ordering::Relaxed);
    let all: u64 = COUNTS.iter().map(|c| c.load(Ordering::Relaxed)).sum();
    if all == 120 || all.is_multiple_of(3600) {
        tracing::info!(
            before_interface = COUNTS[0].load(Ordering::Relaxed),
            at_present = COUNTS[1].load(Ordering::Relaxed),
            unsharpened = COUNTS[2].load(Ordering::Relaxed),
            "DILIH_SHARPEN: presents of one plane so far, by where the frame was sharpened"
        );
    }
}

/// Whether the frame is sharpened in front of the title's interface composite where one is
/// seen: a sharpening chosen ([`choice`]), and `DILIH_SHARPEN_EARLY` (read once) not 0. Asked at
/// every draw of one triangle.
pub(crate) fn early() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    choice() != Sharpen::Off && *ON.get_or_init(|| crate::switch::default_on("DILIH_SHARPEN_EARLY"))
}

/// A texture of `format`, `width` x `height`, that a shader writes, made in the unordered
/// access state.
fn target(device: &ID3D12Device, width: u32, height: u32, format: DXGI_FORMAT) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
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
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            None,
            &mut made,
        )?;
    }
    made.ok_or_else(windows::core::Error::empty)
}

/// Where the pass is recorded.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// The present of the presenter's slot.
    Present(usize),
    /// A title list, in front of the interface composite.
    Early,
}

/// What one recording of the pass needs.
struct Ready {
    root: &'static ID3D12RootSignature,
    pso: &'static ID3D12PipelineState,
    /// The pass's root constants and its thread groups.
    words: Vec<u32>,
    groups: [u32; 2],
    /// The picture's view, then the target's, in a heap of their own, written.
    views: ID3D12DescriptorHeap,
    /// The texture the pass writes, in the unordered access state.
    target: ID3D12Resource,
}

/// Everything for sharpening `picture` (a texture the title presents) into a texture of
/// `back_format` at `place`: the pass compiled, the target and the views made and written.
/// `None`: this picture is not sharpened (now, or ever: said once where it is the format).
fn ready(kind: Sharpen, host: &Host, place: Place, picture: &ID3D12Resource, back_format: DXGI_FORMAT) -> Option<Ready> {
    // SAFETY: a live texture.
    let d = unsafe { picture.GetDesc() };
    let (w, h) = (d.Width as u32, d.Height);
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state: &mut State = &mut guard;
    if state.failed {
        return None;
    }
    let readable = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && d.DepthOrArraySize == 1
        && d.MipLevels == 1
        && d.SampleDesc.Count == 1
        && !d.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
        && w > 0
        && h > 0;
    // NVSharpen takes display-coded values: not a picture read as light.
    let planned = plan(d.Format, back_format).filter(|(_, light)| readable && !(*light && matches!(kind, Sharpen::Nis(_))));
    let Some((view_format, light)) = planned else {
        if !std::mem::replace(&mut state.said, true) {
            tracing::info!(
                picture = d.Format.0,
                back = back_format.0,
                ?kind,
                "DILIH_SHARPEN: a presented texture of this format is not sharpened"
            );
        }
        return None;
    };
    // The pass, its constants and its thread groups; none until it is compiled.
    let (root, pso, words, groups): (&'static ID3D12RootSignature, &'static ID3D12PipelineState, Vec<u32>, [u32; 2]) = match kind {
        Sharpen::Off => return None,
        Sharpen::Cas(strength) => {
            let pass = cas_pass()?;
            (&pass.root, &pass.pso, vec![peak(strength).to_bits(), u32::from(light), w, h], [w.div_ceil(BLOCK), h.div_ceil(BLOCK)])
        }
        Sharpen::Nis(strength) => {
            let (pass, words) = (crate::nis::pass(false)?, crate::nis::constants(strength, w, h, false)?);
            (&pass.root, &pass.pso, words.to_vec(), [w.div_ceil(crate::nis::BLOCK), h.div_ceil(crate::nis::BLOCK)])
        }
    };
    let fits = matches!(&state.target, Some((_, tw, th, tf)) if (*tw, *th, *tf) == (w, h, back_format));
    if !fits {
        match target(&host.device, w, h, back_format) {
            Ok(t) => state.target = Some((t, w, h, back_format)),
            Err(e) => {
                tracing::warn!(error = %e, w, h, format = back_format.0, "DILIH_SHARPEN: no texture for the sharpened picture; nothing is sharpened");
                state.failed = true;
                return None;
            }
        }
    }
    let target = state.target.as_ref().map(|(t, ..)| t.clone())?;
    // The pair of views of this recording.
    let (wanted, at) = match place {
        Place::Present(slot) => (slot + 1, slot),
        Place::Early => {
            let at = state.early_next;
            state.early_next = (at + 1) % EARLY_RING;
            (EARLY_RING.min(at + 1), at)
        }
    };
    let heaps = if place == Place::Early { &mut state.early_views } else { &mut state.views };
    while heaps.len() < wanted {
        // SAFETY: plain creation.
        let heap = unsafe {
            host.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 2,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
        };
        match heap {
            Ok(heap) => heaps.push(heap),
            Err(e) => {
                tracing::warn!(error = %e, "DILIH_SHARPEN: no views for the sharpen pass; nothing is sharpened");
                state.failed = true;
                return None;
            }
        }
    }
    let views = heaps[at].clone();
    drop(guard);
    // SAFETY: a pair of views no list still to run reads; live textures.
    unsafe {
        let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let cpu = views.GetCPUDescriptorHandleForHeapStart();
        let read = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: view_format,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
        };
        host.device.CreateShaderResourceView(Some(picture), Some(&read), cpu);
        let written = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: back_format,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
        };
        host.device.CreateUnorderedAccessView(
            Some(&target),
            None::<&ID3D12Resource>,
            Some(&written),
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + step },
        );
    }
    Some(Ready { root, pso, words, groups, views, target })
}

/// The pass itself into `list`: the picture (already readable by a compute shader) sharpened
/// into the target, which is left as a copy's source.
///
/// # Safety
/// `list` is open, the picture of `ready`'s views is in a state a compute shader reads it in,
/// and the target is in the unordered access state.
unsafe fn dispatch(list: &ID3D12GraphicsCommandList, ready: &Ready) {
    // SAFETY: as the caller says; the views' heap and the pass are ours.
    unsafe {
        list.SetDescriptorHeaps(&[Some(ready.views.clone())]);
        list.SetComputeRootSignature(ready.root);
        list.SetPipelineState(ready.pso);
        list.SetComputeRoot32BitConstants(0, ready.words.len() as u32, ready.words.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, ready.views.GetGPUDescriptorHandleForHeapStart());
        list.Dispatch(ready.groups[0], ready.groups[1], 1);
        list.ResourceBarrier(&[transition(&ready.target, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
    }
}

/// The place of `texture` among the presented ones, noting it if it is new there.
fn presented(texture: usize) -> usize {
    if let Some(at) = PRESENTED.iter().position(|s| s.load(Ordering::Relaxed) == texture) {
        return at;
    }
    let at = PRESENTED_NEXT.fetch_add(1, Ordering::Relaxed) as usize % PRESENTED.len();
    PRESENTED[at].store(texture, Ordering::Relaxed);
    EARLY_DONE[at].store(0, Ordering::Relaxed);
    EARLY_FRAME[at].store(0, Ordering::Relaxed);
    // (Nothing to wait for where no pass in front of the interface was ever recorded.)
    EARLY_MISSED[at].store(EARLY_PATIENCE, Ordering::Relaxed);
    at
}

/// Whether a present of a texture with `missed` presents since its last pass in front of
/// the interface (this one counted) is sharpened at the present: at once where that place is
/// not used (`early` false), else from the third on.
fn at_present(early: bool, missed: u32) -> bool {
    !early || missed >= EARLY_PATIENCE
}

/// In place of the copy of `plane` into `back` at a present: `plane` sharpened into a texture
/// of ours and that copied into `back`, as `DILIH_SHARPEN` says. `plane` is in the copy-source
/// state and `back` in the copy-destination state, and both are left so. False when nothing
/// was recorded (no switch, a frame already sharpened in front of its interface, a plane that
/// is not sharpened, the pass not made yet): the caller copies the plane as before.
pub(crate) fn record(
    host: &Host,
    copy: &HostList,
    slot: usize,
    plane: &ID3D12Resource,
    back: &ID3D12Resource,
    back_format: DXGI_FORMAT,
) -> bool {
    let kind = choice();
    if kind == Sharpen::Off {
        return false;
    }
    // Sharpened in front of its interface composite already?
    let at = presented(plane.as_raw() as usize);
    if EARLY_DONE[at].fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1)).is_ok() {
        EARLY_MISSED[at].store(0, Ordering::Relaxed);
        counted(0);
        return false;
    }
    let missed = EARLY_MISSED[at].load(Ordering::Relaxed).saturating_add(1);
    EARLY_MISSED[at].store(missed, Ordering::Relaxed);
    // Frame generation is given the picture without the interface: the one shown must be it
    // but for the interface.
    let generated = crate::streamline::hudless_wanted() || crate::streamline::fsr::live_swap_chain();
    let recorded = !generated && at_present(early(), missed) && record_with(kind, host, copy, slot, plane, back, back_format);
    counted(if recorded { 1 } else { 2 });
    recorded
}

/// [`record`] with the kind of sharpening given, whatever was recorded before.
fn record_with(
    kind: Sharpen,
    host: &Host,
    copy: &HostList,
    slot: usize,
    plane: &ID3D12Resource,
    back: &ID3D12Resource,
    back_format: DXGI_FORMAT,
) -> bool {
    let Some(ready) = ready(kind, host, Place::Present(slot), plane, back_format) else {
        return false;
    };
    // SAFETY: an open list of ours; live textures in the states named.
    unsafe {
        let list = &copy.list;
        let (copied, sampled, stored) =
            (D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        list.ResourceBarrier(&[transition(plane, copied, sampled)]);
        dispatch(list, &ready);
        list.ResourceBarrier(&[transition(plane, sampled, copied)]);
        list.CopyResource(back, &ready.target);
        list.ResourceBarrier(&[transition(&ready.target, copied, stored)]);
    }
    // Both live until the list has run, whatever a later present does with the slot.
    copy.keep(&ready.target);
    copy.keep(&ready.views);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        tracing::info!(?kind, format = back_format.0, "DILIH_SHARPEN: a frame is sharpened at its present, its interface with it (first time)");
    }
    true
}

/// Before a draw of `pipeline` into `target` alone (no depth), one triangle: if `target` is a
/// texture the title presents and the draw is the title's interface composite
/// (`crate::streamline::interface_composite`), the target as it is now, the frame without
/// the interface, is sharpened in place, recorded into `list` in front of the draw: the pass
/// into a texture of ours, and that copied back. The target is left as a copy's destination;
/// the draw's own preparation makes it a render target again. Once for each of the texture's
/// presents. True if the pass was recorded: it set its own view heap, compute root signature
/// and pipeline in the host list, which the caller must have set again.
pub(crate) fn before_interface(
    list: &HostList,
    target: crate::object::This,
    pipeline: &crate::pipeline::host::HostPipeline,
) -> bool {
    let kind = choice();
    if kind == Sharpen::Off || !crate::streamline::interface_composite(pipeline) {
        return false;
    }
    let (Some(host), Some(texture)) = (crate::host::host(), crate::resource::host_resource(target)) else {
        return false;
    };
    let shown = texture.as_raw() as usize;
    let Some(at) = PRESENTED.iter().position(|s| s.load(Ordering::Relaxed) == shown) else {
        return false;
    };
    // One a frame: a second composite of the frame would sharpen the interface the first
    // drew. (And never more than two not yet met by their presents: the next frame's list
    // may be recorded before this one's present.)
    let frame = crate::frame::current() + 1;
    if EARLY_FRAME[at].swap(frame, Ordering::Relaxed) == frame || EARLY_DONE[at].load(Ordering::Relaxed) >= 2 {
        return false;
    }
    // SAFETY: a live texture.
    let format = unsafe { texture.GetDesc() }.Format;
    let Some(back_format) = crate::host::swap_format(format) else {
        return false;
    };
    let Some(ready) = ready(kind, host, Place::Early, texture, back_format) else {
        return false;
    };
    const SAMPLED: u32 = 0x40;
    const COPY_DEST: u32 = 0x400;
    crate::list::ensure_state(list, target, SAMPLED);
    // SAFETY: an open list; the target is readable by a compute shader in it, our texture in
    // the unordered access state.
    unsafe { dispatch(&list.list, &ready) };
    crate::list::ensure_state(list, target, COPY_DEST);
    // SAFETY: an open list; the target is a copy's destination in it and ours its source;
    // same size, one level, formats of one family.
    unsafe {
        list.list.CopyResource(texture, &ready.target);
        list.list.ResourceBarrier(&[transition(&ready.target, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
    }
    list.keep(&ready.target);
    list.keep(&ready.views);
    list.keep(texture);
    EARLY_DONE[at].fetch_add(1, Ordering::Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        tracing::info!(
            ?kind,
            format = format.0,
            pipeline = %pipeline.name,
            "DILIH_SHARPEN: the frame is sharpened in front of the title's interface composite (first time)"
        );
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The settings menu's choice reaches both sharpenings at once: the one plane's (with the
    /// place in front of the interface) and the two-plane compose's.
    #[test]
    fn the_menus_choice_is_live() {
        crate::menu::live::set_sharpen("cas:0.5");
        assert_eq!((choice(), crate::nis::choice()), (Sharpen::Cas(0.5), Sharpen::Cas(0.5)));
        assert_eq!(early(), crate::switch::default_on("DILIH_SHARPEN_EARLY"));
        crate::menu::live::set_sharpen("nis:0.8");
        assert_eq!((choice(), crate::nis::choice()), (Sharpen::Nis(0.8), Sharpen::Nis(0.8)));
        crate::menu::live::set_sharpen("off");
        assert_eq!((choice(), crate::nis::choice(), early()), (Sharpen::Off, Sharpen::Off, false));
        crate::menu::live::forget_sharpen();
    }

    #[test]
    fn only_the_sharpen_switch_is_asked() {
        // Without `DILIH_SHARPEN` nothing, whatever the strength says (and `DILIH_CAS` is not read).
        assert_eq!(choose(None, None), Sharpen::Off);
        assert_eq!(choose(None, Some("0.9")), Sharpen::Off);
        assert_eq!(choose(Some("cas"), None), Sharpen::Cas(0.5));
        assert_eq!(choose(Some("cas:0.35"), Some("0.9")), Sharpen::Cas(0.35));
        assert_eq!(choose(Some("cas"), Some("0.9")), Sharpen::Cas(0.9));
        assert_eq!(choose(Some(" NIS:0.8 "), None), Sharpen::Nis(0.8));
        assert_eq!(choose(Some("off"), Some("0.9")), Sharpen::Off);
        assert_eq!(choose(Some("cas:0"), None), Sharpen::Off);
        // A name it does not know is not a sharpen.
        assert_eq!(choose(Some("blur"), Some("0.9")), Sharpen::Off);
    }

    #[test]
    fn the_present_sharpens_only_frames_without_a_pass_before_their_interface() {
        // Without the place in front of the interface: every present.
        assert!(at_present(false, 1));
        // With it: a frame or two without a composite wait (a frame shown again was sharpened
        // when it was drawn), from the third on the present sharpens.
        assert!(!at_present(true, 1));
        assert!(!at_present(true, 2));
        assert!(at_present(true, 3));
        assert!(at_present(true, u32::MAX));
    }

    #[test]
    fn planes_a_shader_can_sharpen() {
        let rgba = DXGI_FORMAT_R8G8B8A8_UNORM;
        assert_eq!(plan(DXGI_FORMAT_R8G8B8A8_TYPELESS, rgba), Some((rgba, false)));
        assert_eq!(plan(rgba, rgba), Some((rgba, false)));
        // An sRGB plane is read as light and coded again for the screen.
        assert_eq!(plan(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, rgba), Some((DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, true)));
        let ten = DXGI_FORMAT_R10G10B10A2_UNORM;
        assert_eq!(plan(DXGI_FORMAT_R10G10B10A2_TYPELESS, ten), Some((ten, false)));
        assert_eq!(plan(ten, ten), Some((ten, false)));
        // Integer views, float planes (HDR), BGRA (no shader writes it everywhere) and mixed
        // pairs are copied as before.
        for (plane, back) in [
            (DXGI_FORMAT_R8G8B8A8_UINT, rgba),
            (DXGI_FORMAT_R10G10B10A2_UINT, ten),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT),
            (DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM),
            (rgba, ten),
            (ten, rgba),
        ] {
            assert_eq!(plan(plane, back), None, "{plane:?} for {back:?}");
        }
    }

    #[test]
    fn the_weight_follows_the_strength() {
        assert_eq!(peak(0.0), -0.125);
        assert_eq!(peak(1.0), -0.2);
        assert_eq!(peak(7.0), -0.2);
        assert_eq!(peak(-1.0), -0.125);
        assert!(peak(0.5) < peak(0.0) && peak(0.5) > peak(1.0));
    }

    /// A block with the same value in every channel.
    fn grey(values: [f32; 9]) -> [[f32; 3]; 9] {
        values.map(|v| [v; 3])
    }

    #[test]
    fn a_flat_block_stays_as_it_is() {
        for v in [0.0, 0.004, 0.25, 0.5, 0.75, 1.0] {
            for strength in [0.0, 0.5, 1.0] {
                let out = sharpened(&grey([v; 9]), peak(strength));
                assert!((out[0] - v).abs() < 1e-6, "{v} at {strength}: {out:?}");
            }
        }
    }

    #[test]
    fn detail_is_moved_away_from_its_surroundings() {
        // A pixel a little brighter than its surroundings gets brighter, one a little darker
        // darker, and more so with more strength.
        let bright = grey([0.4, 0.4, 0.4, 0.4, 0.5, 0.4, 0.4, 0.4, 0.4]);
        let dark = grey([0.5, 0.5, 0.5, 0.5, 0.4, 0.5, 0.5, 0.5, 0.5]);
        let mut last = (0.5, 0.4);
        for strength in [0.0, 0.5, 1.0] {
            let (up, down) = (sharpened(&bright, peak(strength))[0], sharpened(&dark, peak(strength))[0]);
            assert!(up > last.0 && down < last.1, "{strength}: {up} {down}");
            last = (up, down);
        }
        // Along an edge each side moves away from the other.
        let left = grey([0.3, 0.3, 0.6, 0.3, 0.3, 0.6, 0.3, 0.3, 0.6]);
        let right = grey([0.3, 0.6, 0.6, 0.3, 0.6, 0.6, 0.3, 0.6, 0.6]);
        assert!(sharpened(&left, peak(0.5))[0] < 0.3);
        assert!(sharpened(&right, peak(0.5))[0] > 0.6);
    }

    #[test]
    fn hard_edges_get_less_than_soft_detail() {
        // The same step in the middle of the range and against white: the block that already
        // reaches white has no room, so its pixel is left alone, where the other is sharpened.
        let soft = grey([0.4, 0.4, 0.4, 0.4, 0.6, 0.4, 0.4, 0.4, 0.4]);
        let hard = grey([1.0, 1.0, 1.0, 1.0, 0.8, 1.0, 1.0, 1.0, 1.0]);
        let moved_soft = (sharpened(&soft, peak(1.0))[0] - 0.6).abs();
        let moved_hard = (sharpened(&hard, peak(1.0))[0] - 0.8).abs();
        assert!(moved_soft > 0.02, "{moved_soft}");
        assert!(moved_hard < 1e-6, "{moved_hard}");
        // Black text on white, white on black: nothing rings.
        let ink = grey([1.0, 1.0, 1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0]);
        let glow = grey([0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(sharpened(&ink, peak(1.0))[0], 0.0);
        assert_eq!(sharpened(&glow, peak(1.0))[0], 1.0);
    }

    #[test]
    fn the_result_stays_in_range_and_channels_do_not_mix() {
        // Every block of a small set of levels, per channel: in range, and a channel's result
        // is that of a grey block of its values.
        let levels = [0.0f32, 0.1, 0.5, 0.9, 1.0];
        let mut seed = 0x2545_f491u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            levels[(seed % 5) as usize]
        };
        for _ in 0..2000 {
            let block: [[f32; 3]; 9] = std::array::from_fn(|_| [next(), next(), next()]);
            let out = sharpened(&block, peak(1.0));
            for k in 0..3 {
                assert!((0.0..=1.0).contains(&out[k]), "{block:?}: {out:?}");
                let alone = sharpened(&grey(block.map(|texel| texel[k])), peak(1.0))[0];
                assert_eq!(out[k], alone);
            }
        }
    }

    /// The bytes of the test picture at a texel: an edge in red, a ramp in green, a
    /// checkerboard in blue, with a white and a black texel set in it.
    fn picture(x: u32, y: u32) -> [u8; 3] {
        match (x, y) {
            (3, 3) => [255; 3],
            (12, 5) => [0; 3],
            _ => [if x < 8 { 60 } else { 180 }, (20 + 12 * x + 5 * y) as u8, if (x + y).is_multiple_of(2) { 40 } else { 200 }],
        }
    }

    /// On the card: a small picture goes the way a presented plane does, and what lands in
    /// the back buffer's stand-in is what [`sharpened`] gives for the squares of its bytes,
    /// with the alpha as it was. Skipped without a device.
    #[test]
    fn the_pass_writes_what_the_arithmetic_says() {
        const W: u32 = 16;
        const H: u32 = 8;
        const STRENGTH: f32 = 0.7;
        let Some(host) = crate::host::host() else {
            eprintln!("skipping the sharpen pass on the card: no D3D12 device");
            return;
        };
        assert!(CAS.get_or_init(make).is_some(), "the sharpen pass was not made");
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let texture = |flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES| -> ID3D12Resource {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(W),
                Height: H,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: flags,
                ..Default::default()
            };
            let mut made = None;
            // SAFETY: plain creation.
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        state,
                        None,
                        &mut made,
                    )
                    .unwrap()
            };
            made.unwrap()
        };
        let plane = texture(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET);
        let back = texture(D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
        let list = host.new_list().unwrap();
        let cmds = &list.list;
        let (buffer, footprint) = unsafe {
            // The picture, a texel at a time.
            let rtv = host.rtv(Some(&plane), None);
            for y in 0..H {
                for x in 0..W {
                    let [r, g, b] = picture(x, y).map(|v| f32::from(v) / 255.0);
                    let rect = windows::Win32::Foundation::RECT {
                        left: x as i32,
                        top: y as i32,
                        right: x as i32 + 1,
                        bottom: y as i32 + 1,
                    };
                    cmds.ClearRenderTargetView(rtv, &[r, g, b, 128.0 / 255.0], Some(&[rect]));
                }
            }
            cmds.ResourceBarrier(&[transition(&plane, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            assert!(record_with(Sharpen::Cas(STRENGTH), host, &list, 0, &plane, &back, format), "nothing was recorded");
            cmds.ResourceBarrier(&[transition(&back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            // Read back.
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut total = 0;
            host.device.GetCopyableFootprints(&back.GetDesc(), 0, 1, 0, Some(&mut footprint), None, None, Some(&mut total));
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: total,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut buffer: Option<ID3D12Resource> = None;
            host.device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut buffer,
                )
                .unwrap();
            let buffer = buffer.unwrap();
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            cmds.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            (buffer, footprint)
        };
        list.close();
        host.execute(&[&list]);
        // SAFETY: a plain query; the buffer's own mapping, read inside its footprint.
        let got: Vec<[u8; 4]> = unsafe {
            host.device.GetDeviceRemovedReason().unwrap();
            let mut mapped = std::ptr::null_mut();
            buffer.Map(0, None, Some(&mut mapped)).unwrap();
            let start = mapped.cast::<u8>().add(footprint.Offset as usize);
            let pitch = footprint.Footprint.RowPitch as usize;
            let texels = (0..H as usize)
                .flat_map(|y| (0..W as usize).map(move |x| (x, y)))
                .map(|(x, y)| start.add(y * pitch + x * 4).cast::<[u8; 4]>().read_unaligned())
                .collect();
            buffer.Unmap(0, None);
            texels
        };
        // What the arithmetic says, from the squares of the bytes and back through the root.
        let light = |x: i32, y: i32| picture(x.clamp(0, W as i32 - 1) as u32, y.clamp(0, H as i32 - 1) as u32).map(|v| (f32::from(v) / 255.0).powi(2));
        let mut moved = 0;
        for y in 0..H as i32 {
            for x in 0..W as i32 {
                let block: [[f32; 3]; 9] = std::array::from_fn(|n| light(x + n as i32 % 3 - 1, y + n as i32 / 3 - 1));
                let want = sharpened(&block, peak(STRENGTH)).map(|v| (v.sqrt() * 255.0).round() as i32);
                let [r, g, b, a] = got[(y * W as i32 + x) as usize].map(i32::from);
                for (k, (have, want)) in [r, g, b].into_iter().zip(want).enumerate() {
                    assert!((have - want).abs() <= 1, "texel {x},{y} channel {k}: the card wrote {have}, the arithmetic says {want}");
                }
                assert_eq!(a, 128, "texel {x},{y}: the alpha is the plane's");
                moved += usize::from([r, g, b] != picture(x as u32, y as u32).map(i32::from));
            }
        }
        // (The checkerboard and the edge: most of the picture is sharpened.)
        assert!(moved > (W * H / 2) as usize, "only {moved} texels changed");
    }
}
