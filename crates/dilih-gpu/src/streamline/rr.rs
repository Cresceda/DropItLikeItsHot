//! NVIDIA DLSS Ray Reconstruction (Streamline's `sl.dlss_d` plugin) in place
//! of DLSS Super Resolution; off by default.
//!
//! - `DILIH_DLSS_RR=1`: where DLSS takes the title's upscaling
//!   (`DILIH_DLSS=1`) and ray tracing is on (`DILIH_RT_NATIVE=1` or
//!   `DILIH_DXR=1`), the upscaling is recorded as ray reconstruction: the
//!   same colour, depth, motion vectors, exposure and output, plus the guides
//!   ray reconstruction needs (diffuse albedo, specular albedo, normals,
//!   roughness), taken from the title's G-buffer.
//! - `DILIH_DLSS_RR_PRESET`: the ray reconstruction model for every mode
//!   (`default`, `d`, `e`, `f`; `sl::DLSSDPreset`).
//! - `DILIH_DLSS_RR_GBUFFER`: which G-buffer target holds which guide, as
//!   `albedo=<slot>,specular=<slot>,normals=<slot>,roughness=<slot>|a`
//!   (`a`: roughness in the alpha of the normals' target; a slot: its red
//!   channel). Unnamed roles keep [`GbufferMap::DEFAULT`].
//!
//! The G-buffer is the render target set of the title's deferred pass: five
//! RGBA8 targets and one RG16F (motion) with depth ([`is_gbuffer`]), seen at
//! every bind ([`targets_bound`]); its targets, at the scene's size, are what
//! the guides are tagged from.
//!
//! What ray reconstruction is given as its noisy colour is what the title
//! hands its own upscaler: the lit scene after the title's own denoisers
//! (they still run). Anything missing (the plugin or its network in the
//! Streamline folder, the feature on this GPU, its functions, a guide in a
//! frame, a failed call) leaves DLSS Super Resolution doing the upscaling,
//! with a line in the log saying why.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};

use super::abi;
use crate::object::This;

/// Streamline's ray reconstruction plugin and the network it loads, both
/// looked for in the Streamline folder (`DILIH_STREAMLINE_DIR`); NVIDIA's
/// DLLs, never in this repository.
pub const PLUGIN: &str = "sl.dlss_d.dll";
pub const NETWORK: &str = "nvngx_dlssd.dll";

/// Where roughness is read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Roughness {
    /// The red channel of this G-buffer target.
    Slot(u8),
    /// The alpha channel of the normals' target (`sl::DLSSDNormalRoughnessMode::ePacked`).
    NormalsAlpha,
}

/// Which G-buffer target (render target slot of the deferred pass) holds
/// each guide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GbufferMap {
    pub albedo: u8,
    pub specular: u8,
    pub normals: u8,
    pub roughness: Roughness,
}

impl GbufferMap {
    /// A first guess at the title's layout (base colour first, normals next,
    /// material terms after); not confirmed against a capture yet, hence
    /// `DILIH_DLSS_RR_GBUFFER`.
    pub const DEFAULT: GbufferMap = GbufferMap { albedo: 0, specular: 2, normals: 1, roughness: Roughness::NormalsAlpha };

    /// `albedo=0,specular=2,normals=1,roughness=a`: the roles named take
    /// those slots (0 to 4, the RGBA8 targets), the others the default's.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut map = Self::DEFAULT;
        for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (role, value) = part
                .split_once(['=', ':'])
                .ok_or_else(|| format!("{part}: not role=slot"))?;
            let value = value.trim().to_ascii_lowercase();
            let slot = || -> Result<u8, String> {
                value
                    .parse::<u8>()
                    .ok()
                    .filter(|&s| (s as usize) < GBUFFER_COLOUR_TARGETS)
                    .ok_or_else(|| format!("{part}: the slot is 0 to {}", GBUFFER_COLOUR_TARGETS - 1))
            };
            match role.trim().to_ascii_lowercase().as_str() {
                "albedo" | "diffuse" => map.albedo = slot()?,
                "specular" => map.specular = slot()?,
                "normals" | "normal" => map.normals = slot()?,
                "roughness" if value == "a" || value == "alpha" => map.roughness = Roughness::NormalsAlpha,
                "roughness" => map.roughness = Roughness::Slot(slot()?),
                other => return Err(format!("{other}: not one of albedo, specular, normals, roughness")),
            }
        }
        Ok(map)
    }

    /// The tags the guides are given: (G-buffer slot, Streamline buffer
    /// type), and the normal/roughness mode the options name.
    pub fn tags(&self) -> (Vec<(u8, u32)>, u32) {
        let mut tags = vec![(self.albedo, abi::BUFFER_ALBEDO), (self.specular, abi::BUFFER_SPECULAR_ALBEDO)];
        let mode = match self.roughness {
            Roughness::NormalsAlpha => {
                tags.push((self.normals, abi::BUFFER_NORMAL_ROUGHNESS));
                abi::DLSSD_PACKED
            }
            Roughness::Slot(slot) => {
                tags.push((self.normals, abi::BUFFER_NORMALS));
                tags.push((slot, abi::BUFFER_ROUGHNESS));
                abi::DLSSD_UNPACKED
            }
        };
        (tags, mode)
    }
}

