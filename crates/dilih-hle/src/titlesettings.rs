//! The title's own graphics settings (`CSettingsManager::ApplySettings`,
//! build 1.0.2.1; RVAs from the preferred base 0x140000000), read and
//! changed while it runs, to measure each one's card time
//! (`DILIH_TITLE_SETTING`, `DILIH_TITLE_SETTINGS_DUMP`; README "Live switches").
//!
//! Nothing of this runs unless one of the two variables is set at the start.
//! Then two hooks:
//! - ApplySettings' entry (`+0x22434a0`; its first instructions are copied
//!   only if [`prologue_len`] knows them): its arguments (rcx, rdx, r8, r9),
//!   kept to call it again after a change, unless one points into the
//!   calling thread's stack; its caller, logged.
//! - The `call +0x5eef340` at `+0x2243728` inside it (the vehicle LOD bias
//!   setter): rsi there is the settings struct (`<lodScale>` +0xd4,
//!   `<smallCullThreshold>` +0x10c, `<vehicleLodBias>` +0x184, as
//!   `dilih_loader::engine` knows them). `DILIH_VEHICLE_LOD_BIAS`
//!   patches that call away: then this hook is refused, said so.
//!
//! Once the struct is known a thread of ours logs it once: the members of
//! the title's parser description of it, if the image holds one we
//! recognise (found by the three known members' names, as joaat hashes or as
//! strings, next to their known offsets), named where a name is known, each
//! with its value; and its first 0x400 bytes raw. It then follows the live
//! switch every 250 ms: on a change it puts back what the last value wrote,
//! writes the new, logs each, and calls ApplySettings again with the title's
//! last arguments (`DILIH_TITLE_SETTING_REAPPLY=0`: not called; the
//! title's next own call takes them). Values asked are written again at
//! every ApplySettings entry, in case the title refills the struct.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use dilih_gpu::live::{self, Switch};
use dilih_loader::callhook::{self, Regs};
use dilih_loader::engine::{LOD_SCALE_GLOBAL_RVA, VEHICLE_LOD_BIAS, VEHICLE_LOD_BIAS_SETTER_RVA};

const APPLY: usize = 0x22434a0;
const PREFERRED: usize = 0x1_4000_0000;
const NAME: &str = "DILIH_TITLE_SETTING";
/// Our runs keep this target's info lines (`DILIH_LOG`).
const LOG: &str = "dilih_gpu::host";
/// Bytes of the struct logged raw.
const RAW: usize = 0x400;

static SETTING: Switch = Switch::new(NAME, live::text_hash);
static BASE: AtomicUsize = AtomicUsize::new(0);
static STRUCT: AtomicUsize = AtomicUsize::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);
/// ApplySettings' arguments at the title's last call (rcx, rdx, r8, r9).
static ARGS: Mutex<Option<[u64; 4]>> = Mutex::new(None);
/// Offsets written: (width, the title's u32 there before, ours).
static WRITTEN: Mutex<BTreeMap<usize, (Width, u32, u32)>> = Mutex::new(BTreeMap::new());
/// Names the parser description gave (normalised, see [`normal`]) and their offsets.
static NAMES: Mutex<Vec<(String, usize)>> = Mutex::new(Vec::new());

thread_local! {
    /// On while our thread calls ApplySettings.
    static OURS: Cell<bool> = const { Cell::new(false) };
}

/// Members known from `dilih_loader::engine` (normalised names), all floats.
const KNOWN: [(&str, usize); 4] =
    [("lodscale", 0xd4), ("smallcullthreshold", 0x10c), ("smallcull", 0x10c), ("vehiclelodbias", 0x184)];

