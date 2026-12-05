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
//! - `DILIH_DLSS_RR_GBUFFER`: which G-buffer target holds which guide and
//!   how, as `albedo=<slot>,specular=<slot>[/sqrt|/raw],
//!   normals=<slot>[/oct24|/unorm|/raw],roughness=<slot>[<r|g|b|a>]|a[/smooth]`
//!   ([`GbufferMap::parse`]). Unnamed roles keep [`GbufferMap::DEFAULT`],
//!   `albedo=0,specular=2/sqrt,normals=1/oct24,roughness=1r/smooth`.
//!
//! The G-buffer is the render target set of the title's opaque deferred
//! pass ([`is_gbuffer`]), seen at every bind ([`targets_bound`]); its
//! targets, at the scene's size, are what the guides come from. Encoded
//! guides go through a small compute pass first ([`super::rr_decode`]):
//! world normals (`[-1, 1]`) with roughness in their alpha, and linear
//! specular albedo, as ray reconstruction takes them.
//!
//! ## The title's G-buffer (task #81: read, not measured in a frame)
//!
//! From `known-pipelines.bin` (the pipelines the title creates): its opaque
//! deferred pipelines (5,427) declare `[29, 28, 28, 28, 34, 28]` with depth
//! (180 of them blend): RGBA8 sRGB, RGBA8 x3, RG16F, RGBA8; the rest mostly
//! with write masks 15, 15, 15, 15, 3 (red and green) and 15 or 0. 1,498
//! more (decals, by the look of them) all blend into six RGBA8 targets,
//! mostly with masks 7, 1, 7, 0..3, 15, 8. Earlier notes had five RGBA8 then
//! RG16F: none of the 90,906 graphics pipelines in the file declares that.
//!
//! From the translations of six-target pixel shaders in the shader cache
//! (`dxc -dumpbin`; twelve taken at random from a scan of part of the cache,
//! by file time, so not a census): all twelve end in the same operations for
//! targets 0 to 2. The encodings below were followed by hand in one of them,
//! and the normal's bytes in a second. Which title program each is, the
//! cache does not say.
//!
//! - 0 (sRGB): `base * (1 - metalness)`, the diffuse albedo, linear.
//! - 1: red `1 - roughness` (smoothness; the decals blend this channel
//!   only); green, blue, alpha the three bytes of a 24-bit octahedral world
//!   normal: `u = 2047.5 * o.x + 2047.5`, `v` likewise (12 bits each,
//!   truncated), `bytes = u | v << 12`, low byte in green. The shader decodes
//!   it right back (`* 2 / 4095 - 1`, `z = 1 - |x| - |y|`, the fold
//!   `x += x >= 0 ? -t : t` with `t = saturate(-z)`) for its other outputs.
//!   Roughness is the material's plus a normal-variance term (specular
//!   anti-aliasing from the quad's normals), so it is the shading roughness.
//! - 2: `sqrt(1 - sqrt(1 - F0))` per channel, F0 `lerp(specular * k, base,
//!   metalness)`: the specular albedo, encoded.
//! - 3: two dithered material terms and a byte from instance data (not a
//!   guide).
//! - 4 (RG16F): the previous position's screen pixel minus `SV_Position`
//!   plus a constant (jitter): motion vectors in pixels.
//! - 5: four further terms (opaque); the decals write their normal as
//!   `n * 0.5 + 0.5` into their target 4 and only alpha into 5.
//!
//! The readers: of 444 compute translations that decode a 12-bit octahedral
//! normal (a partial scan), 54 take it from the green, blue and alpha of one
//! load, low byte in green, as target 1 is written; the others read repacked
//! copies. That confirms the normal. No reader was found or followed that
//! confirms smoothness in red or the code of target 2: those two rest on the
//! writers.
//!
//! The normals are in the title's world space while ray reconstruction is
//! given identity view matrices, which is wrong as soon as the camera turns;
//! `DILIH_DLSS_CAMERA=1` gives the title's own ([`super::title_camera`]). One
//! reader subtracts register 13 of a constant buffer from a position
//! (32-unit cells beside it) and multiplies by registers 22 to 25 (row
//! vectors) before dividing by w: the log of `DILIH_RR_CAMERA_LOG=1`
//! (`crate::draw::camera_log`) shows these to be this frame's camera.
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

