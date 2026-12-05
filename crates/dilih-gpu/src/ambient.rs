//! A stand-in for the indirect light the title traces rays for.
//!
//! With the ray-tracing structure builder off (`crate::pipeline::builder_runs`)
//! the title's rays find nothing. Its program that resolves the diffuse light
//! of its screen probes (`CS_ScreenProbes_TemporalResolve_*`) then leaves the
//! sky's light outdoors, nothing indoors (walls are black where no lamp or
//! sun reaches) and, in blocks of the picture's tiles, what the probes'
//! memory held. Right after that program the light is raised to an estimate
//! and bounded by a multiple of it.
//!
//! The estimate here is worked out from the frame instead, so it follows the
//! hour, the room and its lamps by itself: the light the visible surfaces send
//! out (the title keeps it for its own screen traces:
//! `CS_CacheScreenSpaceRadiance`, the frame before) is averaged in 64x36 cells,
//! and every point gets the mean of the cells weighted by the share of its
//! surroundings they cover, as a directional value (first-order harmonics at
//! 160x90 points, taken between them by depth).
//!
//! What it assumes: what is not on screen sends out what is (with a slow
//! mean of the last seconds, so that turning into a dark corner is not black
//! at once). No occlusion but the creases'.
//!
//! `DILIH_AMBIENT`:
//! - unset or `0`/`off`: the title's own output.
//! - a number: that share of the estimate (1: all of it).
//!
//! `DILIH_AMBIENT_SHADE=<strength>,<radius in metres>` sets the creases.
//! `DILIH_AMBIENT_OCCLUSION=<strength>[,<metres>]` and `DILIH_AMBIENT_STEADY=<share>` (both
//! off unless set, [`plus`]): shade from what stands around a point with its light from the
//! open side, and cells that keep a share of their light from frame to frame.
//! `DILIH_AMBIENT_ONCE=1`: one bounce of the title's own light, without the
//! stand-in's light coming back to it ([`once`]).
//!
//! The air of a room is lit by the same probes: without rays they hold the
//! sky's light indoors too, a brown veil at sunset. `DILIH_AMBIENT_AIR`
//! bounds what the air scatters by a multiple of the light around.
//!
//! Reflections are traced too, at half the picture's size: rays the
//! title's screen-space march resolves (`CS_ResolveScreenSpace`) take the
//! light seen on screen; the others go to the structures, find nothing, and
//! `CS_RayMiss` gives each the sky's light from the sky's cube maps (in a
//! cutscene frame, capture haze2: 10 to 30 against 0.01 to 0.1 for the room
//! the eyes and floors are in, and blue). `DILIH_AMBIENT_SPECULAR` puts in,
//! right after that program, the same estimate taken along the reflected
//! direction ([`Role::Miss`]); the screen-space resolve that comes next
//! still writes what it found over it.
//!
//! With native ray tracing the title's rays find something and its traced
//! diffuse light is its own; but where the structures its rays walk are
//! partly wrong, that light flickers, and rooms go black under lit lamps.
//! `DILIH_AMBIENT_RT=<least>,<most>` (off when unset, [`rt_band`]) keeps the
//! estimate running with native ray tracing too, and holds the traced light
//! the resolve left between `least` and `most` times it: its detail inside
//! the band, its swings and black rooms not. Reflections and the air stay
//! the title's.

use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

// DILIH_AMBIENT_OCCLUSION, DILIH_AMBIENT_STEADY: shade from what stands around a point, steadier cells
mod plus;

/// Programs of the title the stand-in follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves the diffuse light.
    Resolve,
    /// Keeps the light visible surfaces send out.
    Radiance,
    /// Adds the lamps' light to what the air scatters (the last program
    /// that writes that volume before it is summed up along the view).
    Air,
    /// Gives the reflection rays that found nothing the sky's light
    /// (`CS_RayMiss`, not `CS_RayMiss_Volumetrics` nor the screen probes').
    Miss,
    /// `CS_SpatialFilterAlpha`: filters the light transparent surfaces and
    /// particles get (glass, smoke, spray, dust) in a 32x16x64 frustum volume
    /// of R11G11B10_FLOAT. With the rays finding nothing it holds the sky's
    /// light indoors too: white specks of dust in the air and glitter on
    /// floors. Right after it, the volume is held to that multiple of the
    /// light around, as the air's is ([`alpha`]).
    Alpha,
}

/// The program's part in this, by its name in the container.
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else if has(b"CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if alpha() > 0.0 && has(b"CS_SpatialFilterAlpha") {
        Some(Role::Alpha)
    } else if is_miss(container) {
        Some(Role::Miss)
    } else {
        None
    }
}

/// `CS_RayMiss_` and the eight hex digits of a variant's hash.
pub(crate) fn is_miss(container: &[u8]) -> bool {
    const NAME: &[u8] = b"CS_RayMiss_";
    container.windows(NAME.len() + 9).any(|w| {
        w.starts_with(NAME) && w[NAME.len()..NAME.len() + 8].iter().all(u8::is_ascii_hexdigit) && w[NAME.len() + 8] == b'_'
    })
}

/// Where the resolve writes the diffuse light (R9G9B9E5 as 32-bit integers)
/// and reads the scene's depth, and where the other writes the light of
/// visible surfaces: root parameter and place in its table, in dwords.
pub(crate) const LIGHT: (u8, u32) = (1, 176);
pub(crate) const DEPTH: (u8, u32) = (0, 464);
pub(crate) const RADIANCE: (u8, u32) = (1, 16);
/// Where the light the air scatters is.
pub(crate) const AIR: (u8, u32) = (1, 32);
/// Where the alpha volume's filter writes its volume ([`Role::Alpha`]).
pub(crate) const ALPHA: (u8, u32) = (1, 24);

