//! The title's own ray-tracing denoisers left out while DLSS Ray Reconstruction does the
//! upscaling (`DILIH_RR_SKIP_DENOISE`; off unless set; live).
//!
//! Ray reconstruction is meant to denoise the raw ray-traced signal; with the title's denoisers
//! still running it works on top of them and the card pays for both. This leaves chosen
//! denoiser passes out at their dispatch (direct and indirect), only while ray reconstruction
//! actually did a recent frame's upscaling ([`crate::streamline::rr::active`]); asked for
//! without it, the log says so once and nothing is left out.
//!
//! A pass left out writes nothing: what it would have written keeps its last contents. Which
//! bound view is a pass's noisy input and which its output is not known here (the title binds
//! by descriptor table), so nothing is copied forward. A pass whose output the lighting
//! composite reads then shows a frozen or smeared effect: the A/B screenshots say which group
//! keeps a valid frame and the profile what each one costs.
//!
//! The value: `all` (or `1`) for every pass below, else a list (`,`, `+` or spaces) of groups
//! (`reflect`, `shadow`, `gi`, `history`), pass names (`CS_` may be left out, any case) or the
//! 16-digit hashes the log names shaders by. `0` or unset: none. Read at each dispatch of a
//! listed pass, so a frame half with, half without is the worst a change does.
//!
//! With `DILIH_PSO_PROF=1` each pass's card time is kept from the profile windows in which it
//! ran, and the frame line gives it next to the passes left out: the time saved by name.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::live::Switch;
use crate::pipeline::host::HostPipeline;

/// A denoiser pass: the start of its program's name (as its container carries it), its group,
/// and the hashes it was seen with (AO runs; empty: found by name only).
pub(crate) struct Pass {
    pub name: &'static str,
    pub group: &'static str,
    pub hashes: &'static [&'static str],
}

/// The title's denoiser passes. Card ms at 1440p native RT (AO219: each under 0.3 ms, below its
/// top 15; others from AO166/AO174/AO180) are in the commit's report, not here.
pub(crate) const PASSES: [Pass; 14] = [
    // Reflections: spatial, variance and temporal filters per surface (opaque, glass, water).
    Pass { name: "CS_SpatialFilter_Std", group: "reflect", hashes: &[] },
    Pass { name: "CS_SpatialFilterAlpha", group: "reflect", hashes: &["0b922bb75dab88ed"] },
    Pass { name: "CS_VarianceFilterAlpha", group: "reflect", hashes: &["5964b734c70b91eb"] },
    Pass { name: "CS_TemporalResolve2_Opaque", group: "reflect", hashes: &["71883e40620a567a"] },
    Pass { name: "CS_TemporalResolve1_Alpha", group: "reflect", hashes: &["34992f2b65a789a5"] },
    Pass { name: "CS_TemporalResolve2_Water", group: "reflect", hashes: &["9a33a94e28209a2f"] },
    // Ray-traced shadow mask.
    Pass { name: "CS_DenoiseShadowMaskLDSPacked", group: "shadow", hashes: &["0ea6fac38d096770"] },
    // Diffuse: the screen probes' and irradiance cache's filters.
    Pass { name: "CS_Primary_SpatialFilter", group: "gi", hashes: &["27eda70a9b51b1b7"] },
    Pass { name: "CS_IrradianceCache_SpatialFilter", group: "gi", hashes: &["24da8a76ee9d2bda"] },
    Pass { name: "CS_ScreenProbes_TemporalResolve", group: "gi", hashes: &["34fb51b8a0312e82"] },
    Pass { name: "CS_ScreenProbes_RadianceSpatialFilter", group: "gi", hashes: &["8cb27ccf2d50c606"] },
    Pass { name: "CS_ScreenProbes_ResponsivenessSpatialFilter", group: "gi", hashes: &["51b2cf55e244b3f5"] },
    // History upkeep (what they feed is not known).
    Pass { name: "CS_Disocclusion", group: "history", hashes: &["488b12f581b37bfc"] },
    Pass { name: "CS_UpdateHistory", group: "history", hashes: &["6fad2980c2774c90"] },
];