/// How the normals' target holds the normal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NormalCode {
    /// The title's: an octahedral normal of 12 + 12 bits in the green, blue
    /// and alpha bytes (`oct24`); the decode pass unpacks it.
    Oct24,
    /// `rgb * 2 - 1` (`unorm`); the decode pass unpacks it.
    Unorm,
    /// Signed normals as they are (`raw`): the target is tagged itself.
    Raw,
}

/// How the specular target holds the specular albedo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecularCode {
    /// The title's: `sqrt(1 - sqrt(1 - F0))` per channel (`sqrt`); the
    /// decode pass gives F0 back.
    Sqrt,
    /// Linear (`raw`): the target is tagged itself.
    Raw,
}

/// Where roughness is read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Roughness {
    /// The G-buffer target; `None`: the normals' target.
    pub slot: Option<u8>,
    /// Its channel (0 to 3: red to alpha).
    pub channel: u8,
    /// The channel holds smoothness (`1 - roughness`).
    pub smooth: bool,
}

/// Which G-buffer target (render target slot of the deferred pass) holds
/// each guide, and how.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GbufferMap {
    pub albedo: u8,
    pub specular: u8,
    pub specular_code: SpecularCode,
    pub normals: u8,
    pub normal_code: NormalCode,
    pub roughness: Roughness,
}

/// What the guides are made of ([`GbufferMap::plan`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// The targets tagged as they are: (G-buffer slot, Streamline buffer
    /// type) and the normal/roughness mode.
    Direct { tags: Vec<(u8, u32)>, mode: u32 },
    /// The decode pass ([`super::rr_decode`]) makes normals with roughness
    /// (packed), and the specular albedo if `specular` is decoded; the
    /// targets in `tags` are tagged as they are.
    Decode { tags: Vec<(u8, u32)>, specular: bool },
}

impl GbufferMap {
    /// The title's layout, read from its G-buffer pixel shaders (their
    /// translations in the shader cache) and the pipelines it creates
    /// (`known-pipelines.bin`); see the module notes.
    pub const DEFAULT: GbufferMap = GbufferMap {
        albedo: 0,
        specular: 2,
        specular_code: SpecularCode::Sqrt,
        normals: 1,
        normal_code: NormalCode::Oct24,
        roughness: Roughness { slot: Some(1), channel: 0, smooth: true },
    };