/// `DILIH_DLSS_RR_PRESET`: the ray reconstruction model (`sl::DLSSDPreset`;
/// A to C are gone, G on fall back to the default).
pub fn preset(name: &str) -> Option<u32> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        "" | "default" => 0,
        "d" => 4,
        "e" => 5,
        "f" => 6,
        _ => return None,
    })
}

/// What the user asked of ray reconstruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asked {
    pub on: bool,
    pub preset: u32,
    pub map: GbufferMap,
}

impl Default for Asked {
    fn default() -> Self {
        Asked { on: false, preset: 0, map: GbufferMap::DEFAULT }
    }
}

impl Asked {
    /// The switches from `var`; an unknown preset or a bad map is an error.
    pub fn parse(var: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let on = var("DILIH_DLSS_RR").is_some_and(|v| v.trim() == "1");
        let preset = match var("DILIH_DLSS_RR_PRESET") {
            Some(name) => preset(&name).ok_or_else(|| format!("DILIH_DLSS_RR_PRESET={name}: not one of default, d, e, f"))?,
            None => 0,
        };
        let map = match var("DILIH_DLSS_RR_GBUFFER") {
            Some(text) => GbufferMap::parse(&text).map_err(|e| format!("DILIH_DLSS_RR_GBUFFER: {e}"))?,
            None => GbufferMap::DEFAULT,
        };
        Ok(Asked { on, preset, map })
    }

    pub fn from_env() -> Result<Self, String> {
        Self::parse(|name| std::env::var(name).ok())
    }
}

/// Whether ray tracing is on (native, or the legacy DXR path), from `var`.
pub fn ray_tracing(var: impl Fn(&str) -> Option<String>) -> bool {
    let on = |name: &str| var(name).is_some_and(|v| v.trim() == "1");
    on("DILIH_RT_NATIVE") || on("DILIH_RT_V2") || on("DILIH_HW_RT") || on("DILIH_DXR")
}

/// The files of ray reconstruction missing from the Streamline folder `dir`.
pub fn missing_files(dir: &Path, exists: impl Fn(&Path) -> bool) -> Vec<&'static str> {
    [PLUGIN, NETWORK].into_iter().filter(|f| !exists(&dir.join(f))).collect()
}

/// Whether ray reconstruction is to be loaded, before Streamline starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Not asked for.
    Off,
    /// Loaded with DLSS.
    Load,
    /// Asked for but not loaded: DLSS Super Resolution only, for this reason.
    Fallback(String),
}

/// The decision for `asked` with DLSS asked for (`dlss`), ray tracing on
/// (`ray_tracing`) and the files missing from the Streamline folder.
pub fn decide(asked: &Asked, dlss: bool, ray_tracing: bool, missing: &[&str]) -> Decision {
    if !asked.on {
        return Decision::Off;
    }
    if !dlss {
        return Decision::Fallback("it needs DLSS (DILIH_DLSS=1)".into());
    }
    if !ray_tracing {
        return Decision::Fallback("it needs ray tracing (DILIH_RT_NATIVE=1 or DILIH_DXR=1)".into());
    }
    if !missing.is_empty() {
        return Decision::Fallback(format!("{} not in the Streamline folder (DILIH_STREAMLINE_DIR)", missing.join(" and ")));
    }
    Decision::Load
}

// DXGI formats of the title's deferred pass.
const RGBA8_UNORM: u32 = 28;
const RGBA8_UNORM_SRGB: u32 = 29;
const RG16_FLOAT: u32 = 34;
/// The G-buffer's colour targets the guides can come from.
pub const GBUFFER_COLOUR_TARGETS: usize = 5;

/// Whether a render target set (eight colour formats, then depth's) is the
/// title's G-buffer: five RGBA8 targets, then RG16F, with depth.
pub fn is_gbuffer(formats: &[u32; 9]) -> bool {
    formats[..GBUFFER_COLOUR_TARGETS].iter().all(|&f| f == RGBA8_UNORM || f == RGBA8_UNORM_SRGB)
        && formats[GBUFFER_COLOUR_TARGETS] == RG16_FLOAT
        && formats[GBUFFER_COLOUR_TARGETS + 1..8].iter().all(|&f| f == 0)
        && formats[8] != 0
}