/// Names tried against the parser description's hashes (joaat as written and
/// lowercased): the console's settings names as far as known, and those of
/// another fork's settings menu.
const CANDIDATES: &[&str] = &[
    "lodScale", "LodScale", "lod_scale", "smallCullThreshold", "small_cull_threshold",
    "vehicleLodBias", "vehicle_lod_bias", "pedLodBias", "ped_lod_bias", "maxLodScale",
    "MaxLodScale", "Tessellation", "tessellation", "tessellationQuality", "ShadowQuality",
    "shadowQuality", "shadow_quality", "ReflectionQuality", "reflectionQuality",
    "reflection_quality", "reflectionMSAA", "ReflectionMSAA", "SSAO", "ssao", "ssaoQuality",
    "AnisotropicFiltering", "anisotropicFiltering", "MSAA", "msaa", "TextureQuality",
    "textureQuality", "texture_quality", "ParticleQuality", "particleQuality", "WaterQuality",
    "waterQuality", "GrassQuality", "grassQuality", "ShaderQuality", "shaderQuality",
    "Shadow_SoftShadows", "softShadows", "UltraShadows_Enabled", "Shadow_ParticleShadows",
    "Shadow_Distance", "shadowDistance", "Shadow_LongShadows", "Shadow_SplitZStart",
    "Shadow_SplitZEnd", "Reflection_MipBlur", "FXAA_Enabled", "TXAA_Enabled",
    "Lighting_FogVolumes", "Shader_SSA", "PostFX", "postFx", "DoF", "dof",
    "HdStreamingInFlight", "MotionBlurStrength", "motionBlurStrength", "motionBlur",
    "motion_blur", "motionBlurEnabled", "CityDensity", "cityDensity", "PedVarietyMultiplier",
    "VehicleVarietyMultiplier", "gi", "giQuality", "gi_quality", "GIQuality",
    "globalIllumination", "global_illumination", "lighting", "lightingQuality",
    "lighting_quality", "localShadow", "localShadows", "localShadowQuality",
    "local_shadow_quality", "local_shadow", "sunShadow", "sunShadowQuality",
    "sun_shadow_quality", "sun_shadow", "sunScreenSpaceShadow", "sun_screen_space_shadow",
    "sunScreenSpaceShadows", "screenSpaceShadows", "contactShadows", "volumetrics",
    "volumetric", "volumetricQuality", "volumetric_quality", "volumetricsQuality",
    "volumetricFog", "reflection", "reflections", "mirror", "mirrorQuality", "mirror_quality",
    "bvhQuality", "bvh_quality", "BvhQuality", "bvh", "rtQuality", "raytracing", "rayTracing",
    "rtReflections", "rtShadows", "rtGi", "asyncCompute", "asyncComputeEnabled",
    "async_compute_enabled", "async_compute", "texLodScale", "tex_lod_scale", "textureLodScale",
    "texLodScaleHigh", "texLodScaleLow", "tex_lod_scale_high", "tex_lod_scale_low", "hairBudget",
    "hair_budget", "hair", "hairQuality", "taa", "TAA", "taaEnabled", "taa_enabled",
    "antiAliasing", "upscaler", "dynamicResolution", "dynamicResolutionEnabled", "resolutionScale",
    "fsr", "fsrQuality", "sharpness", "fov", "fieldOfView", "frameRateLimit", "targetFrameRate",
    "vsync", "hdr", "streamingBudget", "streaming_budget", "textureBudget", "particleBudget",
    "lodDistance", "drawDistance", "foliageDensity", "grassDensity", "crowdDensity",
    "trafficDensity", "pedDensity", "vehicleDensity", "decalQuality", "skyQuality",
    "cloudQuality", "cloudsQuality", "atmosphereQuality", "fogQuality", "aoQuality",
];

/// How many bytes a write covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Width {
    Byte,
    Int,
    Float,
}

#[derive(Debug, Clone, PartialEq)]
enum Key {
    At(usize),
    Name(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Value {
    Int(i64),
    Float(f32),
}

/// One `key[:b|:i|:f]=value` of the switch.
#[derive(Debug, Clone, PartialEq)]
struct Ask {
    key: Key,
    width: Option<Width>,
    value: Value,
}

/// A name as compared: lowercase, without `_`.
fn normal(name: &str) -> String {
    name.chars().filter(|&c| c != '_').map(|c| c.to_ascii_lowercase()).collect()
}

/// A decimal or `0x` hex integer, `-` allowed.
fn number(s: &str) -> Option<i64> {
    let s = s.trim();
    let (neg, s) = s.strip_prefix('-').map_or((false, s), |r| (true, r));
    let v = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => i64::from_str_radix(hex, 16).ok()?,
        None => s.parse().ok()?,
    };
    Some(if neg { -v } else { v })
}

/// The switch's text: `key[:b|:i|:f]=value`, comma separated. A key is a
/// member's name or `+offset` (`+0x1a0`, `+416`); a value with a `.` (or
/// `:f`) is a float, else an integer.
fn parse(text: &str) -> Result<Vec<Ask>, String> {
    let mut asks = Vec::new();
    for item in text.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let (key, value) = item.split_once('=').ok_or_else(|| format!("{item}: not key=value"))?;
        let (key, width) = match key.trim().rsplit_once(':') {
            Some((k, "b")) => (k, Some(Width::Byte)),
            Some((k, "i")) => (k, Some(Width::Int)),
            Some((k, "f")) => (k, Some(Width::Float)),
            Some(_) => return Err(format!("{item}: a width is :b, :i or :f")),
            None => (key.trim(), None),
        };
        let key = match key.strip_prefix('+') {
            Some(off) => Key::At(
                number(off)
                    .and_then(|o| usize::try_from(o).ok())
                    .filter(|&o| o < 0x10000)
                    .ok_or_else(|| format!("{item}: an offset is +0x.. or +decimal, under 0x10000"))?,
            ),
            None if !normal(key).is_empty() => Key::Name(normal(key)),
            None => return Err(format!("{item}: no name")),
        };
        let value = value.trim();
        let value = if width == Some(Width::Float) || value.contains('.') {
            Value::Float(
                value.parse::<f32>().ok().filter(|f| f.is_finite()).ok_or_else(|| format!("{item}: not a float"))?,
            )
        } else {
            Value::Int(number(value).ok_or_else(|| format!("{item}: not an integer"))?)
        };
        asks.push(Ask { key, width, value });
    }
    Ok(asks)
}

