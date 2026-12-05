//! Traced reflections smoothed before the title's own passes take them
//! (`DILIH_RT_REFLECT_FILTER`, with native ray tracing; off unless set; live).
//!
//! The title traces its reflections at half the picture's size, one ray a texel: a ray its
//! screen-space march resolves takes the light seen on screen, the others go to the
//! ray-tracing structures, where a hit is lit by the hit material's program and a miss takes
//! the sky's light (`CS_RayMiss`). What the structures give is coarser than what the screen
//! shows: their geometry and textures are the title's low-detail ones, a rough surface's rays
//! scatter from texel to texel, and a single ray that finds the sun or a lamp is a spark.
//! In a window that shows as blocks two pixels wide, on glossy wood as streaks of sky.
//!
//! `DILIH_RT_REFLECT_FILTER=<strength>[,<spark>]` runs two passes of ours right after the
//! miss program's dispatch for opaque surfaces, when every traced texel of the frame is in
//! the reflections' image and before the title's screen-space resolve (which then writes its
//! own exact texels over ours) and its temporal pass:
//!
//! - each texel is first held to `spark` times the brightest of its eight neighbours on the
//!   same surface (2 when not given; 0: no bound): a lone spark is no reflection;
//! - then it is moved by `strength` (0 to 1) towards the mean of the texels around it that
//!   lie on its surface's plane (by the picture's depth) and are about as bright (a neighbour
//!   more than a third brighter or darker counts less, one near ten times not at all), over
//!   the eight next to it and then the eight two texels away. Edges in what is reflected
//!   (a roof against the sky) stay; steps of one ray's noise and of the structures' blocks
//!   are evened out.
//!
//! What it cannot do: it has no roughness to go by (the title's material buffers are not
//! bound here), so a mirror and a rough plank get the same passes; a strong setting softens
//! what a mirror shows. The title still filters over time after it.
//!
//! Not yet seen in the game, and one thing is not known: whether the title's programs that
//! light what the rays hit (`CS_RaytracingResolve_*`, one per material) write the image
//! before the miss program or after it. Before: everything traced is smoothed, as meant.
//! After: only the sky of the rays that missed is, and the hits come out as traced. A line in
//! the log says which, from the dispatches themselves ([`note_shading`]): if the hits come
//! after, the passes belong behind the last of them.
//!
//! Cost on the card: two passes over the half-size image (1280x720 for a 2560x1440 picture),
//! 9 reads of the image and about 13 of the depth a texel each: about 0.15 ms on an RTX
//! 5080-class card, and 15 MB of its memory for the texels between the passes.
//!
//! Text of our own passes only: no shader of the title is translated differently, so the
//! shader cache is not keyed by this switch.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

/// What the switch asks for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Set {
    /// How far a texel is moved towards its surroundings, above 0 up to 1.
    pub(crate) strength: f32,
    /// The most a texel is, as a multiple of its brightest neighbour (0: no bound).
    pub(crate) spark: f32,
}

/// `DILIH_RT_REFLECT_FILTER` as written. `None`: off. Pure, for testing.
pub(crate) fn parse(text: &str) -> Option<Set> {
    let mut parts = text.split(',').map(|p| p.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
    let strength = parts.next().flatten().filter(|v| *v > 0.0)?.min(1.0);
    let spark = match parts.next() {
        // Under 1 it would darken texels that are no sparks.
        Some(Some(v)) if v > 0.0 => v.max(1.0),
        Some(Some(_)) => 0.0,
        _ => 2.0,
    };
    Some(Set { strength, spark })
}

/// Live: the set as one word, `strength` in the low half and `spark` in the high (0: off).
static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_RT_REFLECT_FILTER", set_word);

fn set_word(text: Option<&str>) -> u64 {
    text.and_then(parse).map_or(0, |s| u64::from(s.spark.to_bits()) << 32 | u64::from(s.strength.to_bits()))
}

fn word_set(word: u64) -> Option<Set> {
    (word != 0).then(|| Set { strength: f32::from_bits(word as u32), spark: f32::from_bits((word >> 32) as u32) })
}

fn set() -> Option<Set> {
    let set = word_set(SWITCH.get())?;
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            strength = set.strength,
            spark = set.spark,
            "DILIH_RT_REFLECT_FILTER: with native ray tracing the traced reflections are smoothed right after the miss program (live)"
        );
    });
    Some(set)
}

