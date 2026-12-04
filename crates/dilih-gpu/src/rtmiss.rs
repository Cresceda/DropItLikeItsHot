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

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::live::{Switch, one};
use crate::pipeline::host::HostPipeline;

pub(crate) const SHADOWS: u8 = 1;
pub(crate) const REFLECT: u8 = 2;
pub(crate) const DIFFUSE: u8 = 4;
pub(crate) const VOLUME: u8 = 8;

/// The program's group by its name (0: none).
pub(crate) fn group(name: &str) -> u8 {
    if name.contains("IrradianceCache") || name.contains("ScreenProbe") || name.contains("DeferredFallback") {
        DIFFUSE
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
    match group {
        SHADOWS => "shadows",
        REFLECT => "reflections",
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

/// The groups switched off now.
fn off() -> u8 {
    OFF.iter().enumerate().fold(0, |m, (i, s)| m | (u8::from(s.on()) << i))
}

/// Binds that took the empty structure since the last frame line.
static MISSED: AtomicU64 = AtomicU64::new(0);

/// Whether a lifted structure bound for `p` is to be the empty one; counted. Each program is
/// named once while any group is off.
pub(crate) fn misses(p: &HostPipeline) -> bool {
    let off = off();
    if off == 0 {
        return false;
    }
    let group = p.stages.iter().fold(0, |g, s| g | s.shader.rt_group);
    tell(p, group);
    if group & off == 0 {
        return false;
    }
    MISSED.fetch_add(1, Relaxed);
    true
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
        assert_eq!(group("CS_IrradianceCache_ShadowTrace_WithFar_00000000"), DIFFUSE);
        assert_eq!(group("CS_ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_43a82a92"), DIFFUSE);
        assert_eq!(group("CS_PPR_Raytrace_00000000"), REFLECT);
        assert_eq!(group("CS_RaytraceVBuffer_ShaderBinning_WithFar_00000000"), REFLECT);
        assert_eq!(group("CS_TransmissionVolumetrics_Tiled_ff333313"), VOLUME);
        assert_eq!(group("CS_CollisionRaytraced_00000000"), 0);
    }
}
