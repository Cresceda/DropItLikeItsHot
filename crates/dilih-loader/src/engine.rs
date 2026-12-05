//! Engine-level graphics settings of the title, each off unless asked for,
//! verified for `game_scarlett_master.exe` (build `1.0.2.1`, Xbox Series X|S).
//!
//! Ported conceptually from `HSgod/ps5-fpsunlocker-gta6` (`low_shadows` and
//! `low_volumetric`), with every RVA and expected byte sequence independently
//! disassembled and verified against `game_scarlett_master.exe` (`1.0.2.1`):
//!
//! - **`DILIH_LOW_SHADOWS`** (`0`/unset = stock, `1`/`1280`/`low` = 1280 px
//!   shadow atlas tier [PS5 `low_shadows=1` match], `2`/`1024`/`ultra` = 1024 px
//!   engine default fallback, `1536`/`med` = tier 0, `2048`/`high` = tier 2):
//!   Patches the central `GetShadowMapResolution(out, tier, half_flag, ...)`
//!   helper at `+0x1ce8bb0` (which indexes the `u32[4]` tier table at
//!   `+0x63deff8`: `[1536, 1280, 2048, 4096]`). All four engine callers
//!   (`+0xcc38e6` primary shadow atlas, `+0xcc39e2` secondary half-res atlas,
//!   `+0x5a40f85`, and `CSettingsManager::ApplySettings -> +0x5ad0aae` which
//!   computes `1024.0f / shadow_res` into `+0x84ddbc0`) call `+0x1ce8bb0`, so
//!   patching it once keeps both render-target sizes and shader texel scales
//!   synchronized.
//!
//! - **`DILIH_LOW_VOLUMETRIC`** (`0`/unset = stock, `1` = 128 px / 7 mips
//!   [PS5 `low_volumetric=1` match]):
//!   Patches the volumetric / reflection map setter at `+0x1c9bea0` (called
//!   from `CSettingsManager::ApplySettings` at `+0x2243605 -> +0x599c810 ->
//!   +0x1c9bea0`). Clearing its `setg al` (`0f 9f c0` -> `90 90 90`) leaves
//!   `eax = 0`, fixing the map resolution (`+0x8551628`) to `128 << 0 = 128`
//!   and mip count (`+0x855162c`) to `7 + 0 = 7` (instead of `256` / `8`).
//!
//! Each setting is off by default and compared byte for byte before
//! writing: another build of the title is left alone, said so in the log.
//! `DILIH_ENGINE_PRESET` (`engine_preset`) names a set of them at once.
//!
//! The detail switches (`DILIH_SHADOW_CASCADES` ... `DILIH_WORLD_DIST_SCALE`, [`detail_asked`])
//! are JustCity's (after upstream Darner PR #95), with its addresses and bytes; see their block.
//!
//! Measured on an RTX 3060 Laptop 6 GB with a 5400 rpm HDD: LOD 0.35, small cull
//! 2.0, shadows 1,280 px and low volumetrics took the world's draws a frame from
//! 4,003 to 3,442 and the host's preparation of a frame from 106 to 84 ms
//! (median 8.8 -> 10.5 fps). But that session's floors and walls went black
//! indoors and lamps blew out. A later one with LOD 0.35, small cull 2.5,
//! vehicle LOD bias 0.5, shadows 1,024 px and no low volumetrics drew hair,
//! floors, walls, lights and shadows correctly. Keep `DILIH_LOW_VOLUMETRIC` off
//! unless the shader side handles the smaller cubemap.

use crate::site_patch::{Change, Patched, Site};

/// Shadow map resolution override requested via `DILIH_LOW_SHADOWS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadowPreset {
    /// Tier 1 (`1280` px, `1280x5120` 4-cascade atlas): exact PS5 `low_shadows=1`.
    Low1280,
    /// Engine fallback (`1024` px, `1024x4096` 4-cascade atlas): smallest native size.
    UltraLow1024,
    /// Tier 0 (`1536` px).
    Med1536,
    /// Tier 2 (`2048` px).
    High2048,
}

impl ShadowPreset {
    pub fn parse(spec: &str) -> Option<Self> {
        match spec.trim().to_ascii_lowercase().as_str() {
            "" | "0" | "off" | "stock" => None,
            "1" | "low" | "1280" => Some(Self::Low1280),
            "2" | "ultra" | "ultralow" | "1024" => Some(Self::UltraLow1024),
            "med" | "medium" | "1536" => Some(Self::Med1536),
            "high" | "2048" => Some(Self::High2048),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Low1280 => "1280px (tier 1)",
            Self::UltraLow1024 => "1024px (ultra-low)",
            Self::Med1536 => "1536px (tier 0)",
            Self::High2048 => "2048px (tier 2)",
        }
    }
}

/// Reads `DILIH_LOW_SHADOWS` (or what `DILIH_ENGINE_PRESET` gives it). `None` if unset, `0`, or
/// unrecognized (logged).
pub fn asked_low_shadows() -> Option<ShadowPreset> {
    let spec = crate::engine_preset::var("DILIH_LOW_SHADOWS")?;
    let trimmed = spec.trim();
    if trimmed.is_empty()
        || trimmed == "0"
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("stock")
    {
        return None;
    }
    let preset = ShadowPreset::parse(trimmed);
    if preset.is_none() {
        eprintln!(
            "DILIH: DILIH_LOW_SHADOWS={spec}: expected 0 (stock), 1/1280 (low), 2/1024 (ultra-low), 1536, or 2048"
        );
    }
    preset
}

/// Reads `DILIH_LOW_VOLUMETRIC` (`1` = force 128 px / 7 mips).
pub fn asked_low_volumetric() -> bool {
    std::env::var("DILIH_LOW_VOLUMETRIC")
        .ok()
        .is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "on" | "low" | "128"
            )
        })
}

/// Parses `DILIH_LOD_SCALE` (`0.05..=1.0`, stock Series S = `0.50`, Series X = `0.75`).
pub fn parse_lod_scale(spec: &str) -> Option<f32> {
    let s = spec.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("stock") || s.eq_ignore_ascii_case("off") || s == "0"
    {
        return None;
    }
    match s.to_ascii_lowercase().as_str() {
        "low" => Some(0.25),
        "med" | "medium" => Some(0.35),
        "high" => Some(0.50),
        _ => s
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && (0.05..=1.0).contains(v)),
    }
}

/// Reads `DILIH_LOD_SCALE` (`0.05..=1.0`, `low`/`med`/`high`, or `0`/`off`/`stock`), or what
/// `DILIH_ENGINE_PRESET` gives it.
pub fn asked_lod_scale() -> Option<f32> {
    let spec = crate::engine_preset::var("DILIH_LOD_SCALE")?;
    let trimmed = spec.trim();
    if trimmed.is_empty()
        || trimmed == "0"
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("stock")
    {
        return None;
    }
    let val = parse_lod_scale(trimmed);
    if val.is_none() {
        eprintln!(
            "DILIH: DILIH_LOD_SCALE={spec}: expected 0/stock, low (0.25), med (0.35), or float 0.05..=1.0"
        );
    }
    val
}

/// Parses `DILIH_SMALL_CULL` (`0.25..=16.0`, stock = `1.0`; higher culls tiny distant objects).
pub fn parse_small_cull(spec: &str) -> Option<f32> {
    let s = spec.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("stock") || s.eq_ignore_ascii_case("off") || s == "0"
    {
        return None;
    }
    match s.to_ascii_lowercase().as_str() {
        "med" | "medium" => Some(2.0),
        "high" | "perf" => Some(3.0),
        "max" | "ultra" => Some(4.5),
        _ => s
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && (0.25..=16.0).contains(v)),
    }
}