/// Frames a G-buffer seen stays good for the upscaling (its targets are
/// the same textures from frame to frame; this only drops a set the title
/// stopped binding, a menu or a load).
pub const FRESH_FRAMES: u64 = 8;

/// Whether a G-buffer seen at frame `seen` of `size` can guide an
/// upscaling at frame `now` of a `render`-sized scene.
pub fn usable(seen: u64, now: u64, size: [u32; 2], render: [u32; 2]) -> Result<(), &'static str> {
    if now.saturating_sub(seen) > FRESH_FRAMES {
        return Err("no G-buffer bound in the last frames");
    }
    if size[0] < render[0] || size[1] < render[1] {
        return Err("the G-buffer is smaller than the scene");
    }
    Ok(())
}

/// Ray reconstruction loaded and its functions found ([`set_ready`]).
static READY: AtomicBool = AtomicBool::new(false);
/// G-buffer binds are watched (ray reconstruction was asked for and is to
/// be loaded).
static WATCHING: AtomicBool = AtomicBool::new(false);
/// A call failed: the rest of the run is DLSS Super Resolution.
static BROKEN: AtomicBool = AtomicBool::new(false);
/// Upscalings by ray reconstruction, and by DLSS Super Resolution while
/// ray reconstruction was on, since the last line.
pub(crate) static RECONSTRUCTED: AtomicU64 = AtomicU64::new(0);
pub(crate) static FELL_BACK: AtomicU64 = AtomicU64::new(0);

pub(crate) fn watch(on: bool) {
    WATCHING.store(on, Release);
}

pub(crate) fn set_ready(ready: bool) {
    READY.store(ready, Release);
}

/// Whether the next upscaling is to try ray reconstruction.
pub(crate) fn ready() -> bool {
    READY.load(Acquire) && !BROKEN.load(Relaxed)
}

/// A ray reconstruction call failed: DLSS Super Resolution from now on.
pub(crate) fn broke(why: &str) {
    if !BROKEN.swap(true, Relaxed) {
        tracing::warn!("DLSS Ray Reconstruction failed ({why}); DLSS Super Resolution does the upscaling from now on");
    }
}

/// The last G-buffer bound: its colour targets (title resources), its size
/// and the frame.
struct Seen {
    slots: [usize; GBUFFER_COLOUR_TARGETS],
    size: [u32; 2],
    frame: u64,
}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);

/// Render targets were bound (`crate::draw`): `formats` as [`is_gbuffer`]
/// takes them, `slots` the title's resources in the colour slots (0 where
/// none). Kept if they are the G-buffer.
pub(crate) fn targets_bound(formats: &[u32; 9], slots: &[usize; 8]) {
    if !WATCHING.load(Relaxed) || !is_gbuffer(formats) {
        return;
    }
    let Some(first) = crate::resource::host_resource(slots[0] as This) else { return };
    // SAFETY: a live texture.
    let desc = unsafe { first.GetDesc() };
    let size = [desc.Width as u32, desc.Height];
    let mut kept = [0; GBUFFER_COLOUR_TARGETS];
    kept.copy_from_slice(&slots[..GBUFFER_COLOUR_TARGETS]);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let first_time = seen.is_none();
    *seen = Some(Seen { slots: kept, size, frame: crate::frame::current() });
    drop(seen);
    if first_time {
        tracing::info!(?size, ?formats, "DLSS Ray Reconstruction: the title's G-buffer found (its guides are tagged from it)");
    }
}

