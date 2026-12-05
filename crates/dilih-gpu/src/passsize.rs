//! How big the title's temporal and blur passes run (`DILIH_PASS_SIZES`, on;
//! `=0` off): per frame line, each watched program's direct dispatches and
//! the pixels they cover (groups times the program's group size), so a run's
//! log says at what size the scene is resolved and whether the title's own
//! motion blur runs at all.
//!
//! Why: smearing and a coarse picture while moving were put down to the
//! title's motion blur and to a dynamic resolution at its floor. In runs
//! AO15a/AO15b (native RT, native 1440p) none of the title's motion-blur
//! programs was ever bound (no first-bind line for them); the blur that does
//! run (`CS_MainBlur`, after the depth-of-field tile classification) is a
//! bokeh. These lines show it frame by frame: the resolve sizes next to the
//! 2560x1440 output, and the motion-blur entries at zero unless it runs
//! (driving, cut scenes).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// A watched program: the start of its container's hash (as the log names
/// shaders), what it is, and its group size.
pub(crate) struct Watched {
    pub hash: &'static str,
    pub what: &'static str,
    pub group: [u32; 2],
}

/// The programs watched, by their names in their containers.
pub(crate) const WATCHED: [Watched; 14] = [
    Watched { hash: "df11dcd012cd7382", what: "TAA resolve (CS_TAA2_Resolve)", group: [8, 8] },
    Watched { hash: "22f4971293b8fdcc", what: "TAA resolve, other form (CS_TAA2_Resolve)", group: [8, 8] },
    Watched { hash: "5d95d7d0aba73426", what: "TAA sharpen (CS_TAA2_Sharpen)", group: [8, 8] },
    Watched { hash: "71883e40620a567a", what: "opaque temporal resolve (CS_TemporalResolve2_Opaque_FrameStatistics)", group: [8, 8] },
    Watched { hash: "34992f2b65a789a5", what: "alpha temporal resolve (CS_TemporalResolve1_Alpha)", group: [8, 8] },
    Watched { hash: "9a33a94e28209a2f", what: "water temporal resolve (CS_TemporalResolve2_Water)", group: [8, 8] },
    Watched { hash: "b2b1ea29bc3987db", what: "scene colour temporal resolve (CS_SceneColorTemporalResolve...DOFAware)", group: [8, 8] },
    Watched { hash: "7168dd781ca7efb9", what: "reflections' ray pre-pass (CS_RayPrePass_Opaque_SSR)", group: [8, 8] },
    Watched { hash: "34fb51b8a0312e82", what: "screen probes' temporal resolve (CS_ScreenProbes_TemporalResolve)", group: [8, 4] },
    Watched { hash: "03c01507703d7449", what: "depth-of-field bokeh (CS_MainBlur)", group: [8, 8] },
    Watched { hash: "9f3ecb8d133084bf", what: "motion blur downsample (CS_MotionBlurDownSample)", group: [8, 8] },
    Watched { hash: "51e19585b4753814", what: "motion blur downsample (CS_MotionBlurDownSampleWithVBD)", group: [8, 8] },
    Watched { hash: "2a00e6082220d9a5", what: "motion blur downsample (CS_MotionBlurDownSampleVBDOnly)", group: [8, 8] },
    Watched { hash: "aaabcd7a8ec90db8", what: "motion blur downsample (CS_MotionBlurDownSampleWithVBDAndColor)", group: [8, 8] },
];

/// Which watched program a host pipeline's name (`[compute <hash>]`) is, if any.
pub(crate) fn which(name: &str) -> Option<usize> {
    WATCHED.iter().position(|w| name.contains(w.hash))
}

/// `DILIH_PASS_SIZES` (on unless `0`). Read once.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_PASS_SIZES"))
}

struct Seen {
    runs: AtomicU64,
    groups: [AtomicU32; 2],
}

static SEEN: [Seen; WATCHED.len()] =
    [const { Seen { runs: AtomicU64::new(0), groups: [const { AtomicU32::new(0) }; 2] } }; WATCHED.len()];

thread_local! {
    /// Title pipeline -> watched program (or none), so a dispatch looks its name up once.
    static KNOWN: RefCell<HashMap<usize, Option<u8>>> = RefCell::new(HashMap::new());
}

/// A direct dispatch of the title pipeline `pipeline` (host pipeline named
/// `name`), `x` by `y` groups.
pub(crate) fn note(pipeline: usize, name: &str, x: u32, y: u32) {
    if !on() {
        return;
    }
    let at = KNOWN.with_borrow_mut(|known| *known.entry(pipeline).or_insert_with(|| which(name).map(|i| i as u8)));
    if let Some(i) = at {
        let seen = &SEEN[usize::from(i)];
        seen.runs.fetch_add(1, Relaxed);
        seen.groups[0].store(x, Relaxed);
        seen.groups[1].store(y, Relaxed);
    }
}