/// Reads `DILIH_SMALL_CULL` (`0.25..=16.0`, `med`/`high`/`max`, or `0`/`off`/`stock`), or what
/// `DILIH_ENGINE_PRESET` gives it.
pub fn asked_small_cull() -> Option<f32> {
    let spec = crate::engine_preset::var("DILIH_SMALL_CULL")?;
    let trimmed = spec.trim();
    if trimmed.is_empty()
        || trimmed == "0"
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("stock")
    {
        return None;
    }
    let val = parse_small_cull(trimmed);
    if val.is_none() {
        eprintln!(
            "DILIH: DILIH_SMALL_CULL={spec}: expected 0/stock, med (2.0), high (3.0), max (4.5), or float 0.25..=16.0"
        );
    }
    val
}

/// Parses `DILIH_VEHICLE_LOD_BIAS` (`-2.0..=4.0`, stock = `0.0`).
pub fn parse_vehicle_lod_bias(spec: &str) -> Option<f32> {
    let s = spec.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("stock") || s.eq_ignore_ascii_case("off") || s == "0"
    {
        return None;
    }
    s.parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && (-2.0..=4.0).contains(v))
}

/// Reads `DILIH_VEHICLE_LOD_BIAS` (`-2.0..=4.0` or `0`/`off`/`stock`), or what
/// `DILIH_ENGINE_PRESET` gives it.
pub fn asked_vehicle_lod_bias() -> Option<f32> {
    let spec = crate::engine_preset::var("DILIH_VEHICLE_LOD_BIAS")?;
    let trimmed = spec.trim();
    if trimmed.is_empty()
        || trimmed == "0"
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("stock")
    {
        return None;
    }
    let val = parse_vehicle_lod_bias(trimmed);
    if val.is_none() {
        eprintln!("DILIH: DILIH_VEHICLE_LOD_BIAS={spec}: expected 0/stock or float -2.0..=4.0");
    }
    val
}

/// Verified image RVA of the `u32[4]` shadow map resolution table
/// `[1536, 1280, 2048, 4096]` in `game_scarlett_master.exe` `1.0.2.1`.
pub const SHADOW_TABLE_RVA: usize = 0x63deff8;

/// Verified image RVAs written by [`VOLUMETRIC_RES`]:
/// dirty flag (`+0x8554a74`), tier flag (`+0x8551640`), resolution (`+0x8551628`),
/// and mip count (`+0x855162c`).
pub const VOLUMETRIC_DIRTY_RVA: usize = 0x8554a74;
pub const VOLUMETRIC_TIER_RVA: usize = 0x8551640;
pub const VOLUMETRIC_RES_RVA: usize = 0x8551628;
pub const VOLUMETRIC_MIPS_RVA: usize = 0x855162c;

/// Verified image RVAs written by `CSettingsManager::ApplySettings` (`+0x22434a0`)
/// in `game_scarlett_master.exe` `1.0.2.1`:
/// - `LOD_SCALE_GLOBAL_RVA` (`+0xa15e200`): raw `<lodScale>` float (followed by `call +0x5edebc0`
///   which computes `clamp(lodScale, 0, 1) * 950.0 + 50.0` into `+0x6b520b0`).
/// - `SMALL_CULL_GLOBAL_RVA` (`+0x684984c`): `<smallCullThreshold>` float.
/// - `VEHICLE_LOD_BIAS_GLOBAL_RVA` (`+0x8fe0850`): `<vehicleLodBias>` float (written by `+0x5eef340`).
pub const LOD_SCALE_GLOBAL_RVA: usize = 0xa15e200;
pub const SMALL_CULL_GLOBAL_RVA: usize = 0x684984c;
pub const VEHICLE_LOD_BIAS_GLOBAL_RVA: usize = 0x8fe0850;
pub const VEHICLE_LOD_BIAS_SETTER_RVA: usize = 0x5eef340;

/// `+0x1ce8bb0`..`+0x1ce8bd3` (`game_scarlett_master.exe` `1.0.2.1`):
/// `GetShadowMapResolution(out, tier, half_flag, ...)` prologue and tier-table lookup.
pub const SHADOW_RES: Site = Site {
    at: 0x1ce8bb0,
    what: "shadow map resolution tier lookup",
    bytes: &[
        0x56, 0x57, 0x53, 0x48, 0x83, 0xec,
        0x20, // push rsi; push rdi; push rbx; sub rsp, 20h
        0xbe, 0x00, 0x04, 0x00, 0x00, // mov esi, 400h (1024 default)
        0x83, 0xfa, 0x03, // cmp edx, 3                   [+12]
        0x77, 0x0d, // ja +0xd (to +0x1ce8bce)      [+15]
        0x89, 0xd0, // mov eax, edx                 [+17]
        0x4c, 0x8d, 0x15, 0x2e, 0x64, 0x6f, 0x04, // lea r10, [+0x63deff8]        [+19]
        0x41, 0x8b, 0x34, 0x82, // mov esi, [r10+rax*4]         [+26]
        0x48, 0x8b, 0x7c, 0x24, 0x60, // mov rdi, [rsp+60h]           [+30]
    ],
};

/// `+0x1c9bea0`..`+0x1c9bece` (`game_scarlett_master.exe` `1.0.2.1`):
/// Volumetric / reflection map resolution & mip setter called from
/// `CSettingsManager::ApplySettings` (`+0x2243605 -> +0x599c810 -> +0x1c9bea0`).
pub const VOLUMETRIC_RES: Site = Site {
    at: 0x1c9bea0,
    what: "volumetric/reflection map resolution setter",
    bytes: &[
        0x31, 0xc0, // xor eax, eax
        0x85, 0xc9, // test ecx, ecx
        0xb9, 0x80, 0x00, 0x00, 0x00, // mov ecx, 80h (128)
        0xc6, 0x05, 0xc4, 0x8b, 0x8b, 0x06, 0x01, // mov byte [+0x8554a74], 1
        0x0f, 0x9f, 0xc0, // setg al                      [+16]
        0xc4, 0xe2, 0x79, 0xf7, 0xc9, // shlx ecx, ecx, eax
        0x89, 0x05, 0x82, 0x57, 0x8b, 0x06, // mov [+0x8551640], eax
        0x83, 0xc0, 0x07, // add eax, 7
        0x89, 0x0d, 0x61, 0x57, 0x8b, 0x06, // mov [+0x8551628], ecx
        0x89, 0x05, 0x5f, 0x57, 0x8b, 0x06, // mov [+0x855162c], eax
        0xc3, // ret
    ],
};

/// Replacement bytes for [`SHADOW_RES`] for `preset`.
///
/// Only bytes `12..19` (`cmp edx, 3; ja +0xd; mov eax, edx`) are changed:
/// - Table tiers replace them with `mov edx, <tier>; mov eax, edx`, keeping
///   `edx` valid for the downstream cascade/mip check (`cmp edx, 2`) at `+0x1ce8bf2`.
/// - `UltraLow1024` replaces them with `mov edx, 1; jmp +0xb` (landing on
///   `mov rdi, [rsp+60h]` at byte 30 = `+0x1ce8bce`), keeping `esi = 1024` and
///   `edx = 1`.
pub fn shadow_res_code(preset: ShadowPreset) -> Vec<u8> {
    let mut code = SHADOW_RES.bytes.to_vec();
    match preset {
        ShadowPreset::Med1536 => {
            code[12..19].copy_from_slice(&[0xba, 0x00, 0x00, 0x00, 0x00, 0x89, 0xd0]);
        }
        ShadowPreset::Low1280 => {
            code[12..19].copy_from_slice(&[0xba, 0x01, 0x00, 0x00, 0x00, 0x89, 0xd0]);
        }
        ShadowPreset::High2048 => {
            code[12..19].copy_from_slice(&[0xba, 0x02, 0x00, 0x00, 0x00, 0x89, 0xd0]);
        }
        ShadowPreset::UltraLow1024 => {
            // mov edx, 1 ; jmp +0x0b (19 + 11 = 30 -> +0x1ce8bce)
            code[12..19].copy_from_slice(&[0xba, 0x01, 0x00, 0x00, 0x00, 0xeb, 0x0b]);
        }
    }
    code
}