/// The most light transparent surfaces and particles get from their volume, as a multiple of the
/// light around (`DILIH_AMBIENT_ALPHA=<multiple>`; unset or 0: what the title has; [`Role::Alpha`]).
pub(crate) fn alpha() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("DILIH_AMBIENT_ALPHA").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
    })
}
/// Where the miss program writes the reflected light (R11G11B10, half the
/// picture's size) and where it reads the depth it is given (a 32-bit depth
/// of the picture's size).
pub(crate) const MISS_LIGHT: (u8, u32) = (1, 104);
pub(crate) const MISS_DEPTH: (u8, u32) = (0, 1000);
/// The miss program's first root constant: which surfaces its rays are of.
pub(crate) const MISS_OPAQUE: u32 = 0;
pub(crate) const MISS_ALPHA: u32 = 1;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Set {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse(set: &str) -> Set {
    let set = set.trim();
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
    match set.strip_prefix("constant:") {
        Some(level) => number(level).map_or(Set::Off, Set::Constant),
        None => number(set).map_or(Set::Off, Set::Estimate),
    }
}

fn set() -> Set {
    static SET: OnceLock<Set> = OnceLock::new();
    *SET.get_or_init(|| parse(&std::env::var("DILIH_AMBIENT").unwrap_or_default()))
}

/// Whether a stand-in is on (for the diffuse light or for reflections):
/// set, and the title's rays find nothing; or, with native RT, the dark lift
/// or the band.
pub(crate) fn on() -> bool {
    ((set() != Set::Off || specular().is_some()) && !crate::pipeline::rays_found())
        || lifting()
        || banding().is_some()
        || rt_specular().is_some()
}

/// `DILIH_AMBIENT_RT_SPECULAR=1` (off by default, for one run's A/B): with native RT, the
/// stand-in for reflections (`DILIH_AMBIENT_SPECULAR=<share>[,<sky>]`, which must be set too)
/// follows the title's miss program as it does without rays: the rays that found nothing take
/// the estimate along the reflected direction, `sky` of the title's sky kept. Made to test a
/// guess, not proven: that the wet sheen on rough wood (run AO17, the railing) is the miss
/// program's sky. AO16, without rays and with this stand-in, shows matte wood, but from
/// another place and in the sun. Water's rays stay the title's. Unset: the title's sky with
/// native RT, as before.
fn rt_specular() -> Option<Specular> {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        let on = rt_specular_switch(std::env::var("DILIH_AMBIENT_RT_SPECULAR").ok().as_deref());
        if on && specular().is_none() {
            tracing::warn!("DILIH_AMBIENT_RT_SPECULAR=1 needs DILIH_AMBIENT_SPECULAR=<share>[,<sky>]: the title's sky kept");
        } else if on {
            tracing::info!("ambient stand-in: with native RT reflections that found nothing take the estimate (DILIH_AMBIENT_RT_SPECULAR)");
        }
        on
    });
    if on && crate::hwrt::active() { specular() } else { None }
}

/// [`rt_specular`]'s switch from its text: on only for `1`. Pure, for testing.
fn rt_specular_switch(text: Option<&str>) -> bool {
    text.is_some_and(|v| v.trim() == "1")
}

/// `DILIH_RT_DARK_LIFT=<share>` (with native RT; off when unset or `0`): the title's traced
/// diffuse light is kept as it is, and only raised where it is darker than `share` of the estimate
/// made from the light the visible surfaces send out. Native RT's probes leave shade and rooms
/// darker than the console's picture (runs AO3-AO9: house fronts and rooms near black). Off by
/// default: at 0.35 (run AO10) the owner found the bright parts too bright.
fn lift() -> f32 {
    static SHARE: OnceLock<f32> = OnceLock::new();
    *SHARE.get_or_init(|| {
        std::env::var("DILIH_RT_DARK_LIFT").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.0)
    })
}

/// Whether the dark lift runs: native RT on and `DILIH_RT_DARK_LIFT` set above 0, and no
/// `DILIH_AMBIENT_RT` band (the band wins).
fn lifting() -> bool {
    lift() > 0.0 && crate::hwrt::active() && rt_band().is_none()
}

/// `DILIH_AMBIENT_RT=<least>,<most>`: with native RT, the title's traced diffuse light is held
/// between `least` and `most` times the estimate.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Band {
    least: f32,
    most: f32,
}

/// The band as written. Both are multiples of the estimate, 0 or more; the top is never under the
/// floor (and at least 0.001), and four times the estimate when left out, as without rays.
fn parse_band(text: &str) -> Option<Band> {
    let mut parts = text.split(',').map(|p| p.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0));
    let least = parts.next().flatten()?;
    let most = parts.next().flatten().unwrap_or(4.0).max(least).max(1e-3);
    Some(Band { least, most })
}

/// `DILIH_AMBIENT_RT_BAND=<least>,<most>` (live; unset: `DILIH_AMBIENT_RT`'s): the band's bounds
/// while the title runs, read as `DILIH_AMBIENT_RT` is. A higher `least` lifts what the traced light
/// darkens (blobs of shade), a lower `most` cuts what it brightens (sparks of light that leaked).
/// Only with the band on (`DILIH_AMBIENT_RT` set at the start).
static BAND_LIVE: crate::live::Switch = crate::live::Switch::new("DILIH_AMBIENT_RT_BAND", band_word);

/// The band as one word for the live switch: `least` in the low half, `most` in the high; 0 unset.
fn band_word(text: Option<&str>) -> u64 {
    text.and_then(parse_band).map_or(0, |b| u64::from(b.most.to_bits()) << 32 | u64::from(b.least.to_bits()))
}

fn word_band(word: u64) -> Option<Band> {
    (word != 0).then(|| Band { least: f32::from_bits(word as u32), most: f32::from_bits((word >> 32) as u32) })
}

fn live_band() -> Option<Band> {
    word_band(BAND_LIVE.get())
}

/// The estimate's share the band is a multiple of, from `DILIH_AMBIENT` as written: its share;
/// 0.8 when it is unset or empty; none when it is turned off or a constant.
const BAND_SHARE: f32 = 0.8;

fn band_share(ambient: Option<&str>) -> Option<f32> {
    match ambient.map(str::trim).filter(|t| !t.is_empty()) {
        None => Some(BAND_SHARE),
        Some(text) => match parse(text) {
            Set::Estimate(share) => Some(share),
            Set::Off | Set::Constant(_) => None,
        },
    }
}

