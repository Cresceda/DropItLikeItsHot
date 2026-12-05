//! (`DILIH_HW_RT_POSITION_FETCH=1`, dev only, off by default; with native RT) The host half of
//! reading a hit triangle's positions from the bottom level (`RayQuery::
//! CommittedTriangleObjectPositions`, shader model 6.10 preview; the shader half is
//! `dilih-shader` `emit/posfetch.rs`). In place of `DILIH_HW_RT_REAL_VERTS`' vertex store: no
//! store, no copies, no records, no barrier, no stand-in for a full store.
//!
//! Before the device ([`before_device`]): the preview runtime (Agility SDK 1.722.0-preview's
//! `D3D12Core.dll`, copied to `<exe dir>\D3D12-sm610\` from [`sdk_dir`] the first time) through
//! `ID3D12SDKConfiguration::SetSDKVersion`, then the experimental features
//! `D3D12ExperimentalShaderModels` and `D3D12RaytracingPreview`. Both need Windows Developer
//! Mode. After it ([`after_device`]): the card must say shader model 6.10 and ray tracing tier
//! 1.1, or the switch is dropped (the translator is told, the line says why) and the run goes on
//! as without it. On: every bottom level is built with `ALLOW_DATA_ACCESS` ([`blas_flag`]), whose
//! cost in structure bytes the prebuild sizes give ([`note_prebuild`], [`line`]).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, Interface};