/// `+0x224360a`..`+0x224361a` (`game_scarlett_master.exe` `1.0.2.1`):
/// `CSettingsManager::ApplySettings` loading `<lodScale>` (`[rsi+0xd4]`),
/// writing it to `[+0xa15e200]`, and passing `xmm0` to `+0x5edebc0`
/// (`clamp(lodScale, 0, 1) * 950.0 + 50.0 -> [+0x6b520b0]`).
pub const LOD_SCALE: Site = Site {
    at: 0x224360a,
    what: "world LOD scale override",
    bytes: &[
        0xc5, 0xfa, 0x10, 0x86, 0xd4, 0x00, 0x00, 0x00, // vmovss xmm0, [rsi+0xd4]
        0xc5, 0xfa, 0x11, 0x05, 0xe6, 0xab, 0xf1, 0x07, // vmovss [+0xa15e200], xmm0
    ],
};

/// `+0x2243651`..`+0x2243661` (`game_scarlett_master.exe` `1.0.2.1`):
/// `CSettingsManager::ApplySettings` copying `<smallCullThreshold>` (`[rsi+0x10c]`)
/// into `[+0x684984c]`.
pub const SMALL_CULL: Site = Site {
    at: 0x2243651,
    what: "small-object cull threshold override",
    bytes: &[
        0xc5, 0xfa, 0x10, 0x86, 0x0c, 0x01, 0x00, 0x00, // vmovss xmm0, [rsi+0x10c]
        0xc5, 0xfa, 0x11, 0x05, 0xeb, 0x61, 0x60, 0x04, // vmovss [+0x684984c], xmm0
    ],
};

/// `+0x2243720`..`+0x224372d` (`game_scarlett_master.exe` `1.0.2.1`):
/// `CSettingsManager::ApplySettings` passing `<vehicleLodBias>` (`[rsi+0x184]`)
/// to `+0x5eef340` (`vmovss [+0x8fe0850], xmm0; ret`).
pub const VEHICLE_LOD_BIAS: Site = Site {
    at: 0x2243720,
    what: "vehicle LOD bias override",
    bytes: &[
        0xc5, 0xfa, 0x10, 0x86, 0x84, 0x01, 0x00, 0x00, // vmovss xmm0, [rsi+0x184]
        0xe8, 0x13, 0xbc, 0xca, 0x03, // call +0x5eef340
    ],
};

/// Replacement bytes for [`VOLUMETRIC_RES`]: NOPs out `setg al` (`+16..+19`)
/// so `eax` remains `0`, fixing resolution to `128` and mip count to `7`.
pub fn low_volumetric_code() -> Vec<u8> {
    let mut code = VOLUMETRIC_RES.bytes.to_vec();
    code[16..19].copy_from_slice(&[0x90, 0x90, 0x90]);
    code
}

/// Replacement bytes for [`LOD_SCALE`] (`16` bytes, self-contained):
/// `mov eax, imm32; mov [+0xa15e200], eax; vmovd xmm0, eax; nop`.
/// Updates both `[+0xa15e200]` and `xmm0` for the following `call +0x5edebc0`.
pub fn lod_scale_code(scale: f32) -> Vec<u8> {
    let disp = (LOD_SCALE_GLOBAL_RVA as i64 - (LOD_SCALE.at + 5 + 6) as i64) as i32;
    let mut code = Vec::with_capacity(16);
    code.push(0xb8); // mov eax, imm32
    code.extend_from_slice(&scale.to_bits().to_le_bytes());
    code.extend_from_slice(&[0x89, 0x05]); // mov dword ptr [rip+disp], eax
    code.extend_from_slice(&disp.to_le_bytes());
    code.extend_from_slice(&[0xc5, 0xf9, 0x6e, 0xc0]); // vmovd xmm0, eax
    code.push(0x90); // nop
    code
}

/// Replacement bytes for [`SMALL_CULL`] (`16` bytes, self-contained):
/// `mov dword ptr [+0x684984c], imm32; 6x nop`.
pub fn small_cull_code(threshold: f32) -> Vec<u8> {
    let disp = (SMALL_CULL_GLOBAL_RVA as i64 - (SMALL_CULL.at + 10) as i64) as i32;
    let mut code = Vec::with_capacity(16);
    code.extend_from_slice(&[0xc7, 0x05]); // mov dword ptr [rip+disp], imm32
    code.extend_from_slice(&disp.to_le_bytes());
    code.extend_from_slice(&threshold.to_bits().to_le_bytes());
    code.extend_from_slice(&[0x90; 6]);
    code
}

/// Replacement bytes for [`VEHICLE_LOD_BIAS`] (`13` bytes, self-contained):
/// `mov dword ptr [+0x8fe0850], imm32; 3x nop`.
pub fn vehicle_lod_bias_code(bias: f32) -> Vec<u8> {
    let disp = (VEHICLE_LOD_BIAS_GLOBAL_RVA as i64 - (VEHICLE_LOD_BIAS.at + 10) as i64) as i32;
    let mut code = Vec::with_capacity(13);
    code.extend_from_slice(&[0xc7, 0x05]); // mov dword ptr [rip+disp], imm32
    code.extend_from_slice(&disp.to_le_bytes());
    code.extend_from_slice(&bias.to_bits().to_le_bytes());
    code.extend_from_slice(&[0x90; 3]);
    code
}

/// Applies all asked RAGE 9 engine-level settings patches transactionally,
/// logging each result.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its
/// code yet.
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize) {
    // `DILIH_ENGINE_PRESET`: the set it names, each setting then patched and said below.
    if let Some(preset) = crate::engine_preset::asked() {
        println!("engine         {}", crate::engine_preset::line(preset, |name| std::env::var(name).ok()));
    }
    if let Some(preset) = asked_low_shadows() {
        let changes = [Change {
            site: &SHADOW_RES,
            code: shadow_res_code(preset),
        }];
        // SAFETY: the caller's promise.
        let done = unsafe { crate::site_patch::apply_set(base, size, &changes) };
        let offset = format!("{:#x}", SHADOW_RES.at);
        match done {
            Patched::Done => {
                tracing::info!(site = %offset, preset = preset.label(), "engine: low shadows patched")
            }
            Patched::Differs => {
                tracing::warn!(site = %offset, "engine: low shadows not patched (bytes differ; another build?)")
            }
            Patched::Failed(why) => {
                tracing::warn!(site = %offset, why, "engine: low shadows not patched")
            }
        }
        println!(
            "engine         {} ({}) at title+{offset}: {done:?}",
            SHADOW_RES.what,
            preset.label()
        );
    }

    if asked_low_volumetric() {
        let changes = [Change {
            site: &VOLUMETRIC_RES,
            code: low_volumetric_code(),
        }];
        // SAFETY: the caller's promise.
        let done = unsafe { crate::site_patch::apply_set(base, size, &changes) };
        let offset = format!("{:#x}", VOLUMETRIC_RES.at);
        match done {
            Patched::Done => {
                tracing::info!(site = %offset, "engine: low volumetric patched (128px / 7 mips)")
            }
            Patched::Differs => {
                tracing::warn!(site = %offset, "engine: low volumetric not patched (bytes differ; another build?)")
            }
            Patched::Failed(why) => {
                tracing::warn!(site = %offset, why, "engine: low volumetric not patched")
            }
        }
        println!(
            "engine         {} (128px / 7 mips) at title+{offset}: {done:?}",
            VOLUMETRIC_RES.what
        );
    }

    if let Some(scale) = asked_lod_scale() {
        let changes = [Change {
            site: &LOD_SCALE,
            code: lod_scale_code(scale),
        }];
        // SAFETY: the caller's promise.
        let done = unsafe { crate::site_patch::apply_set(base, size, &changes) };
        let offset = format!("{:#x}", LOD_SCALE.at);
        let dist_m = scale.clamp(0.0, 1.0) * 950.0 + 50.0;
        match done {
            Patched::Done => {
                tracing::info!(site = %offset, scale, dist_m, "engine: world LOD scale patched")
            }
            Patched::Differs => {
                tracing::warn!(site = %offset, "engine: LOD scale not patched (bytes differ; another build?)")
            }
            Patched::Failed(why) => {
                tracing::warn!(site = %offset, why, "engine: LOD scale not patched")
            }
        }
        println!(
            "engine         {} ({scale:.2} -> {dist_m:.0}m) at title+{offset}: {done:?}",
            LOD_SCALE.what
        );
    }

    if let Some(threshold) = asked_small_cull() {
        let changes = [Change {
            site: &SMALL_CULL,
            code: small_cull_code(threshold),
        }];
        // SAFETY: the caller's promise.
        let done = unsafe { crate::site_patch::apply_set(base, size, &changes) };
        let offset = format!("{:#x}", SMALL_CULL.at);
        match done {
            Patched::Done => {
                tracing::info!(site = %offset, threshold, "engine: small-object cull threshold patched")
            }
            Patched::Differs => {
                tracing::warn!(site = %offset, "engine: small-object cull not patched (bytes differ; another build?)")
            }
            Patched::Failed(why) => {
                tracing::warn!(site = %offset, why, "engine: small-object cull not patched")
            }
        }
        println!(
            "engine         {} ({threshold:.2}) at title+{offset}: {done:?}",
            SMALL_CULL.what
        );
    }

    if let Some(bias) = asked_vehicle_lod_bias() {
        let changes = [Change {
            site: &VEHICLE_LOD_BIAS,
            code: vehicle_lod_bias_code(bias),
        }];
        // SAFETY: the caller's promise.
        let done = unsafe { crate::site_patch::apply_set(base, size, &changes) };
        let offset = format!("{:#x}", VEHICLE_LOD_BIAS.at);
        match done {
            Patched::Done => {
                tracing::info!(site = %offset, bias, "engine: vehicle LOD bias patched")
            }
            Patched::Differs => {
                tracing::warn!(site = %offset, "engine: vehicle LOD bias not patched (bytes differ; another build?)")
            }
            Patched::Failed(why) => {
                tracing::warn!(site = %offset, why, "engine: vehicle LOD bias not patched")
            }
        }
        println!(
            "engine         {} ({bias:.2}) at title+{offset}: {done:?}",
            VEHICLE_LOD_BIAS.what
        );
    }

    // SAFETY: the caller's promise.
    unsafe { apply_detail(base, size) };
}