/// One watched program's part of the line: `what` `w`x`h` (`x`x`y` groups) `n` a frame.
pub(crate) fn part(w: &Watched, runs: u64, groups: [u32; 2], frames: f64) -> String {
    if runs == 0 {
        return format!("{}: none", w.what);
    }
    format!(
        "{} {}x{} ({}x{} groups) {:.1} a frame",
        w.what,
        groups[0] * w.group[0],
        groups[1] * w.group[1],
        groups[0],
        groups[1],
        runs as f64 / frames.max(1.0)
    )
}

/// For the frame lines: the sizes since the last one.
pub(crate) fn line(frames: f64) {
    crate::raytiles::line(frames);
    crate::rtmiss::line(frames);
    crate::rrdenoise::line(frames);
    crate::waterlight::line(frames);
    if !on() {
        return;
    }
    let mut any = false;
    let parts: Vec<String> = WATCHED
        .iter()
        .zip(&SEEN)
        .map(|(w, s)| {
            let runs = s.runs.swap(0, Relaxed);
            any |= runs > 0;
            part(w, runs, [s.groups[0].load(Relaxed), s.groups[1].load(Relaxed)], frames)
        })
        .collect();
    if any {
        tracing::info!(
            "pass sizes (DILIH_PASS_SIZES=0: off): what the title's temporal and blur passes cover, last dispatch: {}",
            parts.join("; ")
        );
    }
}

/// The title's motion-blur programs (their names in their containers): the
/// four downsamples, the two separable downsamples, the neighbourhood pass and
/// the low-resolution blur. Not its pass-through, which is what draws when the
/// blur has nothing to do.
pub(crate) const MOTION_BLUR: [&str; 8] = [
    "9f3ecb8d133084bf", // CS_MotionBlurDownSample
    "51e19585b4753814", // CS_MotionBlurDownSampleWithVBD
    "2a00e6082220d9a5", // CS_MotionBlurDownSampleVBDOnly
    "aaabcd7a8ec90db8", // CS_MotionBlurDownSampleWithVBDAndColor
    "00679368dcb02f2b", // PS_MotionBlurDownSampleX
    "02733ab2a40cfeb9", // PS_MotionBlurDownSampleY
    "e2074561159aaa87", // PS_MotionBlurProcessNeighborhood
    "c19a0b6c544d5e78", // PS_MotionBlurLowRes
];

/// `DILIH_MOTION_BLUR=0` (off unless given; picture taste, not a fix): the
/// title's motion-blur programs are left out as `DILIH_LEAVE_OUT` leaves
/// programs out. Their hashes, or none.
pub(crate) fn motion_blur_left_out(value: Option<&str>) -> &'static [&'static str] {
    if value.is_some_and(|v| v.trim() == "0") { &MOTION_BLUR } else { &[] }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_pipeline_names_find_their_program() {
        assert_eq!(which("[compute df11dcd012cd7382]"), Some(0));
        assert_eq!(WATCHED[which("[compute 9f3ecb8d133084bf]").unwrap()].what, "motion blur downsample (CS_MotionBlurDownSample)");
        assert_eq!(which("[compute 0123456789abcdef]"), None);
    }

    #[test]
    fn hashes_are_whole_and_distinct() {
        for (i, w) in WATCHED.iter().enumerate() {
            assert_eq!(w.hash.len(), 16, "{}", w.what);
            assert!(w.hash.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{}", w.what);
            assert!(WATCHED[..i].iter().all(|o| o.hash != w.hash), "{}", w.what);
        }
    }

    #[test]
    fn motion_blur_is_left_out_only_when_asked() {
        assert!(motion_blur_left_out(None).is_empty());
        assert!(motion_blur_left_out(Some("1")).is_empty());
        assert_eq!(motion_blur_left_out(Some(" 0 ")).len(), 8);
        // (every downsample watched by the pass sizes is one of them)
        for w in WATCHED.iter().filter(|w| w.what.starts_with("motion blur")) {
            assert!(MOTION_BLUR.contains(&w.hash), "{}", w.what);
        }
    }

    #[test]
    fn parts_give_pixels_groups_and_rate() {
        let taa = &WATCHED[0];
        assert_eq!(part(taa, 30, [320, 180], 30.0), "TAA resolve (CS_TAA2_Resolve) 2560x1440 (320x180 groups) 1.0 a frame");
        assert_eq!(part(taa, 0, [320, 180], 30.0), "TAA resolve (CS_TAA2_Resolve): none");
        // (no frames counted: per frame as one)
        assert!(part(taa, 2, [240, 135], 0.0).ends_with("1920x1080 (240x135 groups) 2.0 a frame"));
    }
}