/// The band and the estimate's share it holds the light by, once read (logged once).
fn rt_band() -> Option<(Band, f32)> {
    static SET: OnceLock<Option<(Band, f32)>> = OnceLock::new();
    *SET.get_or_init(|| {
        let text = std::env::var("DILIH_AMBIENT_RT").ok()?;
        let Some(band) = parse_band(&text) else {
            tracing::warn!(set = %text, "DILIH_AMBIENT_RT is not <least>,<most>: no band");
            return None;
        };
        let ambient = std::env::var("DILIH_AMBIENT").ok();
        let Some(share) = band_share(ambient.as_deref()) else {
            tracing::warn!("DILIH_AMBIENT_RT needs DILIH_AMBIENT=<share> (the estimate), not off or a constant: no band");
            return None;
        };
        if ambient.as_deref().map(str::trim).is_none_or(str::is_empty) {
            tracing::info!(share, "DILIH_AMBIENT_RT without DILIH_AMBIENT: the estimate's share is {BAND_SHARE}");
        }
        if text.split(',').count() > 2 {
            tracing::warn!(set = %text, "DILIH_AMBIENT_RT: only <least>,<most> are taken");
        }
        if lift() > 0.0 {
            tracing::info!("DILIH_AMBIENT_RT and DILIH_RT_DARK_LIFT both set: the band wins, the dark lift is left out");
        }
        tracing::info!(
            least = band.least,
            most = band.most,
            share,
            "ambient stand-in: with native RT the traced diffuse light is held in a band of the estimate (DILIH_AMBIENT_RT)"
        );
        Some((band, share))
    })
}

/// `DILIH_AMBIENT_RT_RAISE` (live, on unless `0`): with `DILIH_AMBIENT_RT` set at the start,
/// `=0` leaves the resolve's light as the title left it, so one walk compares band and no band
/// (the band's shader is made at the start; this only skips its raise).
static BAND_RAISE: crate::live::Switch = crate::live::Switch::new("DILIH_AMBIENT_RT_RAISE", crate::live::unless_zero);

/// The band, when it runs: native RT on and `DILIH_AMBIENT_RT` taken.
fn banding() -> Option<(Band, f32)> {
    if crate::hwrt::active() { rt_band() } else { None }
}

/// `DILIH_AMBIENT_SPECULAR=<share>[,<sky>]`: reflections whose rays found
/// nothing take `share` of the estimate along the reflected direction
/// instead of the sky's light; `sky` (0 to 1, 0 if not given) of them stays
/// the title's sky, made no brighter than the estimate. Unset or 0: the
/// title's sky.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Specular {
    share: f32,
    sky: f32,
}

fn parse_specular(set: &str) -> Option<Specular> {
    let mut parts = set.split(',').map(|t| t.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
    let share = parts.next().flatten().filter(|v| *v > 0.0)?;
    let sky = parts.next().flatten().map_or(0.0, |v| v.clamp(0.0, 1.0));
    Some(Specular { share, sky })
}

fn specular() -> Option<Specular> {
    static SET: OnceLock<Option<Specular>> = OnceLock::new();
    *SET.get_or_init(|| parse_specular(&std::env::var("DILIH_AMBIENT_SPECULAR").unwrap_or_default()))
}

/// Whether the stand-in for reflections is set (`DILIH_AMBIENT_SPECULAR`).
pub(crate) fn specular_on() -> bool {
    specular().is_some()
}

/// `DILIH_AMBIENT_SPECULAR_ALPHA=1`: the stand-in for reflections follows the miss program's
/// dispatches for the alpha layer too, not only for opaque surfaces.
pub(crate) fn specular_alpha() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_AMBIENT_SPECULAR_ALPHA").is_ok_and(|v| v.trim() == "1"))
}

/// `DILIH_AMBIENT_ONCE=1`: the estimate is one bounce of the light the
/// title's own lighting put there, not of the stand-in's too.
///
/// The light the visible surfaces send out (the estimate's source) is that of
/// the frame before, which the stand-in had raised: its own light comes back
/// to it, reflected. With a share `level` of what surfaces send out, and
/// surfaces sending out a share `a` of the light they get (`e` their own),
/// the light settles at `level * e / (1 - level * a)` instead of
/// `level * (a * l + e)`: at 0.8 and walls that send out 0.6, 1.9 times
/// one bounce, more near pale surfaces and lamps (the overexposed rooms).
/// With this switch the raise notes, at the 25 places of each cell that the
/// next keep reads, which share of the light there is the title's own; the
/// keep counts each place's light by that share. Light that is the
/// surface's own (lamps) is counted down as well where the stand-in raised
/// it: shortcut, no albedo to tell the two apart.
fn once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_AMBIENT_ONCE").is_some_and(|v| v == "1"))
}

/// The most the air scatters, as a multiple of the light around
/// (`DILIH_AMBIENT_AIR=<multiple>`; unset or 0: what the title has).
fn air() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("DILIH_AMBIENT_AIR").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
    })
}

/// Strength and radius of the creases' shade.
fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| {
        let mut shade = [1.0, 0.6];
        let set = std::env::var("DILIH_AMBIENT_SHADE").unwrap_or_default();
        for (to, v) in shade.iter_mut().zip(set.split(',')) {
            if let Ok(v) = v.trim().parse() {
                *to = v;
            }
        }
        shade
    })
}

/// The programs' text, by `DILIH_AMBIENT_LEFTOVER`: what the raise does with what the title's program left
/// in the image.
/// - unset: kept as far as it can be true, and only where its colour can
///   be the light's here. Memory the program never wrote is of other hues: magenta and violet patches (what
/// - `0`: not kept, only the estimate (the 3070 fork's line).
/// - `1`: kept by its brightness alone.
const HUE: &str = "    float3 hue_was = was / max(dot(was, LUMA), 1e-6);\n    float3 hue_now = found / max(dot(found, LUMA), 1e-6);\n    was *= saturate((1.6 - length(hue_was - hue_now)) / 0.6);\n";