/// The width and bits to write `value` at `off`, where the title's u32 is `cur`.
fn resolve(width: Option<Width>, value: Value, cur: u32, off: usize) -> Result<(Width, u32), String> {
    let int = |v: i64| i32::try_from(v).map(|v| v as u32).or_else(|_| u32::try_from(v)).map_err(|_| format!("{v}: too large"));
    match (width, value) {
        (_, Value::Float(f)) if width != Some(Width::Byte) && width != Some(Width::Int) => Ok((Width::Float, f.to_bits())),
        (_, Value::Float(_)) => Err("a float with :b or :i".into()),
        (Some(Width::Float), Value::Int(v)) => Ok((Width::Float, (v as f32).to_bits())),
        (Some(Width::Int), Value::Int(v)) => Ok((Width::Int, int(v)?)),
        (Some(Width::Byte), Value::Int(v)) => u8::try_from(v).map(|b| (Width::Byte, u32::from(b))).map_err(|_| format!("{v}: not a byte")),
        // shortcut: the width is guessed (a 4-aligned u32 of 256 or more, or a value that needs it, is written whole, else its low byte); `:b`/`:i` say it.
        (None, Value::Int(v)) if off.is_multiple_of(4) && (cur >= 0x100 || !(0..0x100).contains(&v)) => Ok((Width::Int, int(v)?)),
        (None, Value::Int(v)) => u8::try_from(v).map(|b| (Width::Byte, u32::from(b))).map_err(|_| format!("{v}: not a byte at an unaligned offset (say :i)")),
    }
}

/// Jenkins one-at-a-time, the title's name hash.
fn joaat(s: &str) -> u32 {
    let mut h: u32 = 0;
    for b in s.bytes() {
        h = h.wrapping_add(u32::from(b));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// The length of whole instructions at a function's start, at least 5
/// bytes, if each is one a thunk can run anywhere: `push r`, `sub rsp, imm`,
/// `mov r, r`, `mov`/`lea` with `[rsp+disp8]`.
fn prologue_len(code: &[u8]) -> Option<usize> {
    let mut at = 0;
    while at < 5 {
        let c = code.get(at..)?;
        let rex_w = |b: u8| b & 0xF8 == 0x48;
        at += match *c {
            [0x50..=0x57, ..] => 1,
            [0x40..=0x4F, 0x50..=0x57, ..] => 2,
            [r, 0x83, 0xEC, _, ..] if rex_w(r) => 4,
            [r, 0x81, 0xEC, _, _, _, _, ..] if rex_w(r) => 7,
            [r, 0x89 | 0x8B | 0x8D, m, 0x24, _, ..] if rex_w(r) && m & 0xC7 == 0x44 => 5,
            [r, 0x89 | 0x8B, m, ..] if rex_w(r) && m & 0xC0 == 0xC0 => 3,
            _ => return None,
        };
    }
    Some(at)
}

/// Readable memory, as slices at their addresses (adjacent ones joined).
struct Image<'a> {
    regions: Vec<(usize, &'a [u8])>,
}

impl Image<'_> {
    fn bytes(&self, at: usize, n: usize) -> Option<&[u8]> {
        let i = self.regions.partition_point(|r| r.0 <= at).checked_sub(1)?;
        let (start, b) = self.regions[i];
        b.get(at - start..at - start + n)
    }
    fn u32(&self, at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(at, 4)?.try_into().ok()?))
    }
    fn u64(&self, at: usize) -> Option<u64> {
        Some(u64::from_le_bytes(self.bytes(at, 8)?.try_into().ok()?))
    }
    /// A name-like C string (1..64 of `[A-Za-z0-9_.]`) at `at`.
    fn cstr(&self, at: usize) -> Option<String> {
        let (start, b) = self.regions[self.regions.partition_point(|r| r.0 <= at).checked_sub(1)?];
        let b = b.get(at - start..)?;
        let n = b.iter().take(65).position(|&c| c == 0)?;
        let s = &b[..n];
        (n > 0 && s.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'.'))
            .then(|| String::from_utf8_lossy(s).into_owned())
    }
}

/// A member of the parser's description: its name (or hash), offset, and
/// the 8 bytes after the offset (type and the like, raw).
#[derive(Debug, Clone, PartialEq)]
struct Member {
    name: String,
    off: usize,
    tail: u64,
}