    /// `albedo=0,specular=2/sqrt,normals=1/oct24,roughness=1r/smooth`: the
    /// roles named take those slots (0 to 3 and 5, the RGBA8 targets), the
    /// others the default's. A slot without a code keeps the default's code.
    /// Roughness: `<slot>` (its red channel), `<slot><r|g|b|a>`, or `a` (the
    /// normals' alpha); `/smooth` when the channel holds `1 - roughness`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut map = Self::DEFAULT;
        for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (role, value) = part
                .split_once(['=', ':'])
                .ok_or_else(|| format!("{part}: not role=slot"))?;
            let value = value.trim().to_ascii_lowercase();
            let (place, code) = match value.split_once('/') {
                Some((p, c)) => (p.trim(), Some(c.trim())),
                None => (value.as_str(), None),
            };
            let slot = |text: &str| -> Result<u8, String> {
                text.parse::<u8>()
                    .ok()
                    .filter(|&s| slot_holds_rgba8(s))
                    .ok_or_else(|| format!("{part}: the slot is 0 to 3 or 5 (4 is the motion vectors)"))
            };
            let bad_code = |c: &str| format!("{part}: {c} is not a code of this role");
            match role.trim().to_ascii_lowercase().as_str() {
                "albedo" | "diffuse" => {
                    if let Some(c) = code {
                        return Err(bad_code(c));
                    }
                    map.albedo = slot(place)?;
                }
                "specular" => {
                    map.specular = slot(place)?;
                    map.specular_code = match code {
                        None => map.specular_code,
                        Some("sqrt") => SpecularCode::Sqrt,
                        Some("raw" | "linear") => SpecularCode::Raw,
                        Some(c) => return Err(bad_code(c)),
                    };
                }
                "normals" | "normal" => {
                    map.normals = slot(place)?;
                    map.normal_code = match code {
                        None => map.normal_code,
                        Some("oct24") => NormalCode::Oct24,
                        Some("unorm") => NormalCode::Unorm,
                        Some("raw") => NormalCode::Raw,
                        Some(c) => return Err(bad_code(c)),
                    };
                }
                "roughness" => {
                    let smooth = match code {
                        None | Some("rough") => false,
                        Some("smooth") => true,
                        Some(c) => return Err(bad_code(c)),
                    };
                    map.roughness = if place == "a" || place == "alpha" {
                        Roughness { slot: None, channel: 3, smooth }
                    } else {
                        let (digits, channel) = match place.char_indices().last() {
                            Some((at, c @ ('r' | 'g' | 'b' | 'a' | 'x' | 'y' | 'z' | 'w'))) => {
                                (&place[..at], "rgbaxyzw".find(c).map_or(0, |i| (i % 4) as u8))
                            }
                            _ => (place, 0),
                        };
                        Roughness { slot: Some(slot(digits)?), channel, smooth }
                    };
                }
                other => return Err(format!("{other}: not one of albedo, specular, normals, roughness")),
            }
        }
        Ok(map)
    }

    /// The slot roughness is read from.
    pub fn roughness_slot(&self) -> u8 {
        self.roughness.slot.unwrap_or(self.normals)
    }

    /// Whether the guides need the decode pass: anything but signed normals
    /// tagged as they are with roughness beside them as Streamline takes it
    /// (the normals' alpha, or a target's red channel), and linear specular.
    pub fn decodes(&self) -> bool {
        let plain_roughness = !self.roughness.smooth
            && match self.roughness.slot {
                None => self.roughness.channel == 3,
                Some(_) => self.roughness.channel == 0,
            };
        self.normal_code != NormalCode::Raw || self.specular_code != SpecularCode::Raw || !plain_roughness
    }

    /// What the guides are made of.
    pub fn plan(&self) -> Plan {
        let mut tags = vec![(self.albedo, abi::BUFFER_ALBEDO)];
        if self.decodes() {
            let specular = self.specular_code != SpecularCode::Raw;
            if !specular {
                tags.push((self.specular, abi::BUFFER_SPECULAR_ALBEDO));
            }
            return Plan::Decode { tags, specular };
        }
        tags.push((self.specular, abi::BUFFER_SPECULAR_ALBEDO));
        let mode = match self.roughness.slot {
            None => {
                tags.push((self.normals, abi::BUFFER_NORMAL_ROUGHNESS));
                abi::DLSSD_PACKED
            }
            Some(slot) => {
                tags.push((self.normals, abi::BUFFER_NORMALS));
                tags.push((slot, abi::BUFFER_ROUGHNESS));
                abi::DLSSD_UNPACKED
            }
        };
        Plan::Direct { tags, mode }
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
/// The G-buffer's colour targets: four RGBA8, the motion vectors (RG16F),
/// one more RGBA8.
pub const GBUFFER_COLOUR_TARGETS: usize = 6;
/// The slot of the motion vectors (RG16F, signed pixel offsets): no guide.
pub const MOTION_SLOT: u8 = 4;

/// Whether G-buffer slot `slot` is one of its RGBA8 targets.
pub fn slot_holds_rgba8(slot: u8) -> bool {
    (slot as usize) < GBUFFER_COLOUR_TARGETS && slot != MOTION_SLOT
}

/// Whether a render target set (eight colour formats, then depth's) is the
/// title's G-buffer: RGBA8 (sRGB or not) in slots 0 to 3 and 5, RG16F in
/// slot 4, with depth. The set its opaque deferred pipelines declare, 5,427
/// of them in `known-pipelines.bin` (`[29, 28, 28, 28, 34, 28]`); its
/// blended decal pipelines draw into six RGBA8 targets instead.
pub fn is_gbuffer(formats: &[u32; 9]) -> bool {
    let rgba8 = |f: u32| f == RGBA8_UNORM || f == RGBA8_UNORM_SRGB;
    (0..GBUFFER_COLOUR_TARGETS as u8).all(|s| if s == MOTION_SLOT { formats[s as usize] == RG16_FLOAT } else { rgba8(formats[s as usize]) })
        && formats[GBUFFER_COLOUR_TARGETS..8].iter().all(|&f| f == 0)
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

/// Whether a texture can be a guide of a `render`-sized scene: a plain 2D
/// colour target of 8 bits a channel, not smaller than the scene. (A slot is
/// a title resource noted up to [`FRESH_FRAMES`] ago; the title may have let
/// it go and made another at its address since.) `dimension`: D3D12's, 3 for
/// 2D; `format`: typeless, UNORM or sRGB RGBA8.
pub fn guide_fits(dimension: i32, samples: u32, format: u32, size: [u32; 2], render: [u32; 2]) -> Result<(), &'static str> {
    const RGBA8_TYPELESS: u32 = 27;
    if dimension != 3 || samples != 1 {
        return Err("a guide's target is no plain 2D texture any more");
    }
    if !matches!(format, RGBA8_TYPELESS | RGBA8_UNORM | RGBA8_UNORM_SRGB) {
        return Err("a guide's target is no RGBA8 texture any more");
    }
    if size[0] < render[0] || size[1] < render[1] {
        return Err("a guide's target is smaller than the scene");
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
/// The frame of the last upscaling by ray reconstruction, plus one (0: none yet).
pub(crate) static LAST_FRAME: AtomicU64 = AtomicU64::new(0);
/// Of [`RECONSTRUCTED`], those given the title's camera (`DILIH_DLSS_CAMERA`); and the
/// upscalings [`AS_SR`] gave Super Resolution, since the last line.
pub(crate) static WITH_CAMERA: AtomicU64 = AtomicU64::new(0);
pub(crate) static BY_SWITCH: AtomicU64 = AtomicU64::new(0);

/// `DILIH_RR_AS_SR=1` (live, off unless `1`): DLSS Super Resolution does the upscaling while
/// ray reconstruction stays loaded, so one walk shows whether a smear is ray reconstruction's.
static AS_SR: crate::live::Switch = crate::live::Switch::new("DILIH_RR_AS_SR", crate::live::one);

/// Whether this upscaling is to be ray reconstruction's: loaded and working, and
/// [`AS_SR`] off (counted when it is on).
pub(crate) fn wanted() -> bool {
    if !ready() {
        return false;
    }
    let as_sr = AS_SR.on();
    BY_SWITCH.fetch_add(u64::from(as_sr), Relaxed);
    !as_sr
}

/// What the upscaling was given last ([`inputs_changed`]): bit 0 ray reconstruction, bit 1
/// the title's camera; `u8::MAX` none yet.
static LAST_INPUTS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(u8::MAX);

/// Whether the feature (ray reconstruction or Super Resolution) or the camera (the title's
/// or the placeholders) differs from the last upscaling's: its history was made of other
/// inputs (a live switch changed), so it is reset. Not at the first upscaling.
pub(crate) fn inputs_changed(rr: bool, camera: bool) -> bool {
    changed(&LAST_INPUTS, u8::from(rr) | u8::from(camera) << 1)
}

fn changed(last: &std::sync::atomic::AtomicU8, now: u8) -> bool {
    let was = last.swap(now, Relaxed);
    was != u8::MAX && was != now
}

/// Whether ray reconstruction did one of the last few frames' upscaling
/// (`crate::rrdenoise` leaves the title's denoisers out only then).
pub(crate) fn active() -> bool {
    let last = LAST_FRAME.load(Relaxed);
    last > 0 && crate::frame::current() < last + 4
}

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

/// The G-buffer targets the guides come from ([`guides`]).
pub(crate) struct Found {
    /// Tagged as they are: (title resource, Streamline buffer type).
    pub tags: Vec<(This, u32)>,
    /// The normal/roughness mode of a [`Plan::Direct`].
    pub mode: u32,
    /// What the decode pass reads (the normals', roughness's and specular
    /// targets) and whether it gives the specular albedo, for a
    /// [`Plan::Decode`].
    pub decode: Option<([This; 3], bool)>,
}

/// The guides for a `render`-sized scene; why not if they cannot be.
pub(crate) fn guides(render: [u32; 2], map: &GbufferMap) -> Result<Found, &'static str> {
    let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.as_ref().ok_or("no G-buffer bound yet")?;
    usable(seen.frame, crate::frame::current(), seen.size, render)?;
    let target = |slot: u8| -> Result<This, &'static str> {
        let resource = seen.slots[slot as usize] as This;
        if resource.is_null() || !crate::resource::is_resource(resource) {
            return Err("a G-buffer target of a guide is gone");
        }
        Ok(resource)
    };
    let (tags, mode, decode) = match map.plan() {
        Plan::Direct { tags, mode } => (tags, mode, None),
        Plan::Decode { tags, specular } => {
            let read = [target(map.normals)?, target(map.roughness_slot())?, target(map.specular)?];
            (tags, abi::DLSSD_PACKED, Some((read, specular)))
        }
    };
    let tags = tags.into_iter().map(|(slot, kind)| Ok((target(slot)?, kind))).collect::<Result<Vec<_>, &str>>()?;
    Ok(Found { tags, mode, decode })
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
    fn a_change_of_inputs_resets_the_history() {
        let last = std::sync::atomic::AtomicU8::new(u8::MAX);
        assert!(!changed(&last, 1), "the first upscaling has no history to reset");
        assert!(!changed(&last, 1));
        assert!(changed(&last, 3), "the title's camera came");
        assert!(changed(&last, 2), "Super Resolution in place of ray reconstruction");
        assert!(!changed(&last, 2));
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
        assert_eq!(
            GbufferMap::parse("albedo=0,specular=2/sqrt,normals=1/oct24,roughness=1r/smooth").unwrap(),
            GbufferMap::DEFAULT
        );
        let m = GbufferMap::parse("albedo=3, roughness=5").unwrap();
        assert_eq!(m.albedo, 3);
        assert_eq!(m.normals, GbufferMap::DEFAULT.normals);
        assert_eq!(m.normal_code, NormalCode::Oct24);
        assert_eq!(m.roughness, Roughness { slot: Some(5), channel: 0, smooth: false });
        assert_eq!(GbufferMap::parse("roughness:alpha").unwrap().roughness, Roughness { slot: None, channel: 3, smooth: false });
        assert_eq!(GbufferMap::parse("roughness=3b/smooth").unwrap().roughness, Roughness { slot: Some(3), channel: 2, smooth: true });
        assert_eq!(GbufferMap::parse("roughness=1w").unwrap().roughness.channel, 3);
        let m = GbufferMap::parse("normals=3/unorm,specular=5/raw").unwrap();
        assert_eq!((m.normals, m.normal_code, m.specular, m.specular_code), (3, NormalCode::Unorm, 5, SpecularCode::Raw));
        assert!(GbufferMap::parse("albedo").is_err());
        assert!(GbufferMap::parse("albedo=6").is_err());
        // The motion vectors are no guide.
        assert!(GbufferMap::parse("albedo=4").is_err());
        assert!(GbufferMap::parse("albedo=0/sqrt").is_err());
        assert!(GbufferMap::parse("normals=1/hemi").is_err());
        assert!(GbufferMap::parse("roughness=1q").is_err());
        assert!(GbufferMap::parse("emissive=1").is_err());
    }

    #[test]
    fn the_title_layout_is_decoded() {
        let m = GbufferMap::DEFAULT;
        assert_eq!(m.roughness_slot(), 1);
        assert!(m.decodes());
        assert_eq!(m.plan(), Plan::Decode { tags: vec![(0, abi::BUFFER_ALBEDO)], specular: true });
        let raw_specular = GbufferMap::parse("specular=2/raw").unwrap();
        assert_eq!(
            raw_specular.plan(),
            Plan::Decode { tags: vec![(0, abi::BUFFER_ALBEDO), (2, abi::BUFFER_SPECULAR_ALBEDO)], specular: false }
        );
    }

    #[test]
    fn plain_targets_are_tagged_as_they_are() {
        let packed = GbufferMap::parse("specular=2/raw,normals=1/raw,roughness=a").unwrap();
        assert!(!packed.decodes());
        assert_eq!(
            packed.plan(),
            Plan::Direct {
                tags: vec![(0, abi::BUFFER_ALBEDO), (2, abi::BUFFER_SPECULAR_ALBEDO), (1, abi::BUFFER_NORMAL_ROUGHNESS)],
                mode: abi::DLSSD_PACKED
            }
        );
        let apart = GbufferMap::parse("specular=2/raw,normals=1/raw,roughness=3").unwrap();
        let Plan::Direct { tags, mode } = apart.plan() else { panic!("not direct") };
        assert_eq!(mode, abi::DLSSD_UNPACKED);
        assert_eq!(&tags[2..], &[(1, abi::BUFFER_NORMALS), (3, abi::BUFFER_ROUGHNESS)]);
        // Smoothness, or another channel than Streamline reads: decoded.
        assert!(GbufferMap::parse("specular=2/raw,normals=1/raw,roughness=3/smooth").unwrap().decodes());
        assert!(GbufferMap::parse("specular=2/raw,normals=1/raw,roughness=3g").unwrap().decodes());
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
        // The title's opaque deferred set: sRGB albedo, RGBA8, RGBA8, RGBA8,
        // RG16F motion, RGBA8, with depth.
        let mut f = [29, 28, 28, 28, 34, 28, 0, 0, 45];
        assert!(is_gbuffer(&f));
        f[0] = 28;
        assert!(is_gbuffer(&f));
        // Without depth, with a seventh target, RG16F last, the decals' six
        // RGBA8, the lit scene's targets: not it.
        assert!(!is_gbuffer(&[29, 28, 28, 28, 34, 28, 0, 0, 0]));
        assert!(!is_gbuffer(&[29, 28, 28, 28, 34, 28, 28, 0, 45]));
        assert!(!is_gbuffer(&[28, 28, 28, 28, 28, 34, 0, 0, 45]));
        assert!(!is_gbuffer(&[29, 28, 28, 28, 28, 28, 0, 0, 45]));
        assert!(!is_gbuffer(&[10, 42, 0, 0, 0, 0, 0, 0, 45]));
        assert!(slot_holds_rgba8(5) && !slot_holds_rgba8(MOTION_SLOT) && !slot_holds_rgba8(6));
    }

    #[test]
    fn a_guide_is_still_the_target_it_was() {
        let r = [1706, 960];
        for format in [27, 28, 29] {
            assert!(guide_fits(3, 1, format, r, r).is_ok());
        }
        // A buffer, a volume, multisampled, another format, too small.
        assert!(guide_fits(1, 1, 0, [4096, 1], r).is_err());
        assert!(guide_fits(4, 1, 28, r, r).is_err());
        assert!(guide_fits(3, 4, 28, r, r).is_err());
        assert!(guide_fits(3, 1, 34, r, r).is_err());
        assert!(guide_fits(3, 1, 28, [853, 480], r).is_err());
    }

    #[test]
    fn a_gbuffer_guides_while_fresh_and_large_enough() {
        assert!(usable(100, 100, [1707, 960], [1707, 960]).is_ok());
        assert!(usable(100, 100 + FRESH_FRAMES, [2560, 1440], [1707, 960]).is_ok());
        assert!(usable(100, 101 + FRESH_FRAMES, [2560, 1440], [1707, 960]).is_err());
        assert!(usable(100, 100, [1280, 720], [1707, 960]).is_err());
    }
}