// ---------------------------------------------------------------------------
// The title's detail switches from JustCity (`crates/darner-loader/src/detail.rs`, from upstream
// Darner PR #95, JustCity commit 22f660d): places in `CSettingsManager::ApplySettings` and the
// code it calls that pass one of the title's settings on, made to pass a fixed value instead.
// Every address and byte pattern below is JustCity's, for `game_scarlett_master.exe` 1.0.2.1;
// each group is compared byte for byte before any of it is written ([`apply_set`]), and left
// alone, said so in the log, if the bytes differ. Each is off unless its switch is given.
// JustCity plays with SHADOW_CASCADES=2, GRASS_SHADOWS=0, SHADOW_EXTRAS=0, TREE_TESS=0,
// TREE_QUALITY=0, FOLIAGE_TIER=0, TESS_LOW=1 (the README's "CPU saver"); none is ours by default.
// ---------------------------------------------------------------------------

/// `+0x5705b63`: `mov dword [+0x84dce38], 4`, the active shadow cascade count (JustCity).
pub const SHADOW_CASCADE_COUNT: Site = Site {
    at: 0x5705b63,
    what: "shadow cascade count",
    bytes: &[0xc7, 0x05, 0xcb, 0x72, 0xdd, 0x02, 0x04, 0x00, 0x00, 0x00],
};

/// `+0x5ad09fd`: `vmovss xmm0, [rsi+0x1c4]`, the extended shadow distance (JustCity).
pub const SHADOW_DIST_EXT: Site = Site {
    at: 0x5ad09fd,
    what: "extended shadow distance",
    bytes: &[0xc5, 0xfa, 0x10, 0x86, 0xc4, 0x01, 0x00, 0x00],
};

/// `+0x5ad0a66`: `vmovss xmm0, [rsi+0xbc]`, the 4-cascade shadow distance scale (JustCity).
pub const SHADOW_DIST_CASCADES: Site = Site {
    at: 0x5ad0a66,
    what: "4-cascade shadow distance",
    bytes: &[0xc5, 0xfa, 0x10, 0x86, 0xbc, 0x00, 0x00, 0x00],
};

/// `+0x22436f4`: `mov ecx, [rsi+0x154]` (`shadowGrassShadows`) ; `call +0x58cb810` (JustCity).
pub const SHADOW_GRASS_CALL: Site = Site {
    at: 0x22436f4,
    what: "grass shadows quality",
    bytes: &[0x8b, 0x8e, 0x54, 0x01, 0x00, 0x00, 0xe8, 0x11, 0x81, 0x68, 0x03],
};

/// `+0x5ad0a73`: `mov cl, [rsi+0x150]` (`shadowAlphaTintedShadows`) ; call ; store ;
/// `xor r9d, r9d` ; `mov al, [rsi+0x159]` (`shadowParticleShadows`) ; store (JustCity).
pub const SHADOW_ALPHA_PARTICLE: Site = Site {
    at: 0x5ad0a73,
    what: "alpha-tinted and particle shadows",
    bytes: &[
        0x8a, 0x8e, 0x50, 0x01, 0x00, 0x00, 0xe8, 0xf2, 0x4e, 0x53, 0xfa, 0x88, 0x05, 0xa1, 0xc3, 0xa0, 0x02, 0x45, 0x31,
        0xc9, 0x8a, 0x86, 0x59, 0x01, 0x00, 0x00, 0x88, 0x05, 0xa1, 0xc3, 0xa0, 0x02,
    ],
};

/// `+0x22436c7`: `mov ecx, [rsi+0x194]` (`volumetricsRaymarchQuality`) ; `vzeroupper` ; call (JustCity).
pub const VOL_RAYMARCH_CALL: Site = Site {
    at: 0x22436c7,
    what: "volumetrics raymarch quality",
    bytes: &[0x8b, 0x8e, 0x94, 0x01, 0x00, 0x00, 0xc5, 0xf8, 0x77, 0xe8, 0xcb, 0x44, 0xc9, 0x03],
};

/// `+0x22436d5`: `mov ecx, [rsi+0x190]` (`volumetricsLightingQuality`) ; call (JustCity).
pub const VOL_LIGHT_CALL: Site = Site {
    at: 0x22436d5,
    what: "volumetrics lighting quality",
    bytes: &[0x8b, 0x8e, 0x90, 0x01, 0x00, 0x00, 0xe8, 0xd0, 0x44, 0xc9, 0x03],
};

/// `+0x22436e9`: `mov cl, [rsi+0x17c]` (`treeTessellationEnabled`) ; call (JustCity).
pub const TREE_TESS_CALL: Site = Site {
    at: 0x22436e9,
    what: "tree tessellation",
    bytes: &[0x8a, 0x8e, 0x7c, 0x01, 0x00, 0x00, 0xe8, 0x8c, 0x82, 0xc7, 0x03],
};

/// `+0x22436ff`: `mov ecx, [rsi+0x178]` (`treeQuality`, first use) ; call (JustCity).
pub const TREE_QUAL_1_CALL: Site = Site {
    at: 0x22436ff,
    what: "tree quality (primary)",
    bytes: &[0x8b, 0x8e, 0x78, 0x01, 0x00, 0x00, 0xe8, 0x66, 0x41, 0xc7, 0x03],
};

/// `+0x2243715`: `mov ecx, [rsi+0x178]` (`treeQuality`, second use) ; call (JustCity).
pub const TREE_QUAL_2_CALL: Site = Site {
    at: 0x2243715,
    what: "tree quality (secondary)",
    bytes: &[0x8b, 0x8e, 0x78, 0x01, 0x00, 0x00, 0xe8, 0x70, 0x82, 0xc7, 0x03],
};