/// The struct's members as the parser describes them, and how they were found.
fn members(img: &Image) -> (String, Vec<Member>) {
    const ANCHORS: [(&[&str], u32); 3] = [
        (&["lodScale", "LodScale", "lod_scale"], 0xd4),
        (&["smallCullThreshold", "SmallCullThreshold", "small_cull_threshold"], 0x10c),
        (&["vehicleLodBias", "VehicleLodBias", "vehicle_lod_bias"], 0x184),
    ];
    let mut hashes = BTreeMap::new();
    let mut strings = BTreeMap::new();
    for (i, (names, _)) in ANCHORS.iter().enumerate() {
        for n in *names {
            hashes.insert(joaat(n), i);
            hashes.insert(joaat(&n.to_ascii_lowercase()), i);
            let needle: Vec<u8> = n.bytes().chain([0]).collect();
            for &(start, b) in &img.regions {
                let mut p = 0;
                while let Some(k) = b.get(p..).and_then(|r| r.iter().position(|&c| c == needle[0])) {
                    p += k;
                    // A string starts after a 0 (or a region's start).
                    if b[p..].starts_with(&needle) && (p == 0 || b[p - 1] == 0) {
                        strings.insert((start + p) as u64, i);
                    }
                    p += 1;
                }
            }
        }
    }
    // (by pointer, d) -> anchor -> descriptor addresses (a few: chance matches too)
    let mut votes: BTreeMap<(bool, usize), BTreeMap<usize, Vec<usize>>> = BTreeMap::new();
    for &(start, b) in &img.regions {
        let first = (start.next_multiple_of(4) - start).min(b.len());
        for (k, w) in b[first..].chunks_exact(4).enumerate() {
            let (i, p) = (first + 4 * k, start + first + 4 * k);
            let v = u32::from_le_bytes(w.try_into().unwrap_or_default());
            let by_hash = hashes.get(&v).map(|&i| (false, i, 4));
            let by_ptr = (!strings.is_empty() && p.is_multiple_of(8))
                .then(|| b.get(i..i + 8))
                .flatten()
                .and_then(|q| strings.get(&u64::from_le_bytes(q.try_into().unwrap_or_default())))
                .map(|&i| (true, i, 8));
            for (ptr, i, from) in by_hash.into_iter().chain(by_ptr) {
                for d in (from..=0x20).step_by(4) {
                    if img.u32(p + d) == Some(ANCHORS[i].1) {
                        let at = votes.entry((ptr, d)).or_default().entry(i).or_default();
                        if at.len() < 16 {
                            at.push(p);
                        }
                    }
                }
            }
        }
    }
    let Some((&(ptr, d), found)) = votes.iter().filter(|v| v.1.len() >= 2).max_by_key(|v| v.1.len()) else {
        return (format!("no parser description found ({} name strings in the image)", strings.len()), Vec::new());
    };
    let mut name_of: BTreeMap<u32, &str> = BTreeMap::new();
    for n in CANDIDATES {
        name_of.entry(joaat(n)).or_insert(n);
        name_of.entry(joaat(&n.to_ascii_lowercase())).or_insert(n);
    }
    let member = |q: usize| -> Option<Member> {
        let off = img.u32(q + d).filter(|&o| o < 0x10000)? as usize;
        let name = if ptr {
            img.cstr(img.u64(q)? as usize)?
        } else {
            let h = img.u32(q)?;
            name_of.get(&h).map_or_else(|| format!("#{h:08x}"), |n| n.to_string())
        };
        Some(Member { name, off, tail: img.u64(q + d + 4).unwrap_or(0) })
    };
    let anchors: Vec<usize> = found.values().flatten().copied().collect();
    let how = format!("{} known names by {}, offset at +{d:#x}", found.len(), if ptr { "name pointers" } else { "joaat hashes" });
    // The table of pointers to the descriptions that holds an anchor's.
    let mut slot = None;
    'find: for &(start, b) in &img.regions {
        let first = (start.next_multiple_of(8) - start).min(b.len());
        for (k, w) in b[first..].chunks_exact(8).enumerate() {
            let v = u64::from_le_bytes(w.try_into().unwrap_or_default()) as usize;
            if anchors.contains(&v) {
                slot = Some(start + first + 8 * k);
                break 'find;
            }
        }
    }
    let Some(mut slot) = slot else {
        let list = anchors.iter().filter_map(|&q| member(q)).collect();
        return (format!("{how}; no table of them, anchors only"), list);
    };
    let at = |s: usize| img.u64(s).and_then(|q| member(q as usize));
    let mut n = 0;
    while n < 1024 && slot >= 8 && at(slot - 8).is_some() {
        slot -= 8;
        n += 1;
    }
    let list: Vec<Member> = (0..1024).map_while(|k| at(slot + 8 * k)).collect();
    (format!("{how}; table at {slot:#x}"), list)
}

/// A u32 as it most likely reads: small integer, float, or hex.
fn dword(v: u32) -> String {
    let f = f32::from_bits(v);
    if v < 0x10000 {
        v.to_string()
    } else if f.is_finite() && (1e-4..1e6).contains(&f.abs()) {
        format!("{f}f")
    } else {
        format!("{v:#x}")
    }
}

fn show(w: Width, bits: u32) -> String {
    match w {
        Width::Byte => (bits & 0xff).to_string(),
        Width::Int => (bits as i32).to_string(),
        Width::Float => f32::from_bits(bits).to_string(),
    }
}

/// The u32 at `at`, an address [`reach`] found readable.
fn read(at: usize) -> u32 {
    // SAFETY: committed readable memory (the caller checked with `reach`).
    u32::from_le_bytes(unsafe { std::ptr::read_volatile(at as *const [u8; 4]) })
}

/// The end of readable memory from the struct at `s` on (at most 64 KiB on).
fn reach(s: usize) -> usize {
    readable(s, 0x10000).first().filter(|r| r.0 == s).map_or(s, |r| r.0 + r.1)
}

fn write(at: usize, w: Width, bits: u32) {
    // SAFETY: as `read`; the title reads these fields, it does not hold them.
    unsafe {
        match w {
            Width::Byte => std::ptr::write_volatile(at as *mut u8, bits as u8),
            Width::Int | Width::Float => std::ptr::write_volatile(at as *mut [u8; 4], bits.to_le_bytes()),
        }
    }
}