fn source() -> String {
    if banding().is_some() {
        return band_source();
    }
    if lifting() {
        // The dark lift: the title's light kept whole (no bound by the estimate, no hue test), raised
        // to the estimate's share where darker.
        let text = SOURCE.replace(HUE, "").replace("    was *= min(1.0, top / max(has, 1e-6));\n", "");
        return format!("#define FLOOR {:?}\n#define HOLD {:?}\n{text}", floor(), hold());
    }
    let text = match std::env::var("DILIH_AMBIENT_LEFTOVER").as_deref().map(str::trim) {
        Ok("0") => SOURCE.replace(HUE, "").replace("float3 was = unpack(light[p]);", "float3 was = float3(0.0, 0.0, 0.0);"),
        Ok("1") => SOURCE.replace(HUE, ""),
        _ => SOURCE.to_owned(),
    };
    format!("#define FLOOR {:?}\n#define HOLD {:?}\n{text}", floor(), hold())
}

/// `DILIH_AMBIENT_CHROMA_SCRUB=1` (live, off unless `1`; ported from Darner's raise pass, which
/// always does it): where the estimate raises the title's diffuse light (`DILIH_AMBIENT`, or with
/// native RT `DILIH_AMBIENT_RT` / `DILIH_RT_DARK_LIFT`), the light the title left is first cleared
/// of acid green, cyan and magenta (probes that hold no light). The band has no hue test of its
/// own, so without this such light passes it.
static SCRUB: crate::live::Switch = crate::live::Switch::new("DILIH_AMBIENT_CHROMA_SCRUB", crate::live::one);

/// The band's text: the traced light is real light, so no hue test; above, it is bounded by `most`
/// times the estimate (the cbuffer's `most`, brightness only), below raised to `least_now` times it.
fn band_source() -> String {
    format!("#define FLOOR {:?}\n#define HOLD {:?}\n{}", floor(), hold(), SOURCE.replace(HUE, ""))
}

/// `DILIH_AMBIENT_HOLD=<share>` (0 to 0.9; unset or 0: off): the share of a
/// point's light taken from the room's slow mean rather than from what is on
/// the screen now (otherwise 0.2), with that mean falling a quarter as fast
/// as it rises. A room lit by a lamp that leaves the view then darkens
/// slowly instead of at once.
fn hold() -> f32 {
    static SHARE: OnceLock<f32> = OnceLock::new();
    *SHARE.get_or_init(|| {
        let share = std::env::var("DILIH_AMBIENT_HOLD").ok().and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(0.0);
        let share = if share.is_finite() { share.clamp(0.0, 0.9) } else { 0.0 };
        if share > 0.0 {
            tracing::info!(share, "ambient stand-in: the room's slow mean holds its light (DILIH_AMBIENT_HOLD)");
        }
        share
    })
}

/// (Local) `DILIH_AMBIENT_FLOOR=<level>` (unset or 0: none): the least the estimate of the indirect light is,
/// in the image's own units, shaded in creases as the estimate is.
///
/// The estimate is made of the light the visible surfaces send out. In a room with the lamps off, in deep
/// shade and at night there is next to none of it on the screen, and the picture is black where the
/// console's traced light would have a little from the sky and from lamps out of sight.
fn floor() -> f32 {
    static LEVEL: OnceLock<f32> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        std::env::var("DILIH_AMBIENT_FLOOR").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.0)
    })
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=14, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2)"
#define CX 64
#define CY 36
#define CELLS (CX * CY)
#define PX 160
#define PY 90
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; float once;
    uint scrub; float least_now;
};
Texture2D<float> depth : register(t0);
// Cells: the light they send out (then, at CELLS, the slow mean), from
// CELLS + 1 on where they are, from SHARES on the share of the title's own
// light at each of the 25 places of a cell the keep reads (x; y: written).
#define SHARES (2 * CELLS + 1)
RWStructuredBuffer<float4> cells : register(u1);
// Three a point: red, green and blue, each a mean and a direction.
RWStructuredBuffer<float4> points : register(u2);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);
// DILIH_AMBIENT_HOLD: the slow mean's share of a point's light (0: 0.2), the
// mean falling a quarter as fast as it rises.
#ifndef HOLD
#define HOLD 0.0
#endif
static const float MEAN_SHARE = HOLD > 0.0 ? HOLD : 0.2;

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(CX, CY));
        float3 c = max(radiance[p], 0.0);
        c = any(isnan(c)) || any(isinf(c)) ? 0.0 : c;
        // Lamps and glints count, but not for everything.
        c /= max(1.0, dot(c, LUMA) / 20.0);
        // Not the stand-in's own light, reflected (`once`).
        float4 share = cells[SHARES + (at.y * CX + at.x) * 25 + y * 5 + x];
        sum += once > 0.0 && share.y > 0.0 ? c * saturate(share.x) : c;
    }
#ifdef STEADY
    // (DILIH_AMBIENT_STEADY) The cell keeps that share of what it held: a lamp or a glint
    // that crosses the 25 places read fades in and out, it does not switch the room's light.
    float4 held = cells[at.y * CX + at.x];
    float3 now = sum / 25.0;
    cells[at.y * CX + at.x] = float4(held.a > 0.0 ? lerp(now, held.rgb, STEADY) : now, 1.0);
#else
    cells[at.y * CX + at.x] = float4(sum / 25.0, 1.0);
#endif
}
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void mean() {
    float3 sum = 0;
    for (uint i = 0; i < CELLS; i++) sum += cells[i].rgb;
    float4 was = cells[CELLS];
    float3 now = sum / CELLS;
    float rate = (HOLD > 0.0 && dot(now, LUMA) < dot(was.rgb, LUMA)) ? follow * 0.25 : follow;
    cells[CELLS] = float4(was.a > 0.0 ? lerp(was.rgb, now, rate) : now, 1.0);
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(CX, CY)), size);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, p.z * p.z);
}
#endif