/// Whether the passes run: the switch is set and native ray tracing is on (without it the
/// rays find nothing, and the stand-in for reflections, if any, writes every texel smooth).
pub(crate) fn on() -> bool {
    set().is_some() && crate::hwrt::active()
}

/// The passes. Constants: the strength and the bound, the camera's near plane and half its
/// field of view (as the stand-in takes them), the depth's size, the image's size.
const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=8, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u0)), UAV(u1)"
cbuffer Set : register(b0) {
    float strength; float spark; float near; float tan_y;
    uint width; uint height; uint image_w; uint image_h;
};
Texture2D<float> depth : register(t0);
RWTexture2D<float3> reflected : register(u0);
// The image between the two passes, a texel after the other.
RWStructuredBuffer<float4> between : register(u1);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);
// A texel and the eight around it, row by row (the fifth is the texel itself).
static const int2 AROUND[9] = {
    int2(-1, -1), int2(0, -1), int2(1, -1),
    int2(-1, 0), int2(0, 0), int2(1, 0),
    int2(-1, 1), int2(0, 1), int2(1, 1),
};

// The point seen at a texel of the depth, in metres from the eye (x right, y up, z away).
float3 seen(int2 p) {
    float2 size = float2(width, height);
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}
// The depth's texel under the middle of a texel of the image.
int2 under(int2 q) {
    return int2((float2(q) + 0.5) * float2(width, height) / float2(image_w, image_h));
}
float3 clean(float3 c) {
    return any(isnan(c)) || any(isinf(c)) ? float3(0.0, 0.0, 0.0) : max(c, 0.0);
}
#ifdef FIRST
float3 texel(int2 q) { return clean(reflected[q]); }
static const int STEP = 1;
#else
float3 texel(int2 q) { return between[q.y * image_w + q.x].rgb; }
static const int STEP = 2;
#endif

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void smooth(uint3 at : SV_DispatchThreadID) {
    if (at.x >= image_w || at.y >= image_h) return;
    int2 p = int2(at.xy);
    float3 centre = texel(p);
    int2 full = under(p);
    float3 c = seen(full);
    float3 result = centre;
    // (The sky reflects nothing: its texels go through as they are.)
    if (c.z < 999.0) {
        // The surface's plane, from the depth around the point.
        float3 l = seen(full + int2(-1, 0)), r = seen(full + int2(1, 0));
        float3 u = seen(full + int2(0, -1)), d = seen(full + int2(0, 1));
        float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
        float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
        float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
        float bright = dot(centre, LUMA);
        float3 sum = 0.0;
        float weights = 0.0;
        float brightest = 0.0;
        float on_plane = 0.0;
        for (int j = 0; j < 9; j++) {
            if (j == 4) continue;
            int2 q = p + AROUND[j] * STEP;
            if (q.x < 0 || q.y < 0 || q.x >= int(image_w) || q.y >= int(image_h)) continue;
            // On the same surface: near the point's plane, by its distance from the eye.
            float off = abs(dot(seen(under(q)) - c, n));
            float same = saturate(1.0 - off / (0.02 * c.z + 0.01));
            float3 v = texel(q);
            float b = dot(v, LUMA);
            brightest = max(brightest, b * step(0.5, same));
            on_plane += step(0.5, same);
            // About as bright: all of it within a third, none of it near ten times.
            float apart = abs(b - bright) / (max(b, bright) + 0.02);
            float alike = 1.0 - smoothstep(0.35, 0.9, apart);
            // (The four corners are farther than the four sides.)
            float w = same * alike * ((j & 1) == 0 ? 0.5 : 1.0);
            sum += w * v;
            weights += w;
        }
#ifdef FIRST
        // A lone spark: no brighter than `spark` times the brightest neighbour on its surface
        // (with at least three there to go by).
        if (spark > 0.0 && on_plane >= 3.0 && bright > spark * brightest + 1e-4) {
            centre *= spark * brightest / bright;
            // (It is now as bright as its neighbours: they all count.)
            sum = 0.0;
            weights = 0.0;
            for (int k = 0; k < 9; k++) {
                if (k == 4) continue;
                int2 q = p + AROUND[k];
                if (q.x < 0 || q.y < 0 || q.x >= int(image_w) || q.y >= int(image_h)) continue;
                float off = abs(dot(seen(under(q)) - c, n));
                float w = saturate(1.0 - off / (0.02 * c.z + 0.01)) * ((k & 1) == 0 ? 0.5 : 1.0);
                sum += w * texel(q);
                weights += w;
            }
        }
#endif
        result = lerp(centre, (centre + sum) / (1.0 + weights), strength);
    }
#ifdef FIRST
    between[p.y * image_w + p.x] = float4(result, 1.0);
#else
    reflected[p] = result;
#endif
}
"#;