/// Committed readable memory in `from..from + len`, adjacent regions joined.
fn readable(from: usize, len: usize) -> Vec<(usize, usize)> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery};
    let (mut out, mut at, end): (Vec<(usize, usize)>, _, _) = (Vec::new(), from, from + len);
    while at < end {
        // SAFETY: plain data, filled by VirtualQuery.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a query of our own address space.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        let next = (m.BaseAddress as usize + m.RegionSize).min(end);
        if m.State == MEM_COMMIT && m.Protect != 0 && m.Protect & (PAGE_GUARD | PAGE_NOACCESS) == 0 {
            match out.last_mut() {
                Some(last) if last.0 + last.1 == at => last.1 += next - at,
                _ => out.push((at, next - at)),
            }
        }
        at = next;
    }
    out
}

fn image_size(base: usize) -> usize {
    // SAFETY: the mapped image's headers.
    unsafe {
        let pe = (base as *const u8).add(0x3c).cast::<u32>().read_unaligned() as usize;
        (base as *const u8).add(pe + 0x50).cast::<u32>().read_unaligned() as usize
    }
}

fn in_stack(a: u64) -> bool {
    let (mut lo, mut hi) = (0usize, 0usize);
    // SAFETY: two writable usizes.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits(&mut lo, &mut hi) };
    (lo as u64..hi as u64).contains(&a)
}

/// Logs the struct once: its members as the parser describes them, and raw.
fn dump(s: usize) {
    let base = BASE.load(Ordering::Relaxed);
    let size = image_size(base);
    let regions = readable(base, size);
    let img = Image {
        // SAFETY: committed readable pages of the image, as VirtualQuery said.
        regions: regions.iter().map(|&(a, n)| (a, unsafe { std::slice::from_raw_parts(a as *const u8, n) })).collect(),
    };
    let (how, list) = members(&img);
    let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    for m in list.iter().filter(|m| !m.name.starts_with('#')) {
        names.push((normal(&m.name), m.off));
    }
    drop(names);
    let end = reach(s);
    let value = |off: usize| if s + off + 4 <= end { dword(read(s + off)) } else { "?".into() };
    let mut line = String::new();
    for m in &list {
        line += &format!("{} +{:#x}={} [{:016x}]; ", m.name, m.off, value(m.off), m.tail);
    }
    let known: Vec<String> = KNOWN.iter().filter(|k| k.0 != "smallcull").map(|&(n, o)| format!("{n} +{o:#x}={}", value(o))).collect();
    let place = if (base..base + size).contains(&s) { format!("image+{:#x}", s - base) } else { "heap".into() };
    tracing::info!(target: LOG, "title settings: struct at {s:#x} ({place}); known: {}", known.join(", "));
    tracing::info!(target: LOG, "title settings: {} parser members ({how}): {line}", list.len());
    for row in (s..end.min(s + RAW)).step_by(32).filter(|r| r + 32 <= end) {
        let words: Vec<String> = (0..8).map(|k| dword(read(row + 4 * k))).collect();
        tracing::info!(target: LOG, "title settings raw +{:#05x}: {}", row - s, words.join(" "));
    }
}

/// The offset and known width of a name.
fn lookup(name: &str) -> Option<(usize, Option<Width>)> {
    if let Some(&(_, o)) = KNOWN.iter().find(|k| k.0 == name) {
        return Some((o, Some(Width::Float)));
    }
    NAMES.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|n| n.0 == name).map(|n| (n.1, None))
}

/// Applies the switch's text `text` to the struct at `s`.
fn change(s: usize, text: Option<&str>) {
    let asks = match text.map(parse).transpose() {
        Ok(a) => a.unwrap_or_default(),
        Err(e) => {
            tracing::warn!(target: LOG, "{NAME}: {e}; nothing changed");
            return;
        }
    };
    let end = reach(s);
    let mut written = WRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
    let was_lod = written.contains_key(&LOD_SCALE);
    // Every key resolved first: one bad key changes nothing.
    let mut plan = Vec::new();
    for ask in &asks {
        let (off, known, label) = match &ask.key {
            Key::At(o) => (*o, None, format!("+{o:#x}")),
            Key::Name(n) => match lookup(n) {
                Some((o, w)) => (o, w, n.clone()),
                None => {
                    let names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
                    let all: Vec<&str> = KNOWN.iter().map(|k| k.0).chain(names.iter().map(|n| n.0.as_str())).collect();
                    tracing::warn!(target: LOG, "{NAME}: no member named {n} (named: {}; or +offset); nothing changed", all.join(" "));
                    return;
                }
            },
        };
        if s + off + 4 > end {
            tracing::warn!(target: LOG, "{NAME}: {label}: +{off:#x} lies past the struct's readable memory; nothing changed");
            return;
        }
        let title = written.get(&off).map_or_else(|| read(s + off), |w| w.1);
        match resolve(ask.width.or(known), ask.value, title, off) {
            Ok((w, bits)) => plan.push((off, w, bits, label)),
            Err(e) => {
                tracing::warn!(target: LOG, "{NAME}: {label}: {e}; nothing changed");
                return;
            }
        }
    }
    for (&off, &(w, title, _)) in written.iter().filter(|(o, _)| !plan.iter().any(|p| p.0 == **o)) {
        write(s + off, w, title);
        tracing::info!(target: LOG, "title setting +{off:#x}: back to the title's {}", show(w, title));
    }
    written.retain(|o, _| plan.iter().any(|p| p.0 == *o));
    for (off, w, bits, label) in plan {
        let now = read(s + off);
        let title = written.get(&off).map_or(now, |e| e.1);
        write(s + off, w, bits);
        written.insert(off, (w, title, bits));
        tracing::info!(target: LOG, "title setting {label} (+{off:#x}): {} -> {} ({w:?}; the title's {})", show(w, now), show(w, bits), show(w, title));
    }
    let lod = written.get(&LOD_SCALE).map(|e| e.2).or(was_lod.then(|| read(s + LOD_SCALE)));
    drop(written);
    reapply();
    if let Some(bits) = lod {
        lod_globals(f32::from_bits(bits));
    }
}

