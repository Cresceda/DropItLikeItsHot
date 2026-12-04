//! Live switches that make one group of the title's ray-traced effects miss every ray
//! (`DILIH_RT_OFF_SHADOWS`, `_REFLECT`, `_DIFFUSE`, `_VOLUME`; all off unless `1`).
//!
//! For bisecting a fault of native ray tracing in one run (`DILIH_LIVE_FILE`): a program of the
//! group whose ray queries were lifted (native ray tracing, `DILIH_RT_NATIVE=1`) is bound the
//! empty top level in place of the title's, so its rays find nothing. What each effect does
//! with a miss is the title's own: shadow rays leave the point lit, reflection and probe rays
//! see the sky, volumetric rays see no occluder. Nothing is skipped, so no output goes stale,
//! and the programs keep their pipelines and tables.
//!
//! The groups, by the program's name (as its container carries it):
//! - shadows: `Shadow` (`CS_TraceShadowRays_*`, `CS_RTShadowTrace*`, `CS_RTDistantShadowTrace*`,
//!   `CS_RaytraceShadows_*`, `CS_LaserLightShadowRaytracing*`, `CS_GenerateShadowMasks_Raytraced*`),
//!   not the irradiance cache's;
//! - reflections: `PPR_Raytrace`, `RaytraceVBuffer`, `RaytracingResolve`;
//! - diffuse (indirect): `ScreenProbe`, `IrradianceCache`, `DeferredFallback`;
//! - volume: `Volumetric`.
//!
//! Live: read at each bind of a lifted structure (a frame half with and half without is a frame
//! whose rays half miss, no harm). With any of them on, each lifted program is named once in the
//! log with its group, so programs outside every group are seen too.
//!
//! Finer, for the diffuse group (also live, at each bind):
//! - `DILIH_RT_OFF_GI=<bits>`: only these diffuse programs miss: `1` the screen probes
//!   (`ScreenProbe`), `2` the irradiance cache's gathers (`IrradianceCache`, not its shadow
//!   trace), `4` the deferred fallback (`DeferredFallback`), `8` the irradiance cache's light
//!   visibility (`IrradianceCache` with `ShadowTrace`: lamps and sun seen from the cache);
//!   `15` is `DILIH_RT_OFF_DIFFUSE=1`.
//! - `DILIH_RT_OFF_SLOTS=<bits>`: whatever the switches above make miss, only the program's lifted
//!   structures whose place among its own is a set bit (`1` its first, `2` its second, ...; a
//!   `WithFar` program binds a near and a far top level). Unset or `0`: all of them. Each program
//!   is named once with the console address and table place of each of its structures, so the
//!   places can be told apart.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::live::{Switch, number, one};
use crate::pipeline::host::HostPipeline;

pub(crate) const SHADOWS: u8 = 1;
pub(crate) const REFLECT: u8 = 2;
pub(crate) const DIFFUSE: u8 = 4;
pub(crate) const VOLUME: u8 = 8;
/// Within [`DIFFUSE`]: the screen probes, the irradiance cache, the deferred fallback.
pub(crate) const PROBES: u8 = 16;
pub(crate) const IRRADIANCE: u8 = 32;
pub(crate) const FALLBACK: u8 = 64;
pub(crate) const CACHE_SHADOW: u8 = 128;
/// The diffuse programs' own bits.
const GI: u8 = PROBES | IRRADIANCE | FALLBACK | CACHE_SHADOW;

/// The program's group by its name (0: none).
pub(crate) fn group(name: &str) -> u8 {
    if name.contains("IrradianceCache") && name.contains("ShadowTrace") {
        DIFFUSE | CACHE_SHADOW
    } else if name.contains("IrradianceCache") {
        DIFFUSE | IRRADIANCE
    } else if name.contains("ScreenProbe") {
        DIFFUSE | PROBES
    } else if name.contains("DeferredFallback") {
        DIFFUSE | FALLBACK
    } else if name.contains("Shadow") {
        SHADOWS
    } else if name.contains("PPR_Raytrace") || name.contains("RaytraceVBuffer") || name.contains("RaytracingResolve") {
        REFLECT
    } else if name.contains("Volumetric") {
        VOLUME
    } else {
        0
    }
}