/// The Agility SDK the preview features need (`D3D12_PREVIEW_SDK_VERSION` of 1.722.0-preview).
const SDK_VERSION: u32 = 722;
/// Where, from the executable, its `D3D12Core.dll` is loaded (the path must be relative).
const SDK_SUBDIR: &str = "D3D12-sm610";
/// `D3D12RaytracingPreview` (`d3d12.h` of 1.722.0-preview; not in the `windows` crate yet).
const RAYTRACING_PREVIEW: GUID = GUID::from_u128(0xb56e238b_e886_46d8_9be1_341030314509);
/// `D3D_SHADER_MODEL_6_10`.
const SM_6_10: i32 = 0x6a;
/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_DATA_ACCESS` (1.722.0-preview).
pub(super) const ALLOW_DATA_ACCESS: i32 = 0x100;

static ON: AtomicBool = AtomicBool::new(false);
/// Why [`before_device`] could not set up (said by [`after_device`]).
static SETUP: Mutex<Option<String>> = Mutex::new(None);
/// Bottom levels measured, their prebuild bytes with and without [`ALLOW_DATA_ACCESS`].
static MEASURED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// The builds measured at most: the second prebuild query costs CPU on the build path.
const MEASURE_MOST: u64 = 4096;
/// After this many, the cost is said once.
const SAY_AT: u64 = 512;

fn asked() -> bool {
    dilih_shader::emit::hw_rt_position_fetch_asked() && dilih_shader::emit::hw_rt()
}

/// Where the preview packages were unpacked: `DILIH_SM610_SDK`, else
/// `%LOCALAPPDATA%\dilih\sm610-preview\agility\build\native\bin\x64` (`scripts/get-sm610-preview.ps1`).
fn sdk_dir() -> Option<PathBuf> {
    std::env::var_os("DILIH_SM610_SDK").map(PathBuf::from).or_else(|| {
        std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join(r"dilih\sm610-preview\agility\build\native\bin\x64"))
    })
}

/// The preview runtime next to the executable, copied there if missing.
// shortcut: a copy already there is kept as is; delete `<exe dir>\D3D12-sm610` after fetching a newer preview.
fn place_runtime() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("no executable path: {e}"))?;
    let to = exe.parent().ok_or("no executable folder")?.join(SDK_SUBDIR);
    for dll in ["D3D12Core.dll", "d3d12SDKLayers.dll"] {
        if to.join(dll).exists() {
            continue;
        }
        let from = sdk_dir().ok_or("no DILIH_SM610_SDK or LOCALAPPDATA")?.join(dll);
        std::fs::create_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
        std::fs::copy(&from, to.join(dll))
            .map_err(|e| format!("{} (run scripts/get-sm610-preview.ps1): {e}", from.display()))?;
    }
    Ok(())
}

/// Called first thing, before any D3D12 device of the process (`host.rs` `create`): with the
/// switch, the preview runtime and the experimental features. Without it nothing is touched.
pub(crate) fn before_device() {
    if !asked() {
        return;
    }
    let setup = (|| -> Result<(), String> {
        place_runtime()?;
        // SAFETY: global D3D12 configuration before any device exists.
        unsafe {
            let mut config: Option<ID3D12SDKConfiguration> = None;
            D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut config).map_err(|e| format!("no SDK configuration: {e}"))?;
            let config = config.ok_or("no SDK configuration")?;
            let path = format!(".\\{SDK_SUBDIR}\\\0");
            config
                .SetSDKVersion(SDK_VERSION, windows::core::PCSTR(path.as_ptr()))
                .map_err(|e| format!("SetSDKVersion({SDK_VERSION}) refused (Developer Mode off?): {e}"))?;
            let features = [D3D12ExperimentalShaderModels, RAYTRACING_PREVIEW];
            D3D12EnableExperimentalFeatures(features.len() as u32, features.as_ptr(), None, None)
                .map_err(|e| format!("experimental features refused (Developer Mode off, or the driver has none): {e}"))?;
        }
        Ok(())
    })();
    *SETUP.lock().unwrap_or_else(|e| e.into_inner()) = setup.err();
}

/// What the card can do, with [`before_device`]'s setup: the one line saying whether the switch
/// holds, and the translator told. Before anything is translated. Why not, when not.
pub(crate) fn after_device(device: &ID3D12Device) -> Option<String> {
    if !asked() {
        return None;
    }
    let setup = SETUP.lock().unwrap_or_else(|e| e.into_inner()).take();
    // SAFETY: feature queries with correctly sized outputs.
    let (sdk, experimental, sm, tier) = unsafe {
        let desc = device.cast::<ID3D12DeviceConfiguration>().map(|c| c.GetDesc()).unwrap_or_default();
        let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL(SM_6_10) };
        if device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut sm).cast(), size_of_val(&sm) as u32).is_err() {
            sm.HighestShaderModel = D3D_SHADER_MODEL(0);
        }
        let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        let _ = device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut o5).cast(), size_of_val(&o5) as u32);
        (desc.SDKVersion, desc.NumEnabledExperimentalFeatures, sm.HighestShaderModel.0, o5.RaytracingTier.0)
    };
    let why = verdict(setup.as_deref(), sdk, sm, tier);
    let on = why.is_none();
    ON.store(on, Relaxed);
    dilih_shader::emit::set_host_position_fetch(on);
    let sm = format!("{}.{}", sm >> 4, sm & 0xf);
    if on {
        tracing::info!(sdk, experimental, sm, tier, "native RT position fetch: on (DILIH_HW_RT_POSITION_FETCH=1, preview): hits read their triangle from the BLAS, no vertex store");
    } else {
        tracing::warn!(sdk, experimental, sm, tier, why = why.as_deref().unwrap_or_default(), "native RT position fetch: NOT supported here, falling back (stand-in, or the vertex store with DILIH_HW_RT_REAL_VERTS=1)");
    }
    why
}

/// `None` when position fetch can run; else why not.
fn verdict(setup: Option<&str>, sdk: u32, sm: i32, tier: i32) -> Option<String> {
    if let Some(e) = setup {
        return Some(e.to_owned());
    }
    if sdk < SDK_VERSION {
        return Some(format!("the device runs D3D12 SDK {sdk}, not the preview {SDK_VERSION}"));
    }
    if sm < SM_6_10 {
        return Some(format!("no shader model 6.10 (highest {:#x}): driver or experimental shader models", sm));
    }
    (tier < D3D12_RAYTRACING_TIER_1_1.0).then(|| format!("ray tracing tier {tier} below 1.1"))
}

/// Whether the switch holds on this device ([`after_device`]).
pub(super) fn on() -> bool {
    ON.load(Relaxed)
}

/// What a bottom level's flags gain: [`ALLOW_DATA_ACCESS`] when on, else nothing.
pub(super) fn blas_flag() -> i32 {
    if on() { ALLOW_DATA_ACCESS } else { 0 }
}

/// When on, a bottom level's prebuild `info` (asked with [`ALLOW_DATA_ACCESS`]) against the same
/// inputs without it, for the first [`MEASURE_MOST`] builds; said once at [`SAY_AT`].
pub(super) fn note_prebuild(device5: &ID3D12Device5, inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS, info: &D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO) {
    if !on() || MEASURED[0].load(Relaxed) >= MEASURE_MOST {
        return;
    }
    let mut plain = *inputs;
    plain.Flags.0 &= !ALLOW_DATA_ACCESS;
    let mut without = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: the caller's valid inputs, one flag less.
    unsafe { device5.GetRaytracingAccelerationStructurePrebuildInfo(&plain, &mut without) };
    MEASURED[1].fetch_add(info.ResultDataMaxSizeInBytes, Relaxed);
    MEASURED[2].fetch_add(without.ResultDataMaxSizeInBytes, Relaxed);
    if MEASURED[0].fetch_add(1, Relaxed) + 1 == SAY_AT {
        tracing::info!(cost = %line(), "native RT position fetch: BLAS size with ALLOW_DATA_ACCESS");
    }
}

/// The measured cost: "off", or builds, MiB with and without data access, and the change.
pub(super) fn line() -> String {
    if !on() {
        return "off".into();
    }
    cost_text(MEASURED[0].load(Relaxed), MEASURED[1].load(Relaxed), MEASURED[2].load(Relaxed))
}

fn cost_text(n: u64, with: u64, without: u64) -> String {
    let mib = |b: u64| b as f64 / f64::from(1 << 20);
    let pct = if without == 0 { 0.0 } else { (with as f64 / without as f64 - 1.0) * 100.0 };
    format!("{n} BLAS (prebuild max): {:.1} MiB with, {:.1} without, {:+.1} MiB ({pct:+.1}%)", mib(with), mib(without), mib(with) - mib(without))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_without_the_switch_and_no_flag() {
        // The tests run without DILIH_HW_RT_POSITION_FETCH: nothing set up, nothing added.
        before_device();
        assert!(!on());
        assert_eq!(blas_flag(), 0);
        assert_eq!(line(), "off");
    }

    #[test]
    fn falls_back_with_a_reason() {
        assert_eq!(verdict(None, 722, SM_6_10, 11), None);
        assert!(verdict(Some("SetSDKVersion refused"), 722, SM_6_10, 11).is_some_and(|w| w.contains("SetSDKVersion")));
        assert!(verdict(None, 618, SM_6_10, 11).is_some_and(|w| w.contains("618")));
        assert!(verdict(None, 722, 0x69, 11).is_some_and(|w| w.contains("6.10")));
        assert!(verdict(None, 722, SM_6_10, 10).is_some_and(|w| w.contains("tier")));
    }

    #[test]
    fn the_cost_line_reads() {
        assert_eq!(cost_text(2, 3 << 20, 2 << 20), "2 BLAS (prebuild max): 3.0 MiB with, 2.0 without, +1.0 MiB (+50.0%)");
        assert!(cost_text(0, 0, 0).contains("+0.0%"));
    }

    /// The flag's value is the preview header's, and it sits clear of the PC build flags the
    /// host masks to (`pc_build_flags`: 0x3f).
    #[test]
    fn the_data_access_flag_is_its_own_bit() {
        assert_eq!(ALLOW_DATA_ACCESS & 0x3f, 0);
    }

    /// (Not run by default: it changes the process's D3D12 runtime.) Whether this PC can, with
    /// `DILIH_HW_RT_POSITION_FETCH=1 DILIH_RT_NATIVE=1`:
    /// `cargo test -p dilih-gpu --lib hwrt::posfetch::tests::this_card -- --ignored --exact --nocapture`.
    #[test]
    #[ignore]
    fn this_card() {
        assert!(asked(), "set DILIH_HW_RT_POSITION_FETCH=1 and DILIH_RT_NATIVE=1");
        before_device();
        let setup = SETUP.lock().unwrap().clone();
        eprintln!("setup: {}", setup.as_deref().unwrap_or("ok"));
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation.
        unsafe { D3D12CreateDevice(None, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0, &mut device) }.unwrap();
        let why = after_device(device.as_ref().unwrap());
        eprintln!("position fetch on this card: {} {}", on(), why.unwrap_or_default());
    }
}