/// `<lodScale>`'s offset in the struct.
const LOD_SCALE: usize = 0xd4;
/// The world's LOD distance ApplySettings derives from it (`+0x5edebc0`).
const LOD_DISTANCE_RVA: usize = 0x6b520b0;

/// Writes the two globals ApplySettings makes of `<lodScale>` (the raw value
/// and `clamp(v, 0, 1) * 950 + 50`), so a change holds without a re-apply
/// and over `DILIH_LOD_SCALE`'s patched load.
fn lod_globals(v: f32) {
    let base = BASE.load(Ordering::Relaxed);
    let dist = v.clamp(0.0, 1.0) * 950.0 + 50.0;
    write(base + LOD_SCALE_GLOBAL_RVA, Width::Float, v.to_bits());
    write(base + LOD_DISTANCE_RVA, Width::Float, dist.to_bits());
    tracing::info!(target: LOG, "title setting lod_scale: globals {v} and {dist} m written");
}

/// Calls ApplySettings with the title's last arguments, unless asked not to.
fn reapply() {
    if std::env::var("DILIH_TITLE_SETTING_REAPPLY").is_ok_and(|v| v.trim() == "0") {
        tracing::info!(target: LOG, "title settings: written, not re-applied (DILIH_TITLE_SETTING_REAPPLY=0): the title's next ApplySettings takes them");
        return;
    }
    let Some(a) = *ARGS.lock().unwrap_or_else(PoisonError::into_inner) else {
        tracing::info!(target: LOG, "title settings: written; no arguments of the title's call kept (entry not hooked, or one pointed into its stack): its next ApplySettings takes them");
        return;
    };
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: ApplySettings, called as the title last called it (arguments not on its stack).
    let apply: unsafe extern "C" fn(u64, u64, u64, u64) -> u64 = unsafe { std::mem::transmute(base + APPLY) };
    OURS.set(true);
    // SAFETY: as above.
    unsafe { apply(a[0], a[1], a[2], a[3]) };
    OURS.set(false);
    tracing::info!(target: LOG, "title settings: ApplySettings called again ({} calls so far)", CALLS.load(Ordering::Relaxed));
}

/// Our thread: the dump once the struct is known, then the switch.
fn follow(hooks: bool) {
    let mut last = None;
    let mut lod = LodLive { title: None, ours: 0 };
    let mut tick = 0u64;
    loop {
        std::thread::sleep(Duration::from_millis(250));
        tick += 1;
        lod.tick(tick, hooks);
        if !hooks {
            continue;
        }
        let s = STRUCT.load(Ordering::Relaxed);
        if s == 0 {
            continue;
        }
        if last.is_none() {
            dump(s);
        }
        let v = SETTING.get();
        if last == Some(v) {
            continue;
        }
        let first = last.is_none();
        last = Some(v);
        if v == 0 && first {
            continue; // nothing asked yet, nothing to undo
        }
        change(s, live::text(NAME).as_deref());
    }
}

/// `DILIH_LOD_SCALE_LIVE` (`0.05..=1.0`, `low`/`med`/`high` as `DILIH_LOD_SCALE`): the
/// world LOD scale while the title runs; its f32 bits, 0 unset.
static LOD_LIVE: Switch = Switch::new("DILIH_LOD_SCALE_LIVE", |t| {
    t.and_then(dilih_loader::engine::parse_lod_scale).map_or(0, |v| u64::from(v.to_bits()))
});

/// What `DILIH_LOD_SCALE_LIVE` wrote: the title's two globals before it, and its value.
struct LodLive {
    title: Option<(u32, u32)>,
    ours: u32,
}

impl LodLive {
    /// Every 250 ms: the two globals held at the switch's value (written again
    /// if the title's ApplySettings put its own back), the title's back when
    /// it is unset; a line on each change and once a second while set.
    fn tick(&mut self, tick: u64, hooks: bool) {
        let base = BASE.load(Ordering::Relaxed);
        let (raw_at, dist_at) = (base + LOD_SCALE_GLOBAL_RVA, base + LOD_DISTANCE_RVA);
        let v = LOD_LIVE.get() as u32;
        if v == 0 {
            if let Some((raw, dist)) = self.title.take() {
                write(raw_at, Width::Float, raw);
                write(dist_at, Width::Float, dist);
                self.ours = 0;
                tracing::info!(target: LOG, "lod scale live: off, the title's {} ({} m) back", f32::from_bits(raw), f32::from_bits(dist));
            }
            return;
        }
        let now = (read(raw_at), read(dist_at));
        let title = *self.title.get_or_insert(now);
        let want = (v, (f32::from_bits(v).clamp(0.0, 1.0) * 950.0 + 50.0).to_bits());
        let changed = v != self.ours;
        if now != want {
            write(raw_at, Width::Float, want.0);
            write(dist_at, Width::Float, want.1);
            let s = STRUCT.load(Ordering::Relaxed);
            if s != 0 {
                // The title's own re-apply then keeps it.
                write(s + LOD_SCALE, Width::Float, v);
            }
        }
        if changed {
            self.ours = v;
            tracing::info!(
                target: LOG,
                "lod scale live: {} -> {} ({} m; the title's {})",
                f32::from_bits(now.0),
                f32::from_bits(v),
                f32::from_bits(want.1),
                f32::from_bits(title.0)
            );
            if hooks && STRUCT.load(Ordering::Relaxed) != 0 {
                reapply();
            }
        }
        if tick.is_multiple_of(4) {
            tracing::info!(
                target: LOG,
                "lod scale live: in effect {} ({} m)",
                f32::from_bits(read(raw_at)),
                f32::from_bits(read(dist_at))
            );
        }
    }
}