/// The pass's arithmetic for one texel whose neighbours all lie on its plane (weights of the
/// plane all 1), on brightness alone: `block` is the texel (the fifth) and the eight around
/// it, row by row. The tests' reference for the weights; the shader does it per colour with
/// the brightness as the measure.
#[cfg(test)]
fn smoothed(block: &[f32; 9], set: &Set, first: bool) -> f32 {
    let mut centre = block[4];
    let around = |centre: f32, alike_counts: bool| {
        let (mut sum, mut weights) = (0.0f32, 0.0f32);
        for (j, &b) in block.iter().enumerate() {
            if j == 4 {
                continue;
            }
            let apart = (b - centre).abs() / (b.max(centre) + 0.02);
            let t = ((apart - 0.35) / (0.9 - 0.35)).clamp(0.0, 1.0);
            let alike = if alike_counts { 1.0 - t * t * (3.0 - 2.0 * t) } else { 1.0 };
            let w = alike * if j.is_multiple_of(2) { 0.5 } else { 1.0 };
            sum += w * b;
            weights += w;
        }
        (sum, weights)
    };
    let (mut sum, mut weights) = around(centre, true);
    let brightest = block.iter().enumerate().filter(|(j, _)| *j != 4).map(|(_, b)| *b).fold(0.0f32, f32::max);
    if first && set.spark > 0.0 && centre > set.spark * brightest + 1e-4 {
        centre *= set.spark * brightest / centre;
        (sum, weights) = around(centre, false);
    }
    centre + ((centre + sum) / (1.0 + weights) - centre) * set.strength
}

struct Pass {
    root: ID3D12RootSignature,
    first: ID3D12PipelineState,
    second: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn make(device: &ID3D12Device) -> windows::core::Result<Pass> {
    let mut root: Option<ID3D12RootSignature> = None;
    let mut pipeline = |first: bool| -> windows::core::Result<ID3D12PipelineState> {
        let text = if first { format!("#define FIRST\n{SOURCE}") } else { SOURCE.to_owned() };
        let code = crate::host::compile(&text, s!("smooth"), s!("cs_5_1"))?;
        // SAFETY: the root signature is inside the shader; plain creations.
        unsafe {
            if root.is_none() {
                root = Some(device.CreateRootSignature(0, &code)?);
            }
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            device.CreateComputePipelineState(&desc)
        }
    };
    let first = pipeline(true)?;
    let second = pipeline(false)?;
    Ok(Pass { root: root.ok_or_else(windows::core::Error::empty)?, first, second })
}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        make(&host.device).inspect_err(|e| tracing::warn!(error = %e, "DILIH_RT_REFLECT_FILTER: the passes were not made; reflections stay as traced")).ok()
    })
    .as_ref()
}

/// The texels between the two passes: a buffer of at least `texels` of them (16 bytes each),
/// made bigger when the image is.
fn between(texels: u64) -> Option<ID3D12Resource> {
    struct Held(Option<(ID3D12Resource, u64)>);
    // SAFETY: D3D12 objects are free-threaded.
    unsafe impl Send for Held {}
    static HELD: Mutex<Held> = Mutex::new(Held(None));
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((buffer, room)) = &held.0
        && *room >= texels
    {
        return Some(buffer.clone());
    }
    let buffer = host()?.uav_buffer(texels * 16)?;
    held.0 = Some((buffer.clone(), texels));
    Some(buffer)
}

/// Dispatches of the miss program followed since the start.
static RAN: AtomicU64 = AtomicU64::new(0);