/// `+0x224370a`: `mov ecx, [rsi+0x180]` (foliage distance tier) ; call (JustCity).
pub const FOLIAGE_LOD_TIER: Site = Site {
    at: 0x224370a,
    what: "foliage distance tier",
    bytes: &[0x8b, 0x8e, 0x80, 0x01, 0x00, 0x00, 0xe8, 0xbb, 0x41, 0xc7, 0x03],
};

/// `+0x2243738`: `mov ecx, [rsi+0x80]` (`tessellation`) ; `mov edx, [rsi+0xb8]`
/// (`deepsurfaceQuality`) ; call (JustCity).
pub const TESS_DEEPSURF_CALL: Site = Site {
    at: 0x2243738,
    what: "tessellation and deep surface quality",
    bytes: &[0x8b, 0x8e, 0x80, 0x00, 0x00, 0x00, 0x8b, 0x96, 0xb8, 0x00, 0x00, 0x00, 0xe8, 0xb7, 0x42, 0x3c, 0x00],
};

/// `+0x2243767`: `mov ecx, [rsi+0x60]` ; `mov edx, [rsi+0xd0]` ; `call +0x59d8fc0`, a subsystem
/// iteration-count tier (JustCity).
pub const SUBSYSTEM_ITER_TIER: Site = Site {
    at: 0x2243767,
    what: "subsystem iteration-count tier",
    bytes: &[0x8b, 0x4e, 0x60, 0x8b, 0x96, 0xd0, 0x00, 0x00, 0x00, 0xe8, 0x4b, 0x58, 0x79, 0x03],
};

/// The `f32[3]` world LOD0/1/2 distance table [`WORLD_LOD_DIST_SCALE`] reads (JustCity).
pub const WORLD_LOD_TABLE_RVA: usize = 0x7453e24;

/// `+0x4fd06cb`: each of the three world LOD distances squared and times `xmm0`, stored to
/// `[rax]`, `[rax+4]`, `[rax+8]` (`rax = [rdi]`) (JustCity).
pub const WORLD_LOD_DIST_SCALE: Site = Site {
    at: 0x4fd06cb,
    what: "world LOD distance scale",
    bytes: &[
        0xc5, 0xfa, 0x10, 0x0d, 0x51, 0x37, 0x48, 0x02, 0x48, 0x8b, 0x07, 0xc5, 0xf2, 0x59, 0xc9, 0xc5, 0xf2, 0x59, 0xc8,
        0xc5, 0xfa, 0x11, 0x08, 0xc5, 0xfa, 0x10, 0x0d, 0x3e, 0x37, 0x48, 0x02, 0xc5, 0xf2, 0x59, 0xc9, 0xc5, 0xf2, 0x59,
        0xc8, 0xc5, 0xfa, 0x11, 0x48, 0x04, 0xc5, 0xfa, 0x10, 0x0d, 0x2d, 0x37, 0x48, 0x02, 0xc5, 0xf2, 0x59, 0xc9, 0xc5,
        0xf2, 0x59, 0xc0, 0xc5, 0xfa, 0x11, 0x40, 0x08,
    ],
};

/// Every detail site, for the overlap and golden checks.
pub const DETAIL_SITES: [&Site; 14] = [
    &SHADOW_CASCADE_COUNT,
    &SHADOW_DIST_EXT,
    &SHADOW_DIST_CASCADES,
    &SHADOW_GRASS_CALL,
    &SHADOW_ALPHA_PARTICLE,
    &VOL_RAYMARCH_CALL,
    &VOL_LIGHT_CALL,
    &TREE_TESS_CALL,
    &TREE_QUAL_1_CALL,
    &TREE_QUAL_2_CALL,
    &FOLIAGE_LOD_TIER,
    &TESS_DEEPSURF_CALL,
    &SUBSYSTEM_ITER_TIER,
    &WORLD_LOD_DIST_SCALE,
];

/// The detail switches, in the order they are applied and said.
pub const DETAIL_SWITCHES: [&str; 11] = [
    "DILIH_SHADOW_CASCADES",
    "DILIH_SHADOW_DIST",
    "DILIH_GRASS_SHADOWS",
    "DILIH_SHADOW_EXTRAS",
    "DILIH_VOLUMETRIC_QUALITY",
    "DILIH_TREE_TESS",
    "DILIH_TREE_QUALITY",
    "DILIH_FOLIAGE_TIER",
    "DILIH_TESS_LOW",
    "DILIH_ITER_TIER",
    "DILIH_WORLD_DIST_SCALE",
];

/// `site`'s bytes with its first instruction, `mov ecx, [rsi+d32]` (6 bytes), made
/// `mov ecx, tier ; nop`.
fn ecx_imm(site: &Site, tier: u32) -> Vec<u8> {
    let mut c = site.bytes.to_vec();
    c[0] = 0xb9;
    c[1..5].copy_from_slice(&tier.to_le_bytes());
    c[5] = 0x90;
    c
}

/// `site`'s bytes with the 6-byte byte load at `at` made `mov <reg8>, 0` (`op`: `0xb1` cl,
/// `0xb0` al) and 4 nops.
fn byte_zero(mut c: Vec<u8>, at: usize, op: u8) -> Vec<u8> {
    c[at..at + 6].copy_from_slice(&[op, 0x00, 0x90, 0x90, 0x90, 0x90]);
    c
}

/// A quality tier `0..=3` (`low`/`med`/`high`/`ultra`).
fn tier_of(spec: &str) -> Option<u32> {
    match spec.trim().to_ascii_lowercase().as_str() {
        "0" | "low" => Some(0),
        "1" | "med" => Some(1),
        "2" | "high" => Some(2),
        "3" | "ultra" => Some(3),
        _ => None,
    }
}

fn is_one_of(spec: &str, words: &[&str]) -> bool {
    words.contains(&spec.trim().to_ascii_lowercase().as_str())
}

/// [`WORLD_LOD_DIST_SCALE`]'s code for `scale` (JustCity's): `scale²` times `xmm0` broadcast,
/// the table's three distances squared at once (`vmulps`), stored as before; nops to the end.
pub fn world_dist_scale_code(scale: f32) -> Vec<u8> {
    let s = WORLD_LOD_DIST_SCALE;
    // `vmovups xmm1, [rip+d]` starts at byte 18 and ends at 26.
    let table_disp = (WORLD_LOD_TABLE_RVA as i64 - (s.at + 26) as i64) as i32;
    let mut c = vec![0xb8]; // mov eax, scale²
    c.extend_from_slice(&(scale * scale).to_bits().to_le_bytes());
    c.extend_from_slice(&[0xc5, 0xf9, 0x6e, 0xc8]); // vmovd xmm1, eax
    c.extend_from_slice(&[0xc5, 0xfa, 0x59, 0xc1]); // vmulss xmm0, xmm0, xmm1
    c.extend_from_slice(&[0xc5, 0xf8, 0xc6, 0xc0, 0x00]); // vshufps xmm0, xmm0, xmm0, 0
    c.extend_from_slice(&[0xc5, 0xf8, 0x10, 0x0d]); // vmovups xmm1, [table]
    c.extend_from_slice(&table_disp.to_le_bytes());
    c.extend_from_slice(&[0xc5, 0xf0, 0x59, 0xc9]); // vmulps xmm1, xmm1, xmm1
    c.extend_from_slice(&[0xc5, 0xf0, 0x59, 0xc8]); // vmulps xmm1, xmm1, xmm0
    c.extend_from_slice(&[0x48, 0x8b, 0x07]); // mov rax, [rdi]
    c.extend_from_slice(&[0xc5, 0xf8, 0x13, 0x08]); // vmovlps [rax], xmm1
    c.extend_from_slice(&[0xc4, 0xe3, 0x79, 0x17, 0x48, 0x08, 0x02]); // vextractps [rax+8], xmm1, 2
    c.resize(s.bytes.len(), 0x90);
    c
}