#ifdef GATHER
[RootSignature(RS)]
[numthreads(8, 2, 1)]
void gather(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(PX, PY)), size);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    for (uint i = 0; i < CELLS; i++) {
        float4 c = cells[CELLS + 1 + i];
        float3 L = cells[i].rgb;
        float3 d = c.xyz - p;
        float dd = dot(d, d);
        float w = c.w / (dd + r2);
        float3 dir = d / sqrt(dd + 0.25 * r2);
        whole += w;
        toward += w * dir;
        light += w * L;
        red += w * L.r * dir;
        green += w * L.g * dir;
        blue += w * L.b * dir;
    }
    whole = max(whole, 1e-6);
    light /= whole;
    toward /= whole;
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = float4(red / whole - light.r * toward, light.r);
    points[at0 + 1] = float4(green / whole - light.g * toward, light.g);
    points[at0 + 2] = float4(blue / whole - light.b * toward, light.b);
}
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
// No more than a multiple of the light around: of the room as the last
// seconds showed it, and of the surface seen in this direction (towards a
// window the air outside may be as bright as the sky is).
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
    uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    uint at0 = (q.y * PX + q.x) * 3;
    float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
    float far = float(at.z) / float(d);
    float cap = air * lerp(dot(cells[CELLS].rgb, LUMA), dot(seen_there, LUMA), far);
    float3 c = scattered[at];
    float has = dot(c, LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#ifdef REFLECT
RWTexture2D<float3> reflected : register(u0);
// Each texel of the reflections' image (half the picture's size): the light
// the points around send along the reflected direction, as `raise` takes it
// along the normal; `level` is the share, `constant` the share of the
// title's sky kept, made no brighter than that.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void reflect_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float2 size = float2(width, height);
    int2 p = int2((float2(at.xy) + 0.5) * size / float2(w, h));
    float3 c = seen(p, size);
    // Nothing is reflected by the sky.
    if (c.z >= 999.0) return;
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    float3 v = normalize(c);
    float3 ray = v - 2.0 * dot(v, n) * n;
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float wgt = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += wgt * points[at0];
        sg += wgt * points[at0 + 1];
        sb += wgt * points[at0 + 2];
        sum += wgt;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    // Radiance from the first moments: three times the direction's share
    // for an even spread of directions, a little less for a smooth image.
    float3 found = all + 2.0 * float3(dot(sr.xyz, ray), dot(sg.xyz, ray), dot(sb.xyz, ray)) / sum;
    found = clamp(found, 0.1 * all, 3.0 * all);
    found = lerp(found, cells[CELLS].rgb, MEAN_SHARE) * level;
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    float has = dot(was, LUMA);
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#ifdef RAISE
RWTexture2D<uint> light : register(u0);
float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    // How open it is.
    float open = 1.0;
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    if (strength > 0.0 && px >= 1.5 && c.z < 400.0) {
        float sum = 0.0;
        const int N = 12;
        for (int i = 0; i < N; i++) {
            float a = i * 2.399963 + noise * 6.2831853;
            float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
            float3 v = seen(p + int2(round(o)), size) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * c.z - 0.005;
            sum += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
        }
        open = saturate(1.0 - strength * 2.0 * sum / N);
    }
#ifdef REACH
    // (DILIH_AMBIENT_OCCLUSION) What stands around the point, out to REACH metres: as the
    // creases above, over a wider disc of the screen. Each thing seen above the point's own
    // plane shuts out light by the sine of its height over that plane, less the farther it is;
    // and it stands on one side, so the light that does arrive comes from the other: the
    // estimate is read along the normal leant away from what shuts it out (up to 35 degrees;
    // half the dome shut is 32). With the creases the darker of the two counts, not both.
    float3 toward_open = n;
    float reach_px = min(REACH * size.y / (2.0 * tan_y * c.z), 512.0);
    if (reach_px >= 4.0 && c.z < 400.0) {
        const int M = 24;
        float shut = 0.0;
        float3 lean = 0.0;
        for (int j = 0; j < M; j++) {
            float a = j * 2.399963 + noise * 6.2831853 + 1.3;
            float2 o = float2(cos(a), sin(a)) * (sqrt((j + 0.5) / M) * reach_px);
            float3 v = seen(p + int2(round(o)), size) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * c.z - 0.005;
            float w = max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (REACH * REACH));
            shut += w;
            // Where on the point's plane that thing stands.
            float3 flat = v - n * dot(v, n);
            lean -= w * flat / sqrt(dot(flat, flat) + 1e-6);
        }
        open = min(open, saturate(1.0 - REACH_STRENGTH * 2.0 * shut / M));
        lean *= 6.0 / M;
        float lean_len = length(lean);
        toward_open = normalize(n + lean * min(1.0, 0.7 / max(lean_len, 1e-6)));
    }
#endif
    float3 found;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
        light[p] = pack(found);
        return;
    }
    // Between the four points around, those at its own depth first; which
    // four is dithered a little.
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
#ifdef REACH
    float3 facing = toward_open;
#else
    float3 facing = n;
#endif
    found = all + 1.2 * float3(dot(sr.xyz, facing), dot(sg.xyz, facing), dot(sb.xyz, facing)) / sum;
    found = clamp(found, 0.2 * all, 2.5 * all);
    found = lerp(found, cells[CELLS].rgb, MEAN_SHARE) * level * open;
    found = max(found, float3(1.0, 0.98, 0.94) * FLOOR * open);
    float3 was = unpack(light[p]);
    // (`DILIH_AMBIENT_CHROMA_SCRUB`, after Darner's raise pass) The acid green, cyan and
    // magenta of probes that hold no light are left out.
    if (scrub != 0) {
        if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
        if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
        if (was.g > 2.5 * max(was.r, was.b) && was.g > 0.02) was = 0.0;
        if (was.r < 0.35 * min(was.g, was.b) && max(was.g, was.b) > 0.02) was = 0.0;
    }
    // What the program left counts as far as it can be true: the sky's light
    // outdoors, not the blocks of other memory.
    float top = max(dot(found, LUMA) * most, 1e-6);
    float has = dot(was, LUMA);
    was *= min(1.0, top / max(has, 1e-6));
    float3 hue_was = was / max(dot(was, LUMA), 1e-6);
    float3 hue_now = found / max(dot(found, LUMA), 1e-6);
    was *= saturate((1.6 - length(hue_was - hue_now)) / 0.6);
    // Never under `least_now` times the estimate (1 but for the band's floor:
    // `DILIH_AMBIENT_RT`, or `DILIH_AMBIENT_RT_BAND` live).
    float3 now = max(was, found * least_now);
    light[p] = pack(now);
    if (once > 0.0) {
        // At the places the next keep reads, the share of the light that is
        // the title's own.
        float2 gc = (float2(p) + 0.5) / size * float2(CX, CY);
        uint2 cell = min(uint2(gc), uint2(CX - 1, CY - 1));
        uint2 k = min(uint2((gc - float2(cell)) * 5.0), uint2(4, 4));
        uint2 q = uint2((float2(cell) + (float2(k) + 0.5) / 5.0) * size / float2(CX, CY));
        if (q.x == uint(p.x) && q.y == uint(p.y)) {
            float share = dot(was, LUMA) / max(dot(now, LUMA), 1e-6);
            cells[SHARES + (cell.y * CX + cell.x) * 25 + k.y * 5 + k.x] = float4(share, 1.0, 0.0, 0.0);
        }
    }
}
#endif
"#;