fn group_name(group: u8) -> &'static str {
    match group & 15 {
        SHADOWS => "shadows",
        REFLECT => "reflections",
        DIFFUSE if group & PROBES != 0 => "diffuse (screen probes)",
        DIFFUSE if group & IRRADIANCE != 0 => "diffuse (irradiance cache)",
        DIFFUSE if group & CACHE_SHADOW != 0 => "diffuse (irradiance cache light visibility)",
        DIFFUSE if group & FALLBACK != 0 => "diffuse (deferred fallback)",
        DIFFUSE => "diffuse",
        VOLUME => "volume",
        _ => "none",
    }
}

static OFF: [Switch; 4] = [
    Switch::new("DILIH_RT_OFF_SHADOWS", one),
    Switch::new("DILIH_RT_OFF_REFLECT", one),
    Switch::new("DILIH_RT_OFF_DIFFUSE", one),
    Switch::new("DILIH_RT_OFF_VOLUME", one),
];

/// `DILIH_RT_OFF_GI` (bits 1, 2, 4, 8: [`PROBES`], [`IRRADIANCE`], [`FALLBACK`], [`CACHE_SHADOW`]).
static OFF_GI: Switch = Switch::new("DILIH_RT_OFF_GI", number);
/// `DILIH_RT_OFF_SLOTS` (bit n: a program's n-th lifted structure; 0 all).
static OFF_SLOTS: Switch = Switch::new("DILIH_RT_OFF_SLOTS", number);

/// The groups switched off now; the diffuse programs of `DILIH_RT_OFF_GI` as their bits
/// ([`PROBES`], ...).
fn off() -> u8 {
    let groups = OFF.iter().enumerate().fold(0, |m, (i, s)| m | (u8::from(s.on()) << i));
    groups | (((OFF_GI.get() & 15) as u8) << 4)
}

/// Whether a program of `group` misses with `off` ([`off`]).
fn hit_by(group: u8, off: u8) -> bool {
    group & off & 15 != 0 || group & off & GI != 0
}

/// Whether the structure at place `place` among a program's lifted ones misses with the slot
/// mask `slots` (0: every place).
fn place_hit(place: u8, slots: u64) -> bool {
    slots == 0 || (place < 64 && slots >> place & 1 != 0)
}

/// Binds that took the empty structure since the last frame line.
static MISSED: AtomicU64 = AtomicU64::new(0);

/// Whether a lifted structure bound for `p` is to be the empty one; counted. `place`: its place
/// among the program's lifted structures; `console_va` and `(table, dword)`: whose it is (for
/// the log). Each program is named once while any group is off.
pub(crate) fn misses(p: &HostPipeline, place: u8, console_va: u64, table: (u8, u32)) -> bool {
    let off = off();
    if off == 0 {
        return false;
    }
    let group = p.stages.iter().fold(0, |g, s| g | s.shader.rt_group);
    tell(p, group);
    tell_place(p, place, console_va, table);
    if !hit_by(group, off) || !place_hit(place, OFF_SLOTS.get()) {
        return false;
    }
    MISSED.fetch_add(1, Relaxed);
    true
}

/// Names each place of a program's lifted structures once (`DILIH_RT_OFF_SLOTS`).
fn tell_place(p: &HostPipeline, place: u8, console_va: u64, table: (u8, u32)) {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static TOLD: OnceLock<Mutex<HashSet<(String, u8)>>> = OnceLock::new();
    let Some(stage) = p.stages.first() else { return };
    let mut told = TOLD.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if told.len() < 512 && told.insert((stage.shader.hash.clone(), place)) {
        tracing::info!(
            hash = %stage.shader.hash,
            "rt off (DILIH_RT_OFF_SLOTS): place {place} (bit {:#x}) is the structure of table {} dword {} (console {console_va:#x} now)",
            1u64 << place.min(63),
            table.0,
            table.1
        );
    }
}