unsafe extern "C" fn entered(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers.
    let r = unsafe { *regs };
    let n = CALLS.fetch_add(1, Ordering::Relaxed) + 1;
    let ours = OURS.get();
    let args = [r.rcx, r.rdx, r.r8, r.r9];
    let on_stack = args.iter().any(|&a| in_stack(a));
    if !ours {
        *ARGS.lock().unwrap_or_else(PoisonError::into_inner) = (!on_stack).then_some(args);
    }
    if n <= 4 || n.is_power_of_two() {
        let base = BASE.load(Ordering::Relaxed);
        // SAFETY: a thread id of our process.
        let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        tracing::info!(target: LOG, 
            "title settings: ApplySettings call {n} (thread {tid}{}), from {:#x}, rcx {:#x} rdx {:#x} r8 {:#x} r9 {:#x}{}",
            if ours { ", ours" } else { "" },
            (r.ret as usize).wrapping_sub(base).wrapping_add(PREFERRED),
            r.rcx, r.rdx, r.r8, r.r9,
            if on_stack { " (one on its stack: not kept)" } else { "" }
        );
    }
    let s = STRUCT.load(Ordering::Relaxed);
    if !ours && s != 0 {
        for (&off, &(w, _, bits)) in WRITTEN.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            write(s + off, w, bits);
        }
    }
}

unsafe extern "C" fn applying(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers.
    let rsi = unsafe { (*regs).rsi };
    if in_stack(rsi) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(target: LOG, "title settings: the struct ApplySettings reads ({rsi:#x}) is on its thread's stack: {NAME} cannot reach it"));
        return;
    }
    let was = STRUCT.swap(rsi as usize, Ordering::Relaxed);
    if was != rsi as usize {
        tracing::info!(target: LOG, "title settings: ApplySettings reads the struct at {rsi:#x} (was {was:#x})");
    }
}

/// Installs the hooks if `DILIH_TITLE_SETTING` or `DILIH_TITLE_SETTINGS_DUMP=1` is set.
///
/// # Safety
/// `base` is the title's mapped image, and no title code runs yet.
pub unsafe fn install(base: usize) {
    let dump = std::env::var("DILIH_TITLE_SETTINGS_DUMP").is_ok_and(|v| v.trim() == "1");
    let hooks = dump || std::env::var(NAME).is_ok();
    // `DILIH_LOD_SCALE_LIVE` needs no hook: our thread runs with a live file or the variable.
    let lod = std::env::var_os("DILIH_LIVE_FILE").is_some() || std::env::var_os("DILIH_LOD_SCALE_LIVE").is_some();
    BASE.store(base, Ordering::Relaxed);
    // SAFETY: the caller's promise.
    if !(hooks && unsafe { hook(base) }) && !lod {
        return;
    }
    if let Err(e) = std::thread::Builder::new().name("dilih-title-settings".into()).stack_size(8 << 20).spawn(move || follow(hooks)) {
        tracing::warn!(target: LOG, "title settings: no thread ({e})");
    }
}