/// Bytes of the cells' buffer and of the points'.
const CELLS: u64 = 64 * 36;
const CELL_BYTES: u64 = (2 * CELLS + 1 + 25 * CELLS) * 16;
const POINT_BYTES: u64 = 160 * 90 * 48;

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    air: ID3D12PipelineState,
    reflect: ID3D12PipelineState,
    cells: ID3D12Resource,
    points: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn make(device: &ID3D12Device, buffer: impl Fn(u64) -> Option<ID3D12Resource>) -> windows::core::Result<Pass> {
    let mut root: Option<ID3D12RootSignature> = None;
    // (`DILIH_AMBIENT_OCCLUSION`, `DILIH_AMBIENT_STEADY`: their names in front of each text, `plus`.)
    let mut pipeline = |part: &str, entry| -> windows::core::Result<ID3D12PipelineState> {
        let code = crate::host::compile(&format!("#define {part}\n{}{}", plus::defines(), source()), entry, s!("cs_5_1"))?;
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
    let keep = pipeline("KEEP", s!("keep"))?;
    let mean = pipeline("KEEP", s!("mean"))?;
    let place = pipeline("PLACE", s!("place"))?;
    let gather = pipeline("GATHER", s!("gather"))?;
    let raise = pipeline("RAISE", s!("raise"))?;
    let air = pipeline("AIR", s!("clear_air"))?;
    let reflect = pipeline("REFLECT", s!("reflect_light"))?;
    let made = |bytes| buffer(bytes).ok_or_else(windows::core::Error::empty);
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        keep,
        mean,
        place,
        gather,
        raise,
        air,
        reflect,
        cells: made(CELL_BYTES)?,
        points: made(POINT_BYTES)?,
    })
}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        make(&host.device, |bytes| host.uav_buffer(bytes))
            .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for the indirect light"))
            .ok()
    })
    .as_ref()
}

fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

/// (#75) Dispatches of the title's resolve of the diffuse light since the last line, with the
/// stand-in on: left as the title wrote them (no rays: black indoors and in shade), raised.
pub(crate) static RESOLVES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether the light of a frame has been kept: the estimate has something
/// to begin with.
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What the passes read and write, as views in the heap the list has set.
pub(crate) struct Views {
    /// The image the title's program just wrote.
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The scene's depth, for [`Role::Resolve`].
    pub(crate) depth: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The size of the image, and how many slices it has.
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
    /// The size of the depth (the image's but for [`Role::Miss`]).
    pub(crate) depth_size: [u32; 2],
}

/// For the line every ten seconds: what the stand-in for reflections did.
struct Said {
    /// Dispatches of the miss program it followed, frames they were in,
    /// and those it left as they were: of water, and before a frame's
    /// light was kept (or no tables).
    ran: AtomicU64,
    frames: AtomicU64,
    water: AtomicU64,
    not_ready: AtomicU64,
    last_frame: AtomicU64,
    /// Bit 0 opaque surfaces, 1 alpha, 2 water, 3 others.
    layers: AtomicU64,
}

static SAID_MISS: Said = Said {
    ran: AtomicU64::new(0),
    frames: AtomicU64::new(0),
    water: AtomicU64::new(0),
    not_ready: AtomicU64::new(0),
    last_frame: AtomicU64::new(u64::MAX),
    layers: AtomicU64::new(0),
};

/// What came of a dispatch of the miss program, counted for the line.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum MissNote {
    Ran(u32),
    Water,
    NotReady,
}