/// Dispatches of the programs that light what the rays hit, recorded on a thread before
/// that thread's miss program for opaque surfaces in the same frame, and after it.
static HITS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

thread_local! {
    /// The frame (plus one) in which this thread recorded the miss program for opaque surfaces.
    static MISSED_IN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Whether a pipeline of that name lights what the rays hit.
fn lights_hits(name: &str) -> bool {
    name.contains("CS_RaytracingResolve")
}

/// A dispatch of the pipeline `name` was recorded (asked only while the passes run): if it
/// lights what the rays hit, it is counted as before or after this thread's miss program of
/// the frame, for the line that says where the passes stand among them.
pub(crate) fn note_shading(name: &str) {
    if !lights_hits(name) {
        return;
    }
    let after = MISSED_IN.get() == crate::frame::current() + 1;
    HITS[usize::from(after)].fetch_add(1, Ordering::Relaxed);
}

/// After the miss program's dispatch for opaque surfaces, in `list` with the program's view
/// heap set: the two passes over the reflections' image `views` names. Replaces the list's
/// compute root signature and pipeline; false if it recorded nothing.
pub(crate) fn after(list: &HostList, views: &crate::ambient::Views) -> bool {
    let Some(set) = set().filter(|_| crate::hwrt::active()) else {
        return false;
    };
    let [w, h] = views.size;
    if w == 0 || h == 0 {
        return false;
    }
    let (Some(pass), Some(texels)) = (pass(), between(u64::from(w) * u64::from(h))) else {
        return false;
    };
    list.keep(&texels);
    // (The near plane and the field of view as the stand-in takes them, `crate::ambient`.)
    let words = [set.strength.to_bits(), set.spark.to_bits(), 0.1f32.to_bits(), 0.45f32.to_bits(), views.depth_size[0], views.depth_size[1], w, h];
    let l = &list.list;
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list with the heap of the views set; the title's program has just used
    // both views, so their textures are in the states these views need; a buffer the list
    // keeps.
    unsafe {
        l.ResourceBarrier(std::slice::from_ref(&barrier));
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.depth);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, texels.GetGPUVirtualAddress());
        for pso in [&pass.first, &pass.second] {
            l.SetPipelineState(pso);
            l.Dispatch(w.div_ceil(8), h.div_ceil(8), 1);
            l.ResourceBarrier(std::slice::from_ref(&barrier));
        }
    }
    MISSED_IN.set(crate::frame::current() + 1);
    let n = RAN.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 || n == 300 || n.is_multiple_of(3600) {
        tracing::info!(
            dispatches = n,
            size = ?views.size,
            depth = ?views.depth_size,
            hits_lit_before = HITS[0].load(Ordering::Relaxed),
            hits_lit_after = HITS[1].load(Ordering::Relaxed),
            "DILIH_RT_REFLECT_FILTER: the traced reflections of opaque surfaces smoothed after the miss program, so far; \
             dispatches of the programs that light what the rays hit recorded before it (smoothed with it) and after it \
             on the same thread and frame (not smoothed: the passes then belong behind them)"
        );
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_reads() {
        for off in ["", "0", "off", "-1", "nan", "x,2"] {
            assert_eq!(parse(off), None, "{off:?}");
        }
        assert_eq!(parse("0.5"), Some(Set { strength: 0.5, spark: 2.0 }));
        assert_eq!(parse(" 0.5 , 3 "), Some(Set { strength: 0.5, spark: 3.0 }));
        // The strength never past all of it; a bound under 1 would darken plain texels.
        assert_eq!(parse("4"), Some(Set { strength: 1.0, spark: 2.0 }));
        assert_eq!(parse("1,0.5"), Some(Set { strength: 1.0, spark: 1.0 }));
        // No bound when it is given as 0; the usual one when it does not read.
        assert_eq!(parse("1,0"), Some(Set { strength: 1.0, spark: 0.0 }));
        assert_eq!(parse("1,x"), Some(Set { strength: 1.0, spark: 2.0 }));
        // The live switch's word holds the same.
        for text in ["0.5", "0.5,3", "1,0", "0.01,1"] {
            assert_eq!(word_set(set_word(Some(text))), parse(text), "{text}");
        }
        assert_eq!(word_set(set_word(Some("0"))), None);
        assert_eq!(word_set(set_word(None)), None);
    }

    const ALL: Set = Set { strength: 1.0, spark: 2.0 };

    #[test]
    fn an_even_surface_stays_and_noise_is_evened() {
        // The same everywhere: nothing moves, at any strength.
        for v in [0.0f32, 0.3, 5.0] {
            assert!((smoothed(&[v; 9], &ALL, true) - v).abs() < 1e-5);
        }
        // A texel a quarter brighter than its surroundings goes most of the way to them.
        let noisy = [1.0, 1.0, 1.0, 1.0, 1.25, 1.0, 1.0, 1.0, 1.0];
        let all = smoothed(&noisy, &ALL, true);
        assert!(all < 1.05 && all > 1.0, "{all}");
        // Half the strength, half the way.
        let half = smoothed(&noisy, &Set { strength: 0.5, ..ALL }, true);
        assert!((half - (1.25 + all) / 2.0).abs() < 1e-5, "{half} {all}");
    }

    #[test]
    fn an_edge_in_what_is_reflected_stays() {
        // A roof against the sky: a dark row over bright ones. The dark texel next to the
        // edge takes nothing from the bright side, the bright one nothing from the dark.
        let dark = [8.0, 8.0, 8.0, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5];
        let bright = [0.5, 0.5, 0.5, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0];
        for first in [true, false] {
            assert!((smoothed(&dark, &ALL, first) - 0.5).abs() < 1e-4);
            assert!((smoothed(&bright, &ALL, first) - 8.0).abs() < 1e-4);
        }
        // A milder step (a third) is evened like noise.
        let mild = [1.3, 1.3, 1.3, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
        assert!(smoothed(&mild, &ALL, true) > 1.05);
    }

    #[test]
    fn a_lone_spark_is_held_to_its_neighbours() {
        let spark = [1.0, 1.0, 1.0, 1.0, 400.0, 1.0, 1.0, 1.0, 1.0];
        // Held to twice its brightest neighbour, then evened with them: near 1.
        let held = smoothed(&spark, &ALL, true);
        assert!(held > 1.0 && held < 1.2, "{held}");
        // Not all the way at less strength, but never the spark it was.
        let part = smoothed(&spark, &Set { strength: 0.25, ..ALL }, true);
        assert!(part <= 2.0 && part > held, "{part}");
        // Without the bound it is an edge like any other and stays.
        let unbound = smoothed(&spark, &Set { spark: 0.0, ..ALL }, true);
        assert!((unbound - 400.0).abs() < 1e-2, "{unbound}");
        // The second pass never bounds (its texels are the first's).
        assert!((smoothed(&spark, &ALL, false) - 400.0).abs() < 1e-2);
        // A texel twice as bright as its neighbours is no spark.
        let lit = [1.0, 1.0, 1.0, 1.0, 2.0, 1.0, 1.0, 1.0, 1.0];
        assert!(smoothed(&lit, &Set { strength: 0.0001, ..ALL }, true) > 1.99);
    }

    #[test]
    fn the_programs_that_light_hits_are_told_by_name() {
        assert!(lights_hits("billboard_nobump:CS_RaytracingResolve_a56bfb9c"));
        assert!(lights_hits("CS_RaytracingResolve_a463d683"));
        for other in ["CS_RayMiss_de6b91a6", "CS_ResolveScreenSpace_0123abcd", "CS_RaytraceVBuffer_RayBinning", ""] {
            assert!(!lights_hits(other), "{other:?}");
        }
    }

    /// Both passes compile with the system's compiler (no device needed).
    #[test]
    fn the_passes_compile() {
        for first in [true, false] {
            let text = if first { format!("#define FIRST\n{SOURCE}") } else { SOURCE.to_owned() };
            crate::host::compile(&text, s!("smooth"), s!("cs_5_1")).unwrap_or_else(|e| panic!("first {first}: {e}"));
        }
    }

    /// The passes are made on the card. Skipped without a device.
    #[test]
    fn the_passes_build() {
        let Some(host) = host() else {
            return;
        };
        make(&host.device).expect("the passes");
    }
}