/// What one detail switch asks: its name, the value said, and its changes (one group, all or none).
pub struct DetailAsk {
    pub switch: &'static str,
    pub value: String,
    pub changes: Vec<Change>,
}

/// The detail switches given (`get` reads one; unset or not understood: the title's own,
/// a value not understood said on standard error).
pub fn detail_asked(get: impl Fn(&str) -> Option<String>) -> Vec<DetailAsk> {
    let mut out = Vec::new();
    for switch in DETAIL_SWITCHES {
        let Some(spec) = get(switch).filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let one = |site: &'static Site, code: Vec<u8>| vec![Change { site, code }];
        let asked: Option<(String, Vec<Change>)> = match switch {
            // 1 to 3 (the title's own 4).
            "DILIH_SHADOW_CASCADES" => spec.trim().parse::<u32>().ok().filter(|c| (1..=3).contains(c)).map(|n| {
                let mut c = SHADOW_CASCADE_COUNT.bytes.to_vec();
                c[6..10].copy_from_slice(&n.to_le_bytes());
                (n.to_string(), one(&SHADOW_CASCADE_COUNT, c))
            }),
            // min / low / 0 / off (JustCity's words): both distances read as 0 (`vxorps xmm0` ; nops).
            "DILIH_SHADOW_DIST" => is_one_of(&spec, &["0", "low", "min", "off"]).then(|| {
                let zero = vec![0xc5, 0xf8, 0x57, 0xc0, 0x90, 0x90, 0x90, 0x90];
                let changes = vec![
                    Change { site: &SHADOW_DIST_EXT, code: zero.clone() },
                    Change { site: &SHADOW_DIST_CASCADES, code: zero },
                ];
                ("min".to_owned(), changes)
            }),
            "DILIH_GRASS_SHADOWS" => is_one_of(&spec, &["0", "off", "low", "false"])
                .then(|| ("off".to_owned(), one(&SHADOW_GRASS_CALL, ecx_imm(&SHADOW_GRASS_CALL, 0)))),
            "DILIH_SHADOW_EXTRAS" => is_one_of(&spec, &["0", "off", "false"]).then(|| {
                let c = byte_zero(byte_zero(SHADOW_ALPHA_PARTICLE.bytes.to_vec(), 0, 0xb1), 20, 0xb0);
                ("off".to_owned(), one(&SHADOW_ALPHA_PARTICLE, c))
            }),
            "DILIH_VOLUMETRIC_QUALITY" => tier_of(&spec).map(|t| {
                let changes = vec![
                    Change { site: &VOL_RAYMARCH_CALL, code: ecx_imm(&VOL_RAYMARCH_CALL, t) },
                    Change { site: &VOL_LIGHT_CALL, code: ecx_imm(&VOL_LIGHT_CALL, t) },
                ];
                (t.to_string(), changes)
            }),
            "DILIH_TREE_TESS" => is_one_of(&spec, &["0", "off", "false"])
                .then(|| ("off".to_owned(), one(&TREE_TESS_CALL, byte_zero(TREE_TESS_CALL.bytes.to_vec(), 0, 0xb1)))),
            "DILIH_TREE_QUALITY" => tier_of(&spec).map(|t| {
                let changes = vec![
                    Change { site: &TREE_QUAL_1_CALL, code: ecx_imm(&TREE_QUAL_1_CALL, t) },
                    Change { site: &TREE_QUAL_2_CALL, code: ecx_imm(&TREE_QUAL_2_CALL, t) },
                ];
                (t.to_string(), changes)
            }),
            "DILIH_FOLIAGE_TIER" => is_one_of(&spec, &["0", "low", "off"])
                .then(|| ("0".to_owned(), one(&FOLIAGE_LOD_TIER, ecx_imm(&FOLIAGE_LOD_TIER, 0)))),
            // Both arguments 0: `mov ecx, 0 ; nop ; mov edx, 0 ; nop`.
            "DILIH_TESS_LOW" => is_one_of(&spec, &["1", "on", "low", "true"]).then(|| {
                let mut c = TESS_DEEPSURF_CALL.bytes.to_vec();
                c[0..12].copy_from_slice(&[0xb9, 0, 0, 0, 0, 0x90, 0xba, 0, 0, 0, 0, 0x90]);
                ("low".to_owned(), one(&TESS_DEEPSURF_CALL, c))
            }),
            // `xor ecx, ecx ; xor edx, edx` ; nops.
            "DILIH_ITER_TIER" => is_one_of(&spec, &["0", "low", "off"]).then(|| {
                let mut c = SUBSYSTEM_ITER_TIER.bytes.to_vec();
                c[0..9].copy_from_slice(&[0x31, 0xc9, 0x31, 0xd2, 0x90, 0x90, 0x90, 0x90, 0x90]);
                ("0".to_owned(), one(&SUBSYSTEM_ITER_TIER, c))
            }),
            // 0.05 to under 1 (1: the title's own).
            "DILIH_WORLD_DIST_SCALE" => spec
                .trim()
                .parse::<f32>()
                .ok()
                .filter(|s| s.is_finite() && (0.05..1.0).contains(s))
                .map(|s| (format!("{s:.2}"), one(&WORLD_LOD_DIST_SCALE, world_dist_scale_code(s)))),
            _ => None,
        };
        match asked {
            Some((value, changes)) => out.push(DetailAsk { switch, value, changes }),
            None => eprintln!("DILIH: {switch}={spec}: not a value it takes; the title's own kept"),
        }
    }
    out
}