/// The two hooks; whether the struct's is in.
///
/// # Safety
/// As [`install`].
unsafe fn hook(base: usize) -> bool {
    // SAFETY: inside the mapped image's .text.
    let code = unsafe { std::slice::from_raw_parts((base + APPLY) as *const u8, 16) }.to_vec();
    match prologue_len(&code) {
        // SAFETY: the caller's promise; `hook_entry` checks the bytes.
        Some(n) => match unsafe { callhook::hook_entry(base + APPLY, &code[..n], entered) } {
            Ok(()) => tracing::info!(target: LOG, "title settings: ApplySettings ({:#x}) entry hooked", PREFERRED + APPLY),
            Err(e) => tracing::warn!(target: LOG, error = %e, "title settings: ApplySettings entry not hooked: changes wait for the title's own next call"),
        },
        None => tracing::warn!(target: LOG, found = ?code, "title settings: ApplySettings entry not hooked (first instructions not ones we copy): changes wait for the title's own next call"),
    }
    let site = VEHICLE_LOD_BIAS.at + 8;
    // SAFETY: the caller's promise; `redirect_call` checks the call.
    if let Err(e) = unsafe { callhook::redirect_call(base + site, base + VEHICLE_LOD_BIAS_SETTER_RVA, applying) } {
        tracing::warn!(target: LOG, error = %e, "title settings: struct hook at {:#x} not installed (DILIH_VEHICLE_LOD_BIAS set, or another build): {NAME} and the dump do nothing", PREFERRED + site);
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_text_is_parsed() {
        let a = parse("bvh_quality=1, +0x1a0=0.5,+416:b=3, lodScale:f=1,+0x10:i=-1").unwrap();
        assert_eq!(a[0], Ask { key: Key::Name("bvhquality".into()), width: None, value: Value::Int(1) });
        assert_eq!(a[1], Ask { key: Key::At(0x1a0), width: None, value: Value::Float(0.5) });
        assert_eq!(a[2], Ask { key: Key::At(416), width: Some(Width::Byte), value: Value::Int(3) });
        assert_eq!(a[3], Ask { key: Key::Name("lodscale".into()), width: Some(Width::Float), value: Value::Float(1.0) });
        assert_eq!(a[4].value, Value::Int(-1));
        assert_eq!(parse("").unwrap(), vec![]);
        assert!(parse("gi").is_err());
        assert!(parse("+0x10000=1").is_err());
        assert!(parse("gi:x=1").is_err());
        assert!(parse("gi=high").is_err());
        assert!(parse("=1").is_err());
    }

    #[test]
    fn widths_are_chosen_safely() {
        assert_eq!(resolve(None, Value::Float(0.5), 0, 0xd4), Ok((Width::Float, 0.5f32.to_bits())));
        assert_eq!(resolve(Some(Width::Float), Value::Int(1), 0, 0xd4), Ok((Width::Float, 1f32.to_bits())));
        // A small field (or bools packed): only its low byte.
        assert_eq!(resolve(None, Value::Int(2), 3, 0x40), Ok((Width::Byte, 2)));
        assert_eq!(resolve(None, Value::Int(1), 0, 0x41), Ok((Width::Byte, 1)));
        // A u32 holding a large value: whole.
        assert_eq!(resolve(None, Value::Int(512), 1024, 0x40), Ok((Width::Int, 512)));
        assert_eq!(resolve(None, Value::Int(128), 1024, 0x40), Ok((Width::Int, 128)));
        assert!(resolve(None, Value::Int(300), 0, 0x41).is_err());
        assert!(resolve(Some(Width::Byte), Value::Float(1.0), 0, 0x40).is_err());
        assert_eq!(resolve(Some(Width::Int), Value::Int(-1), 0, 0x40), Ok((Width::Int, u32::MAX)));
    }

    #[test]
    fn joaat_matches_the_titles_hash() {
        assert_eq!(joaat("adder"), 0xB779_A091);
    }

    #[test]
    fn prologues_are_copied_only_when_known() {
        assert_eq!(prologue_len(&[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0xCC]), Some(7));
        assert_eq!(prologue_len(&[0x48, 0x89, 0x5C, 0x24, 0x08, 0xCC]), Some(5));
        assert_eq!(prologue_len(&[0x41, 0x57, 0x41, 0x56, 0x56, 0xCC]), Some(5));
        assert_eq!(prologue_len(&[0x55, 0x48, 0x8B, 0xEC, 0x48, 0x81, 0xEC, 0, 1, 0, 0]), Some(11));
        // A rip-relative load can't run elsewhere.
        assert_eq!(prologue_len(&[0x48, 0x8B, 0x05, 0, 0, 0, 0]), None);
        assert_eq!(prologue_len(&[0x56, 0xE8, 0, 0, 0, 0]), None);
    }

    #[test]
    fn the_parser_description_is_found_by_the_known_names() {
        // Descriptions: hash, pad, u32 offset, type; a table of pointers to them.
        let base = 0x10_0000usize;
        let mut mem = vec![0u8; 0x200];
        let desc = |mem: &mut Vec<u8>, at: usize, hash: u32, off: u32, ty: u8| {
            mem[at..at + 4].copy_from_slice(&hash.to_le_bytes());
            mem[at + 8..at + 12].copy_from_slice(&off.to_le_bytes());
            mem[at + 12] = ty;
        };
        desc(&mut mem, 0x00, joaat("lodScale"), 0xd4, 3);
        desc(&mut mem, 0x20, joaat("bvhquality"), 0x1a0, 1);
        desc(&mut mem, 0x40, joaat("vehicleLodBias"), 0x184, 3);
        desc(&mut mem, 0x60, 0x1234_5678, 0x10, 2);
        for (k, d) in [0x00usize, 0x20, 0x40, 0x60].iter().enumerate() {
            mem[0x100 + 8 * (k + 1)..0x100 + 8 * (k + 2)].copy_from_slice(&((base + d) as u64).to_le_bytes());
        }
        let img = Image { regions: vec![(base, &mem[..])] };
        let (how, list) = members(&img);
        assert!(how.contains("joaat"), "{how}");
        let got: Vec<(&str, usize)> = list.iter().map(|m| (m.name.as_str(), m.off)).collect();
        assert_eq!(got, [("lodScale", 0xd4), ("bvhQuality", 0x1a0), ("vehicleLodBias", 0x184), ("#12345678", 0x10)]);
        assert_eq!(list[0].tail & 0xff, 3);
    }
}