/// The guides for a `render`-sized scene, as (title resource, Streamline
/// buffer type), and the normal/roughness mode; why not if they cannot be.
pub(crate) fn guides(render: [u32; 2], map: &GbufferMap) -> Result<(Vec<(This, u32)>, u32), &'static str> {
    let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.as_ref().ok_or("no G-buffer bound yet")?;
    usable(seen.frame, crate::frame::current(), seen.size, render)?;
    let (tags, mode) = map.tags();
    let mut out = Vec::with_capacity(tags.len());
    for (slot, kind) in tags {
        let resource = seen.slots[slot as usize] as This;
        if resource.is_null() || !crate::resource::is_resource(resource) {
            return Err("a G-buffer target of a guide is gone");
        }
        out.push((resource, kind));
    }
    Ok((out, mode))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn switches_parse() {
        assert_eq!(Asked::parse(vars(&[])).unwrap(), Asked::default());
        let a = Asked::parse(vars(&[("DILIH_DLSS_RR", "1"), ("DILIH_DLSS_RR_PRESET", "E")])).unwrap();
        assert!(a.on);
        assert_eq!(a.preset, 5);
        assert!(!Asked::parse(vars(&[("DILIH_DLSS_RR", "0")])).unwrap().on);
        assert!(!Asked::parse(vars(&[("DILIH_DLSS_RR", "yes")])).unwrap().on);
        assert!(Asked::parse(vars(&[("DILIH_DLSS_RR_PRESET", "a")])).is_err());
        assert!(Asked::parse(vars(&[("DILIH_DLSS_RR_GBUFFER", "albedo=9")])).is_err());
    }

    #[test]
    fn presets_follow_the_header() {
        assert_eq!(preset("default"), Some(0));
        assert_eq!(preset(""), Some(0));
        assert_eq!(preset("d"), Some(4));
        assert_eq!(preset(" F "), Some(6));
        assert_eq!(preset("j"), None);
    }

    #[test]
    fn gbuffer_map_parses_over_the_default() {
        assert_eq!(GbufferMap::parse("").unwrap(), GbufferMap::DEFAULT);
        let m = GbufferMap::parse("albedo=3, roughness=4").unwrap();
        assert_eq!(m.albedo, 3);
        assert_eq!(m.normals, GbufferMap::DEFAULT.normals);
        assert_eq!(m.roughness, Roughness::Slot(4));
        assert_eq!(GbufferMap::parse("roughness:alpha").unwrap().roughness, Roughness::NormalsAlpha);
        assert!(GbufferMap::parse("albedo").is_err());
        assert!(GbufferMap::parse("albedo=5").is_err());
        assert!(GbufferMap::parse("emissive=1").is_err());
    }

    #[test]
    fn tags_pack_roughness_or_not() {
        let (tags, mode) = GbufferMap::DEFAULT.tags();
        assert_eq!(mode, abi::DLSSD_PACKED);
        assert_eq!(tags, vec![(0, abi::BUFFER_ALBEDO), (2, abi::BUFFER_SPECULAR_ALBEDO), (1, abi::BUFFER_NORMAL_ROUGHNESS)]);
        let (tags, mode) = GbufferMap::parse("roughness=3").unwrap().tags();
        assert_eq!(mode, abi::DLSSD_UNPACKED);
        assert_eq!(&tags[2..], &[(1, abi::BUFFER_NORMALS), (3, abi::BUFFER_ROUGHNESS)]);
    }

    #[test]
    fn decisions_fall_back_to_super_resolution() {
        let on = Asked { on: true, ..Asked::default() };
        assert_eq!(decide(&Asked::default(), true, true, &[]), Decision::Off);
        assert_eq!(decide(&on, true, true, &[]), Decision::Load);
        assert!(matches!(decide(&on, false, true, &[]), Decision::Fallback(w) if w.contains("DILIH_DLSS=1")));
        assert!(matches!(decide(&on, true, false, &[]), Decision::Fallback(w) if w.contains("ray tracing")));
        assert!(matches!(decide(&on, true, true, &[NETWORK]), Decision::Fallback(w) if w.contains(NETWORK)));
    }

    #[test]
    fn ray_tracing_is_native_or_dxr() {
        assert!(!ray_tracing(vars(&[])));
        assert!(ray_tracing(vars(&[("DILIH_RT_NATIVE", "1")])));
        assert!(ray_tracing(vars(&[("DILIH_HW_RT", "1")])));
        assert!(ray_tracing(vars(&[("DILIH_DXR", "1")])));
        assert!(!ray_tracing(vars(&[("DILIH_RT_NATIVE", "0")])));
    }

    #[test]
    fn missing_files_are_named() {
        let dir = Path::new(r"C:\sl");
        assert_eq!(missing_files(dir, |_| true), Vec::<&str>::new());
        assert_eq!(missing_files(dir, |_| false), vec![PLUGIN, NETWORK]);
        assert_eq!(missing_files(dir, |p| p.ends_with(PLUGIN)), vec![NETWORK]);
    }

    #[test]
    fn the_gbuffer_is_recognised() {
        let mut f = [28, 28, 28, 28, 28, 34, 0, 0, 45];
        assert!(is_gbuffer(&f));
        f[0] = 29;
        assert!(is_gbuffer(&f));
        // Without depth, with a sixth RGBA8, the lit scene's targets: not it.
        assert!(!is_gbuffer(&[28, 28, 28, 28, 28, 34, 0, 0, 0]));
        assert!(!is_gbuffer(&[28, 28, 28, 28, 28, 34, 28, 0, 45]));
        assert!(!is_gbuffer(&[10, 42, 0, 0, 0, 0, 0, 0, 45]));
    }

    #[test]
    fn a_gbuffer_guides_while_fresh_and_large_enough() {
        assert!(usable(100, 100, [1707, 960], [1707, 960]).is_ok());
        assert!(usable(100, 100 + FRESH_FRAMES, [2560, 1440], [1707, 960]).is_ok());
        assert!(usable(100, 101 + FRESH_FRAMES, [2560, 1440], [1707, 960]).is_err());
        assert!(usable(100, 100, [1280, 720], [1707, 960]).is_err());
    }
}