const ALL: u64 = (1 << PASSES.len()) - 1;

/// The pass a program is, by its name (a material prefix `name:` and a hash suffix allowed) or,
/// failing that, by its hash: its index plus one (0: none).
pub(crate) fn pass_of(name: Option<&str>, hash: &str) -> u8 {
    let by_name = name.and_then(|n| PASSES.iter().position(|p| n.contains(p.name)));
    let by_hash = || PASSES.iter().position(|p| p.hashes.contains(&hash));
    by_name.or_else(by_hash).map_or(0, |i| i as u8 + 1)
}

/// The passes `text` chooses, as bits by [`PASSES`] index; unknown words choose nothing.
pub(crate) fn chosen(text: Option<&str>) -> u64 {
    let Some(text) = text.map(str::trim).filter(|t| !t.is_empty() && *t != "0") else { return 0 };
    let mut bits = 0;
    for word in text.split([',', '+', ' ']).map(str::trim).filter(|w| !w.is_empty()) {
        let w = word.to_ascii_lowercase();
        if w == "all" || w == "1" {
            return ALL;
        }
        for (i, p) in PASSES.iter().enumerate() {
            let name = p.name.to_ascii_lowercase();
            if p.group == w || name == w || name.strip_prefix("cs_") == Some(w.as_str()) || p.hashes.contains(&w.as_str()) {
                bits |= 1 << i;
            }
        }
    }
    bits
}

static SWITCH: Switch = Switch::new("DILIH_RR_SKIP_DENOISE", chosen);

/// Dispatches left out since the last frame line, per pass.
static LEFT_OUT: [AtomicU64; PASSES.len()] = [const { AtomicU64::new(0) }; PASSES.len()];
/// Each pass's card time a frame in the last profile window it ran in (`f64` bits; 0: none).
static MEASURED: [AtomicU64; PASSES.len()] = [const { AtomicU64::new(0) }; PASSES.len()];

/// Whether this dispatch of `p` is a chosen denoiser pass and is left out; counted.
pub(crate) fn left_out(p: &HostPipeline) -> bool {
    let Some(pass) = p.stages.first().map(|s| s.shader.rr_denoise).filter(|&n| n > 0) else { return false };
    let i = usize::from(pass - 1);
    let bits = SWITCH.get();
    if bits & (1 << i) == 0 {
        return false;
    }
    if !crate::streamline::rr::active() {
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| {
            tracing::warn!("DILIH_RR_SKIP_DENOISE: asked for, but DLSS Ray Reconstruction is not doing the upscaling; the title's denoisers run")
        });
        return false;
    }
    LEFT_OUT[i].fetch_add(1, Relaxed);
    true
}

/// (`DILIH_PSO_PROF`) A profile window's pipeline named `label` took `ms` a frame.
pub(crate) fn measured(label: &str, ms: f64) {
    let hash = label.rsplit(' ').next().unwrap_or("").trim_end_matches(']');
    if let Some(i) = pass_of(Some(label), hash).checked_sub(1) {
        MEASURED[usize::from(i)].store(ms.to_bits(), Relaxed);
    }
}