/// Applies the detail switches given, a line each in the log and on standard output.
///
/// # Safety
/// As [`apply_asked`].
#[cfg(windows)]
unsafe fn apply_detail(base: usize, size: usize) {
    for ask in detail_asked(|name| std::env::var(name).ok()) {
        // SAFETY: the caller's promise.
        let done = unsafe { crate::site_patch::apply_set(base, size, &ask.changes) };
        let sites: Vec<String> = ask.changes.iter().map(|c| format!("{:#x}", c.site.at)).collect();
        let (switch, value, sites) = (ask.switch, ask.value.as_str(), sites.join("+"));
        match done {
            Patched::Done => tracing::info!(switch, value, sites, "engine: detail patched"),
            Patched::Differs => {
                tracing::warn!(switch, sites, "engine: detail not patched (bytes differ; another build?)")
            }
            Patched::Failed(why) => tracing::warn!(switch, sites, why, "engine: detail not patched"),
        }
        println!("engine         {switch}={value} at title+{sites}: {done:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rip_target(site: &Site, disp_end: usize) -> usize {
        let disp = i32::from_le_bytes(site.bytes[disp_end - 4..disp_end].try_into().unwrap());
        ((site.at + disp_end) as i64 + i64::from(disp)) as usize
    }

    #[test]
    fn parse_shadow_presets() {
        assert_eq!(ShadowPreset::parse("0"), None);
        assert_eq!(ShadowPreset::parse("off"), None);
        assert_eq!(ShadowPreset::parse("1"), Some(ShadowPreset::Low1280));
        assert_eq!(ShadowPreset::parse("1280"), Some(ShadowPreset::Low1280));
        assert_eq!(ShadowPreset::parse("2"), Some(ShadowPreset::UltraLow1024));
        assert_eq!(
            ShadowPreset::parse("1024"),
            Some(ShadowPreset::UltraLow1024)
        );
        assert_eq!(ShadowPreset::parse("1536"), Some(ShadowPreset::Med1536));
        assert_eq!(ShadowPreset::parse("2048"), Some(ShadowPreset::High2048));
        assert_eq!(ShadowPreset::parse("bogus"), None);
    }

    #[test]
    fn shadow_site_geometry_and_replacements() {
        assert_eq!(SHADOW_RES.bytes.len(), 35);
        // `ja +0x0d` at 15..17 lands at byte 30 (`mov rdi, [rsp+60h]`).
        assert_eq!(SHADOW_RES.bytes[15], 0x77);
        assert_eq!(17 + usize::from(SHADOW_RES.bytes[16]), 30);
        // `lea r10, [rip+disp]` at 19..26 points to SHADOW_TABLE_RVA.
        assert_eq!(&SHADOW_RES.bytes[19..22], &[0x4c, 0x8d, 0x15]);
        assert_eq!(rip_target(&SHADOW_RES, 26), SHADOW_TABLE_RVA);
        assert_eq!(&SHADOW_RES.bytes[30..35], &[0x48, 0x8b, 0x7c, 0x24, 0x60]);

        let low = shadow_res_code(ShadowPreset::Low1280);
        assert_eq!(low.len(), SHADOW_RES.bytes.len());
        assert_eq!(&low[..12], &SHADOW_RES.bytes[..12]);
        assert_eq!(&low[12..19], &[0xba, 0x01, 0x00, 0x00, 0x00, 0x89, 0xd0]);
        assert_eq!(&low[19..], &SHADOW_RES.bytes[19..]);

        let ultra = shadow_res_code(ShadowPreset::UltraLow1024);
        assert_eq!(ultra.len(), SHADOW_RES.bytes.len());
        assert_eq!(ultra[17], 0xeb);
        assert_eq!(
            19 + usize::from(ultra[18]),
            30,
            "short jmp lands on mov rdi, [rsp+60h]"
        );
        assert_eq!(&ultra[19..], &SHADOW_RES.bytes[19..]);
    }

    #[test]
    fn volumetric_site_geometry_and_replacement() {
        assert_eq!(VOLUMETRIC_RES.bytes.len(), 46);
        // `mov byte [rip+disp], 1` ends at byte 16, disp is 11..15, next rip is 16.
        let dirty_disp = i32::from_le_bytes(VOLUMETRIC_RES.bytes[11..15].try_into().unwrap());
        assert_eq!(
            (VOLUMETRIC_RES.at + 16) as i64 + i64::from(dirty_disp),
            VOLUMETRIC_DIRTY_RVA as i64
        );
        assert_eq!(&VOLUMETRIC_RES.bytes[16..19], &[0x0f, 0x9f, 0xc0]);
        assert_eq!(rip_target(&VOLUMETRIC_RES, 30), VOLUMETRIC_TIER_RVA);
        assert_eq!(rip_target(&VOLUMETRIC_RES, 39), VOLUMETRIC_RES_RVA);
        assert_eq!(rip_target(&VOLUMETRIC_RES, 45), VOLUMETRIC_MIPS_RVA);
        assert_eq!(VOLUMETRIC_RES.bytes[45], 0xc3);

        let patched = low_volumetric_code();
        assert_eq!(patched.len(), VOLUMETRIC_RES.bytes.len());
        assert_eq!(&patched[..16], &VOLUMETRIC_RES.bytes[..16]);
        assert_eq!(&patched[16..19], &[0x90, 0x90, 0x90]);
        assert_eq!(&patched[19..], &VOLUMETRIC_RES.bytes[19..]);
    }

    #[test]
    fn stage14_lod_small_cull_and_vehicle_lod_sites() {
        assert_eq!(parse_lod_scale("0"), None);
        assert_eq!(parse_lod_scale("low"), Some(0.25));
        assert_eq!(parse_lod_scale("0.35"), Some(0.35));
        assert_eq!(parse_small_cull("stock"), None);
        assert_eq!(parse_small_cull("high"), Some(3.0));
        assert_eq!(parse_small_cull("2.5"), Some(2.5));
        assert_eq!(parse_vehicle_lod_bias("0"), None);
        assert_eq!(parse_vehicle_lod_bias("0.5"), Some(0.5));

        assert_eq!(LOD_SCALE.bytes.len(), 16);
        assert_eq!(rip_target(&LOD_SCALE, 16), LOD_SCALE_GLOBAL_RVA);
        let lod = lod_scale_code(0.35);
        assert_eq!(lod.len(), 16);
        assert_eq!(lod[0], 0xb8);
        assert_eq!(
            f32::from_bits(u32::from_le_bytes(lod[1..5].try_into().unwrap())),
            0.35
        );
        let lod_disp = i32::from_le_bytes(lod[7..11].try_into().unwrap());
        assert_eq!(
            (LOD_SCALE.at + 11) as i64 + i64::from(lod_disp),
            LOD_SCALE_GLOBAL_RVA as i64
        );

        assert_eq!(SMALL_CULL.bytes.len(), 16);
        assert_eq!(rip_target(&SMALL_CULL, 16), SMALL_CULL_GLOBAL_RVA);
        let sc = small_cull_code(2.5);
        assert_eq!(sc.len(), 16);
        let sc_disp = i32::from_le_bytes(sc[2..6].try_into().unwrap());
        assert_eq!(
            (SMALL_CULL.at + 10) as i64 + i64::from(sc_disp),
            SMALL_CULL_GLOBAL_RVA as i64
        );
        assert_eq!(
            f32::from_bits(u32::from_le_bytes(sc[6..10].try_into().unwrap())),
            2.5
        );

        assert_eq!(VEHICLE_LOD_BIAS.bytes.len(), 13);
        assert_eq!(
            rip_target(&VEHICLE_LOD_BIAS, 13),
            VEHICLE_LOD_BIAS_SETTER_RVA
        );
        let vb = vehicle_lod_bias_code(0.5);
        assert_eq!(vb.len(), 13);
        let vb_disp = i32::from_le_bytes(vb[2..6].try_into().unwrap());
        assert_eq!(
            (VEHICLE_LOD_BIAS.at + 10) as i64 + i64::from(vb_disp),
            VEHICLE_LOD_BIAS_GLOBAL_RVA as i64
        );
        assert_eq!(
            f32::from_bits(u32::from_le_bytes(vb[6..10].try_into().unwrap())),
            0.5
        );
    }

    fn detail_of(pairs: &[(&str, &str)]) -> Vec<DetailAsk> {
        let pairs: Vec<(String, String)> = pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        detail_asked(move |name| pairs.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()))
    }

    #[test]
    fn detail_sites_do_not_overlap_each_other_or_the_older_ones() {
        let mut all: Vec<&Site> = DETAIL_SITES.to_vec();
        all.extend([&SHADOW_RES, &VOLUMETRIC_RES, &LOD_SCALE, &SMALL_CULL, &VEHICLE_LOD_BIAS]);
        all.sort_by_key(|s| s.at);
        for pair in all.windows(2) {
            assert!(pair[0].at + pair[0].bytes.len() <= pair[1].at, "{} runs into {}", pair[0].what, pair[1].what);
        }
        // The cascade count's store goes where JustCity says (`dword_1484DCE38`).
        let disp = i32::from_le_bytes(SHADOW_CASCADE_COUNT.bytes[2..6].try_into().unwrap());
        assert_eq!((SHADOW_CASCADE_COUNT.at + 10) as i64 + i64::from(disp), 0x84dce38);
        // The distance table JustCity's code loads is the one the original's first load reads.
        assert_eq!(rip_target(&WORLD_LOD_DIST_SCALE, 8), WORLD_LOD_TABLE_RVA);
    }

    #[test]
    fn detail_switches_are_off_unless_given_and_refuse_values_they_do_not_take() {
        assert!(detail_of(&[]).is_empty());
        assert!(detail_of(&[("DILIH_SHADOW_CASCADES", "4"), ("DILIH_TESS_LOW", "0"), ("DILIH_GRASS_SHADOWS", "1")]).is_empty());
        assert!(detail_of(&[("DILIH_WORLD_DIST_SCALE", "1.0"), ("DILIH_WORLD_DIST_SCALE", "nan")]).is_empty());
        assert!(detail_of(&[("DILIH_TREE_QUALITY", ""), ("DILIH_VOLUMETRIC_QUALITY", "4")]).is_empty());
        // JustCity's "CPU saver" set, every one taken.
        let saver = detail_of(&[
            ("DILIH_SHADOW_CASCADES", "2"),
            ("DILIH_GRASS_SHADOWS", "0"),
            ("DILIH_SHADOW_EXTRAS", "0"),
            ("DILIH_TREE_TESS", "0"),
            ("DILIH_TREE_QUALITY", "0"),
            ("DILIH_FOLIAGE_TIER", "0"),
            ("DILIH_TESS_LOW", "1"),
        ]);
        assert_eq!(saver.len(), 7);
        let all = detail_of(&DETAIL_SWITCHES.map(|s| {
            (s, match s {
                "DILIH_WORLD_DIST_SCALE" => "0.7",
                "DILIH_TESS_LOW" => "1",
                "DILIH_SHADOW_DIST" => "min",
                "DILIH_SHADOW_CASCADES" => "2",
                _ => "0",
            })
        }));
        assert_eq!(all.len(), DETAIL_SWITCHES.len());
        // Every site is written by exactly one switch, every code fits its site.
        let mut seen: Vec<usize> = all.iter().flat_map(|a| a.changes.iter().map(|c| c.site.at)).collect();
        seen.sort_unstable();
        let mut sites: Vec<usize> = DETAIL_SITES.iter().map(|s| s.at).collect();
        sites.sort_unstable();
        assert_eq!(seen, sites);
        for c in all.iter().flat_map(|a| &a.changes) {
            assert_eq!(c.code.len(), c.site.bytes.len(), "{}", c.site.what);
            assert_ne!(c.code, c.site.bytes, "{}", c.site.what);
        }
    }

    #[test]
    fn detail_codes_change_only_the_argument_they_pass() {
        let get = |switch: &str, value: &str| detail_of(&[(switch, value)]).remove(0).changes;
        let code = |switch: &str, value: &str| get(switch, value).remove(0).code;
        // Cascades: the immediate only.
        let c = code("DILIH_SHADOW_CASCADES", "2");
        assert_eq!(&c[..6], &SHADOW_CASCADE_COUNT.bytes[..6]);
        assert_eq!(&c[6..], &[2, 0, 0, 0]);
        // A tier: `mov ecx, imm ; nop`, the call after it untouched.
        for (switch, site) in [("DILIH_GRASS_SHADOWS", &SHADOW_GRASS_CALL), ("DILIH_FOLIAGE_TIER", &FOLIAGE_LOD_TIER)] {
            let c = code(switch, "0");
            assert_eq!(&c[..6], &[0xb9, 0, 0, 0, 0, 0x90]);
            assert_eq!(&c[6..], &site.bytes[6..]);
        }
        let v = get("DILIH_VOLUMETRIC_QUALITY", "high");
        assert_eq!((v.len(), v[0].code[1], v[1].code[1]), (2, 2, 2));
        assert_eq!(&v[0].code[6..], &VOL_RAYMARCH_CALL.bytes[6..], "vzeroupper and the call stay");
        let t = get("DILIH_TREE_QUALITY", "med");
        assert_eq!((t.len(), t[0].code[1], t[1].code[1]), (2, 1, 1));
        // Byte loads made `mov cl/al, 0`; the calls and stores between untouched.
        let e = code("DILIH_SHADOW_EXTRAS", "off");
        assert_eq!(&e[..6], &[0xb1, 0, 0x90, 0x90, 0x90, 0x90]);
        assert_eq!(&e[6..20], &SHADOW_ALPHA_PARTICLE.bytes[6..20]);
        assert_eq!(&e[20..26], &[0xb0, 0, 0x90, 0x90, 0x90, 0x90]);
        assert_eq!(&e[26..], &SHADOW_ALPHA_PARTICLE.bytes[26..]);
        let tt = code("DILIH_TREE_TESS", "0");
        assert_eq!(&tt[..2], &[0xb1, 0]);
        assert_eq!(&tt[6..], &TREE_TESS_CALL.bytes[6..]);
        let tl = code("DILIH_TESS_LOW", "1");
        assert_eq!(&tl[12..], &TESS_DEEPSURF_CALL.bytes[12..]);
        let it = code("DILIH_ITER_TIER", "0");
        assert_eq!(&it[..4], &[0x31, 0xc9, 0x31, 0xd2]);
        assert_eq!(&it[9..], &SUBSYSTEM_ITER_TIER.bytes[9..]);
        let d = get("DILIH_SHADOW_DIST", "min");
        assert_eq!(d.len(), 2);
        assert!(d.iter().all(|c| c.code[..4] == [0xc5, 0xf8, 0x57, 0xc0]));
    }

    #[test]
    fn world_dist_scale_code_loads_the_table_and_the_square() {
        let c = world_dist_scale_code(0.5);
        assert_eq!(c.len(), WORLD_LOD_DIST_SCALE.bytes.len());
        assert_eq!(f32::from_bits(u32::from_le_bytes(c[1..5].try_into().unwrap())), 0.25);
        assert_eq!(&c[18..22], &[0xc5, 0xf8, 0x10, 0x0d]);
        let disp = i32::from_le_bytes(c[22..26].try_into().unwrap());
        assert_eq!((WORLD_LOD_DIST_SCALE.at + 26) as i64 + i64::from(disp), WORLD_LOD_TABLE_RVA as i64);
        assert_eq!(&c[41..48], &[0xc4, 0xe3, 0x79, 0x17, 0x48, 0x08, 0x02]);
        assert!(c[48..].iter().all(|&b| b == 0x90));
    }

    /// Optional golden check against a real title PE when `DILIH_TITLE_EXE`
    /// is set in the environment: confirms both sites match byte-for-byte.
    #[test]
    fn golden_title_exe_bytes_if_present() {
        let Ok(path) = std::env::var("DILIH_TITLE_EXE") else {
            return;
        };
        let pe = std::fs::read(&path).expect("read DILIH_TITLE_EXE");
        let pe_off = u32::from_le_bytes(pe[0x3c..0x40].try_into().unwrap()) as usize;
        let num_sec = u16::from_le_bytes(pe[pe_off + 6..pe_off + 8].try_into().unwrap()) as usize;
        let opt_size =
            u16::from_le_bytes(pe[pe_off + 20..pe_off + 22].try_into().unwrap()) as usize;
        let sec_base = pe_off + 24 + opt_size;
        let rva_to_off = |rva: usize| -> usize {
            for i in 0..num_sec {
                let s = sec_base + i * 40;
                let vs = u32::from_le_bytes(pe[s + 8..s + 12].try_into().unwrap()) as usize;
                let va = u32::from_le_bytes(pe[s + 12..s + 16].try_into().unwrap()) as usize;
                let raw = u32::from_le_bytes(pe[s + 20..s + 24].try_into().unwrap()) as usize;
                if rva >= va && rva < va + vs {
                    return raw + (rva - va);
                }
            }
            panic!("RVA {rva:#x} not found in PE sections");
        };

        for site in [
            &SHADOW_RES,
            &VOLUMETRIC_RES,
            &LOD_SCALE,
            &SMALL_CULL,
            &VEHICLE_LOD_BIAS,
        ]
        .into_iter()
        .chain(DETAIL_SITES)
        {
            let off = rva_to_off(site.at);
            assert_eq!(
                &pe[off..off + site.bytes.len()],
                site.bytes,
                "site {} at {:#x} mismatched real PE",
                site.what,
                site.at
            );
        }
        let tbl_off = rva_to_off(SHADOW_TABLE_RVA);
        let tiers: [u32; 4] = [
            u32::from_le_bytes(pe[tbl_off..tbl_off + 4].try_into().unwrap()),
            u32::from_le_bytes(pe[tbl_off + 4..tbl_off + 8].try_into().unwrap()),
            u32::from_le_bytes(pe[tbl_off + 8..tbl_off + 12].try_into().unwrap()),
            u32::from_le_bytes(pe[tbl_off + 12..tbl_off + 16].try_into().unwrap()),
        ];
        assert_eq!(tiers, [1536, 1280, 2048, 4096]);
    }
}