fn tell(p: &HostPipeline, group: u8) {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static TOLD: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let Some(stage) = p.stages.first() else { return };
    let mut told = TOLD.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if told.len() < 256 && told.insert(stage.shader.hash.clone()) {
        let names: Vec<String> = p.stages.iter().filter_map(|s| s.shader.program_name()).collect();
        tracing::info!(group = group_name(group), hash = %stage.shader.hash, "rt off (DILIH_RT_OFF_*): a lifted program: {}", names.join(" + "));
    }
}

/// For the frame lines: the binds made to miss since the last one.
pub(crate) fn line(frames: f64) {
    let n = MISSED.swap(0, Relaxed);
    if n > 0 {
        tracing::info!(
            off = off(),
            "rt off (DILIH_RT_OFF_*): lifted structures bound empty per frame: {:.2}",
            n as f64 / frames.max(1.0)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_fall_in_their_groups() {
        assert_eq!(group("CS_TraceShadowRays_Fullres_f554d195"), SHADOWS);
        assert_eq!(group("CS_RTShadowTrace32TemporalHQ_Tiled_00000000"), SHADOWS);
        assert_eq!(group("CS_IrradianceCache_ShadowTrace_WithFar_00000000"), DIFFUSE | CACHE_SHADOW);
        assert_eq!(group("CS_IrradianceCache_GatherVBuffer_WithFar_00000000"), DIFFUSE | IRRADIANCE);
        assert_eq!(group("CS_ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_43a82a92"), DIFFUSE | PROBES);
        assert_eq!(group("CS_DeferredFallback_00000000") & DIFFUSE, DIFFUSE);
        assert_eq!(group("CS_PPR_Raytrace_00000000"), REFLECT);
        assert_eq!(group("CS_RaytraceVBuffer_ShaderBinning_WithFar_00000000"), REFLECT);
        assert_eq!(group("CS_TransmissionVolumetrics_Tiled_ff333313"), VOLUME);
        assert_eq!(group("CS_CollisionRaytraced_00000000"), 0);
    }

    #[test]
    fn the_diffuse_programs_miss_one_by_one() {
        let probes = group("CS_ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar_43a82a92");
        let cache = group("CS_IrradianceCache_GatherVBuffer_WithFar_00000000");
        let lamps = group("CS_IrradianceCache_ShadowTrace_WithFar_00000000");
        let shadow = group("CS_TraceShadowRays_Fullres_f554d195");
        // DILIH_RT_OFF_DIFFUSE=1: both.
        assert!(hit_by(probes, DIFFUSE) && hit_by(cache, DIFFUSE) && !hit_by(shadow, DIFFUSE));
        // DILIH_RT_OFF_GI=1: the probes only; =2: the cache only.
        assert!(hit_by(probes, PROBES) && !hit_by(cache, PROBES) && !hit_by(shadow, PROBES));
        assert!(!hit_by(probes, IRRADIANCE) && hit_by(cache, IRRADIANCE) && !hit_by(lamps, IRRADIANCE));
        // DILIH_RT_OFF_GI=8: the cache's light visibility only.
        assert!(hit_by(lamps, CACHE_SHADOW) && !hit_by(cache, CACHE_SHADOW) && hit_by(lamps, DIFFUSE));
        assert!(hit_by(shadow, SHADOWS) && !hit_by(probes, SHADOWS));
    }

    #[test]
    fn slots_pick_places() {
        assert!(place_hit(0, 0) && place_hit(5, 0));
        assert!(place_hit(1, 2) && !place_hit(0, 2) && !place_hit(2, 2));
        assert!(place_hit(0, 3) && place_hit(1, 3) && !place_hit(70, 1));
    }
}