/// For the frame lines: the passes left out since the last one, with their measured time.
pub(crate) fn line(frames: f64) {
    let mut saved = 0.0;
    let parts: Vec<String> = PASSES
        .iter()
        .zip(&LEFT_OUT)
        .zip(&MEASURED)
        .filter_map(|((p, n), ms)| {
            let n = n.swap(0, Relaxed);
            (n > 0).then(|| {
                let ms = f64::from_bits(ms.load(Relaxed));
                saved += ms;
                let ms = if ms > 0.0 { format!("{ms:.2} ms") } else { "not measured".to_owned() };
                format!("{} {:.1} ({ms})", p.name, n as f64 / frames.max(1.0))
            })
        })
        .collect();
    if !parts.is_empty() {
        tracing::info!(
            "rr skip denoise (DILIH_RR_SKIP_DENOISE): the title's denoiser dispatches left out per frame: {}; card time they took \
             when last run (DILIH_PSO_PROF): {saved:.2} ms a frame",
            parts.join(", ")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bit(name: &str) -> u64 {
        1 << PASSES.iter().position(|p| p.name == name).unwrap()
    }

    #[test]
    fn unset_and_zero_choose_nothing_all_chooses_every_pass() {
        for text in [None, Some(""), Some(" 0 "), Some("nothing")] {
            assert_eq!(chosen(text), 0, "{text:?}");
        }
        assert_eq!(chosen(Some("all")), ALL);
        assert_eq!(chosen(Some("1")), ALL);
        assert_eq!(chosen(Some("reflect,ALL")), ALL);
    }

    #[test]
    fn groups_names_and_hashes_choose_their_passes() {
        let reflect = chosen(Some("reflect"));
        assert_eq!(reflect.count_ones(), 6);
        assert_eq!(chosen(Some("shadow")), bit("CS_DenoiseShadowMaskLDSPacked"));
        assert_eq!(chosen(Some("gi + history")).count_ones(), 7);
        assert_eq!(chosen(Some("TemporalResolve2_Opaque")), bit("CS_TemporalResolve2_Opaque"));
        assert_eq!(chosen(Some("cs_updatehistory")), bit("CS_UpdateHistory"));
        assert_eq!(
            chosen(Some("71883e40620a567a, 34992F2B65A789A5")),
            bit("CS_TemporalResolve2_Opaque") | bit("CS_TemporalResolve1_Alpha")
        );
        assert_eq!(chosen(Some("reflect shadow gi history")), ALL);
    }

    #[test]
    fn programs_are_told_by_name_then_hash() {
        let at = |name: &str| PASSES.iter().position(|p| p.name == name).unwrap() as u8 + 1;
        assert_eq!(pass_of(Some("CS_TemporalResolve2_Opaque_FrameStatistics_357e0818"), ""), at("CS_TemporalResolve2_Opaque"));
        assert_eq!(pass_of(Some("CS_TemporalResolve2_Water_357e0818"), ""), at("CS_TemporalResolve2_Water"));
        assert_eq!(pass_of(Some("CS_ScreenProbes_TemporalResolve_ReflectiveCaustics_a911b49c"), ""), at("CS_ScreenProbes_TemporalResolve"));
        assert_eq!(pass_of(Some("CS_SpatialFilter_Std_00000000"), ""), at("CS_SpatialFilter_Std"));
        assert_eq!(pass_of(Some("CS_Primary_SpatialFilter_79016aae"), ""), at("CS_Primary_SpatialFilter"));
        assert_eq!(pass_of(None, "0ea6fac38d096770"), at("CS_DenoiseShadowMaskLDSPacked"));
        // The title's TAA, its other temporal resolves and the passes that trace stay.
        for name in [
            "CS_SceneColorTemporalResolveDualOutputWithLumaDOFAware_00000000",
            "CS_TAA2_Resolve_00000000",
            "CS_AlphaTransmissionHistoryResolve_00000000",
            "CS_RTDistantShadowTraceTemporalUpsample4X32_Tiled_d6296256",
            "CS_RaytracingResolve_a463d683",
            "CS_ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar_00000000",
        ] {
            assert_eq!(pass_of(Some(name), "0000000000000000"), 0, "{name}");
        }
    }

    #[test]
    fn profile_labels_find_their_pass() {
        measured("compute CS_TemporalResolve1_Alpha_68979fba [compute 34992f2b65a789a5]", 0.25);
        let i = PASSES.iter().position(|p| p.name == "CS_TemporalResolve1_Alpha").unwrap();
        assert_eq!(f64::from_bits(MEASURED[i].load(Relaxed)), 0.25);
        // Found by the hash alone when the label has no name.
        measured("compute [compute 0ea6fac38d096770]", 0.5);
        let i = PASSES.iter().position(|p| p.name == "CS_DenoiseShadowMaskLDSPacked").unwrap();
        assert_eq!(f64::from_bits(MEASURED[i].load(Relaxed)), 0.5);
    }
}