/// Counts what came of a dispatch of the miss program; every ten seconds an
/// info line says it, so a run shows that the stand-in ran and where.
pub(crate) fn note_miss(note: MissNote) {
    use AtomicOrdering::Relaxed;
    if specular().is_none() {
        return;
    }
    let s = &SAID_MISS;
    match note {
        MissNote::Ran(layer) => {
            s.ran.fetch_add(1, Relaxed);
            s.layers.fetch_or(1 << layer.min(3), Relaxed);
            let frame = crate::frame::current();
            if s.last_frame.swap(frame, Relaxed) != frame {
                s.frames.fetch_add(1, Relaxed);
            }
        }
        MissNote::Water => {
            s.water.fetch_add(1, Relaxed);
        }
        MissNote::NotReady => {
            s.not_ready.fetch_add(1, Relaxed);
        }
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let Some(since) = *last else {
        *last = Some(now);
        return;
    };
    if now.duration_since(since).as_secs_f32() < 10.0 {
        return;
    }
    *last = Some(now);
    let layers = s.layers.swap(0, Relaxed);
    let named: Vec<&str> = [(1, "opaque"), (2, "alpha"), (4, "water"), (8, "other")]
        .iter()
        .filter(|(bit, _)| layers & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    let Specular { share, sky } = specular().unwrap_or(Specular { share: 0.0, sky: 0.0 });
    tracing::info!(
        "a stand-in for reflections (DILIH_AMBIENT_SPECULAR={share},{sky}) in the last {:.0} s: \
         {} frames, {} dispatches of CS_RayMiss followed (surfaces: {}), each by an estimate along \
         the reflected direction put in right after it (before CS_ResolveScreenSpace); {} of water or the alpha layer \
         and {} before a frame's light was kept left as the title had them",
        now.duration_since(since).as_secs_f32(),
        s.frames.swap(0, Relaxed),
        s.ran.swap(0, Relaxed),
        if named.is_empty() { "none".to_owned() } else { named.join(", ") },
        s.water.swap(0, Relaxed),
        s.not_ready.swap(0, Relaxed),
    );
}

/// After the title's program of that role, in `list` with the program's view
/// heap set. Replaces the list's compute root signature and pipeline; false
/// if it recorded nothing.
pub(crate) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    let Some(pass) = pass() else {
        return false;
    };
    // The share of the estimate, and the constant (for reflections: the
    // share of the title's sky kept); the keep runs for either stand-in.
    let band = banding();
    // (`DILIH_AMBIENT_RT_SPECULAR`) with native RT, the reflections' stand-in too.
    let rt_spec = rt_specular();
    let (level, constant) = if let Some((_, share)) = band {
        // The band: the keep and the resolve's raise only; reflections and the air stay the title's.
        match (role, rt_spec) {
            (Role::Radiance, _) => (0.0, 0.0),
            // (`DILIH_AMBIENT_RT_RAISE=0`, live) the title's light as it left it, the keep still running.
            (Role::Resolve, _) if !BAND_RAISE.on() => return false,
            (Role::Resolve, _) => (share, 0.0f32),
            (Role::Miss, Some(sp)) => (sp.share, sp.sky),
            _ => return false,
        }
    } else if lifting() {
        match (role, rt_spec) {
            (Role::Radiance, _) => (0.0, 0.0),
            (Role::Resolve, _) => (lift(), 0.0f32),
            (Role::Miss, Some(sp)) => (sp.share, sp.sky),
            _ => return false,
        }
    } else if let Some(sp) = rt_spec {
        // Native RT without the band or the lift: the keep and the reflections' stand-in only.
        match role {
            Role::Radiance => (0.0, 0.0),
            Role::Miss => (sp.share, sp.sky),
            _ => return false,
        }
    } else {
        match (role, set(), specular()) {
        (Role::Miss, _, Some(s)) => (s.share, s.sky),
        (Role::Miss, _, None) => return false,
        (Role::Radiance, Set::Off, Some(_)) => (0.0, 0.0),
        (_, Set::Off, _) => return false,
        (_, Set::Estimate(level), _) => (level, 0.0f32),
        (_, Set::Constant(level), _) => (0.0, level),
        }
    };
    let estimate = role == Role::Miss || constant == 0.0;
    if role != Role::Radiance && estimate && !KEPT.load(Ordering::Relaxed) {
        if role == Role::Miss {
            note_miss(MissNote::NotReady);
        }
        return false;
    }
    if role == Role::Alpha && (constant > 0.0 || alpha() == 0.0) {
        return false;
    }
    if role == Role::Air && (constant > 0.0 || air() == 0.0) {
        return false;
    }
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said < 5 {
            *said += 1;
            tracing::info!(?role, size = ?views.size, level, constant, "a stand-in for the indirect light");
        }
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let [strength, radius] = shade();
    let floats = [level, constant, strength, radius, 0.1, 0.45];
    let mut words = [0u32; 14];
    for (to, v) in words.iter_mut().zip(floats) {
        *to = v.to_bits();
    }
    words[6] = views.depth_size[0];
    words[7] = views.depth_size[1];
    words[8] = 0.04f32.to_bits();
    // (`DILIH_AMBIENT_RT_BAND`, live) the band's bounds as set now.
    let now = band.map(|(b, _)| live_band().unwrap_or(b));
    words[9] = now.map_or(4.0f32, |b| b.most).to_bits();
    words[13] = now.map_or(1.0f32, |b| b.least).to_bits();
    words[10] = if role == Role::Alpha { alpha() } else { air() }.to_bits();
    words[11] = if once() { 1.0f32 } else { 0.0 }.to_bits();
    words[12] = u32::from(SCRUB.on());
    let l = &list.list;
    // SAFETY: an open list with the heap of the views set; the title's
    // program has just used both views, so their textures are in the states
    // these views need; buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 14, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.depth);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x, y, z| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            uav_barrier(l);
        };
        match role {
            Role::Radiance => {
                run(&pass.keep, 8, 9, 1);
                run(&pass.mean, 1, 1, 1);
                KEPT.store(true, Ordering::Relaxed);
            }
            Role::Air | Role::Alpha => run(&pass.air, views.size[0].div_ceil(8), views.size[1].div_ceil(8), views.slices.div_ceil(2)),
            Role::Resolve => {
                if constant == 0.0 {
                    run(&pass.place, 8, 9, 1);
                    run(&pass.gather, 20, 45, 1);
                }
                run(&pass.raise, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
            Role::Miss => {
                // The points afresh, from this frame's depth: the diffuse
                // stand-in makes them later in the frame.
                run(&pass.place, 8, 9, 1);
                run(&pass.gather, 20, 45, 1);
                run(&pass.reflect, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rt_reflection_stand_in_is_on_only_for_1() {
        assert!(rt_specular_switch(Some("1")));
        assert!(rt_specular_switch(Some(" 1 ")));
        for off in [None, Some(""), Some("0"), Some("yes")] {
            assert!(!rt_specular_switch(off), "{off:?}");
        }
    }

    #[test]
    fn settings() {
        assert_eq!(parse(""), Set::Off);
        assert_eq!(parse("off"), Set::Off);
        assert_eq!(parse("0"), Set::Off);
        assert_eq!(parse("0.8"), Set::Estimate(0.8));
        assert_eq!(parse("constant:0.3"), Set::Constant(0.3));
        assert_eq!(parse("constant:nan"), Set::Off);
    }

    #[test]
    fn specular_settings() {
        assert_eq!(parse_specular(""), None);
        assert_eq!(parse_specular("0"), None);
        assert_eq!(parse_specular("off"), None);
        assert_eq!(parse_specular("1"), Some(Specular { share: 1.0, sky: 0.0 }));
        assert_eq!(parse_specular("0.6, 0.25"), Some(Specular { share: 0.6, sky: 0.25 }));
        assert_eq!(parse_specular("0.6,7"), Some(Specular { share: 0.6, sky: 1.0 }));
        assert_eq!(parse_specular("0.6,x"), Some(Specular { share: 0.6, sky: 0.0 }));
    }

    #[test]
    fn roles_by_name() {
        assert_eq!(role(b"..CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped.."), Some(Role::Resolve));
        assert_eq!(role(b"..CS_CacheScreenSpaceRadiance_eed2fc35.."), Some(Role::Radiance));
        assert_eq!(role(b"CS_AccumulateLocalLightInscatteringVolume_7e2f5eef"), Some(Role::Air));
        assert_eq!(role(b"CS_TemporalResolve"), None);
        assert_eq!(role(b"..CS_RayMiss_de6b91a6_Wrapped.."), Some(Role::Miss));
        assert_eq!(role(b"..CS_RayMiss_Volumetrics_3c5d8c00_Wrapped.."), None);
        assert_eq!(role(b"..CS_ScreenProbe_RayMiss_80a88544_Wrapped.."), None);
    }

    /// The keep and raise as they act on the light, frame after frame, for
    /// surfaces that send out `a` of the light they get and the title's own
    /// light `title` on each (`DILIH_AMBIENT_ONCE`'s model): the light it
    /// settles at on each surface.
    fn settle(level: f32, a: f32, title: &[f32], once: bool) -> Vec<f32> {
        let mut light = title.to_vec();
        let mut share = vec![1.0f32; title.len()];
        for _ in 0..500 {
            // Keep: what the surfaces sent out (the frame before), counted by
            // the share of the title's own light there with `once`.
            let sent: f32 = light
                .iter()
                .zip(&share)
                .map(|(l, s)| a * l * if once { *s } else { 1.0 })
                .sum::<f32>()
                / title.len() as f32;
            // Raise: never below the title's own light.
            for (i, t) in title.iter().enumerate() {
                light[i] = t.max(level * sent);
                share[i] = t / light[i].max(1e-6);
            }
        }
        light
    }

    /// Without it the stand-in's own light comes back to it: a lit wall and a
    /// dark one settle at `level a t / 2 / (1 - level a / 2)` on the dark one,
    /// a third more than one bounce at walls that send out 0.6, three
    /// quarters more at 0.9. With it, one bounce of the title's light.
    #[test]
    fn once_is_one_bounce_of_the_titles_light() {
        for a in [0.6f32, 0.9] {
            let one_bounce = 0.8 * a * 1.0 / 2.0;
            let fed = settle(0.8, a, &[1.0, 0.0], false)[1];
            let once = settle(0.8, a, &[1.0, 0.0], true)[1];
            assert!(
                (fed - one_bounce / (1.0 - 0.8 * a / 2.0)).abs() < 1e-4,
                "a={a}: fed back {fed}"
            );
            assert!((once - one_bounce).abs() < 1e-4, "a={a}: once {once}");
            assert!(fed > 1.3 * once);
        }
        // Where the title's light is above the estimate nothing changes.
        assert_eq!(settle(0.8, 0.6, &[1.0, 1.0], true), vec![1.0, 1.0]);
    }

    /// The passes compile with the system's compiler and the host takes them.
    #[test]
    fn the_passes_build() {
        let Some(host) = host() else {
            return;
        };
        make(&host.device, |bytes| host.uav_buffer(bytes)).expect("the passes");
    }

    #[test]
    fn band_settings() {
        assert_eq!(parse_band("0.7,1.5"), Some(Band { least: 0.7, most: 1.5 }));
        assert_eq!(parse_band(" 1 , 1 "), Some(Band { least: 1.0, most: 1.0 }));
        // The top is never under the floor; left out, four times.
        assert_eq!(parse_band("2,1"), Some(Band { least: 2.0, most: 2.0 }));
        assert_eq!(parse_band("0.7"), Some(Band { least: 0.7, most: 4.0 }));
        assert_eq!(parse_band("0.7,x"), Some(Band { least: 0.7, most: 4.0 }));
        assert_eq!(parse_band("0,0"), Some(Band { least: 0.0, most: 1e-3 }));
        assert_eq!(parse_band(""), None);
        assert_eq!(parse_band("x,1"), None);
        assert_eq!(parse_band("-1,1"), None);
        assert_eq!(parse_band("nan,1"), None);
    }

    #[test]
    fn the_live_band_goes_through_one_word() {
        for text in ["0.7,1.5", "1,1", "0,0", "1.2", "0,2"] {
            assert_eq!(word_band(band_word(Some(text))), parse_band(text), "{text}");
        }
        assert_eq!(word_band(band_word(None)), None);
        assert_eq!(word_band(band_word(Some("x"))), None);
    }

    #[test]
    fn band_share_follows_ambient() {
        assert_eq!(band_share(None), Some(0.8));
        assert_eq!(band_share(Some("  ")), Some(0.8));
        assert_eq!(band_share(Some("0.6")), Some(0.6));
        assert_eq!(band_share(Some("0")), None);
        assert_eq!(band_share(Some("off")), None);
        assert_eq!(band_share(Some("constant:0.3")), None);
    }

    /// The band's text: no hue test, the bound by `most` kept, the floor at `least_now`; and it
    /// compiles.
    #[test]
    fn the_band_text() {
        let text = band_source();
        assert!(text.starts_with("#define FLOOR"));
        assert!(!text.contains("hue_was"));
        assert!(text.contains("was *= min(1.0, top / max(has, 1e-6));"));
        assert!(text.contains("float3 now = max(was, found * least_now);"));
        // The scrub (`DILIH_AMBIENT_CHROMA_SCRUB`) is in the band's text, before the bound.
        let scrub = text.find("if (scrub != 0)").expect("the scrub");
        assert!(scrub < text.find("float top = max(dot(found, LUMA) * most").unwrap());
        for (part, entry) in [("KEEP", s!("keep")), ("KEEP", s!("mean")), ("RAISE", s!("raise"))] {
            crate::host::compile(&format!("#define {part}\n{text}"), entry, s!("cs_5_1")).expect(part);
        }
    }

    /// With `DILIH_AMBIENT_HOLD` set, the passes that read the slow mean
    /// still compile.
    #[test]
    fn the_passes_compile_with_hold() {
        for (part, entry) in [("KEEP", s!("mean")), ("RAISE", s!("raise")), ("REFLECT", s!("reflect_light"))] {
            let text = format!("#define {part}\n#define FLOOR 0.0\n#define HOLD 0.5\n{SOURCE}");
            crate::host::compile(&text, entry, s!("cs_5_1")).expect(part);
        }
    }
}
