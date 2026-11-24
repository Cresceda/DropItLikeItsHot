//! MACCA CL policy, written independently for the VIctory fork.
//! No source code from XCL is linked or copied into this runtime.
use std::path::{Path, PathBuf};
use anyhow::{Context, Result};
use clap::ValueEnum;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Profile {
    Balanced,
    Diagnostic,
    HardwareDiagnostic,
}

pub(crate) fn inherited_profile() -> Profile {
    match std::env::var("MACCA_CL_PROFILE").as_deref() {
        Ok("diagnostic") => Profile::Diagnostic,
        Ok("hardware-diagnostic") => Profile::HardwareDiagnostic,
        _ => Profile::Balanced,
    }
}

fn storage_paths(root: &Path) -> Result<(PathBuf, PathBuf)> {
    anyhow::ensure!(root.is_absolute(), "MACCA storage root must be an absolute path");
    let data = root.join("data");
    let cache = root.join("cache");
    victory_core::ensure_outside_repo(&data)?;
    victory_core::ensure_outside_repo(&cache)?;
    Ok((data, cache))
}

pub(crate) fn configure(profile: Profile, requested: Option<&Path>) -> Result<()> {
    let root = requested.map(Path::to_owned)
        .or_else(|| std::env::var_os("MACCA_CL_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("MACCA-CL")))
        .context("set --storage-root or MACCA_CL_HOME to an absolute writable directory")?;
    let (data, cache) = storage_paths(&root)?;
    if profile != Profile::Balanced {
        anyhow::ensure!(cfg!(feature = "diagnostics"), "diagnostic profile requires a build with --features diagnostics");
    }
    // SAFETY: called once by main, before logging or worker threads exist.
    // Always isolate this fork from inherited stock VIctory storage paths.
    unsafe {
        std::env::set_var("MACCA_CL_HOME", &root);
        std::env::set_var("MACCA_CL_PROFILE", match profile {
            Profile::Balanced => "balanced",
            Profile::Diagnostic => "diagnostic",
            Profile::HardwareDiagnostic => "hardware-diagnostic",
        });
        std::env::set_var("VICTORY_DATA_DIR", data);
        std::env::set_var("VICTORY_CACHE_DIR", cache);
        // Keep explicit tuning. The default is upstream's 500 ms per frame:
        // with 24 ms every world draw whose pipeline was still being made
        // was dropped (2,005 in one captured frame), so only the 2D layers
        // reached the screen until thousands of pipelines were ready.
        if std::env::var_os("VICTORY_PIPELINE_WAIT_MS").is_none() {
            std::env::set_var("VICTORY_PIPELINE_WAIT_MS", "500");
        }
        std::env::set_var("VICTORY_LOG", "info,victory_gpu::copystat=warn");
        for key in ["VICTORY_KEYS", "VICTORY_STACKS", "VICTORY_WATCH", "VICTORY_CRASH_SAVE",
                    "VICTORY_CAPTURE", "VICTORY_CAPTURE_FRAMES", "VICTORY_CAPTURE_WORLD",
                    "VICTORY_CAPTURE_WORLD_ALSO", "VICTORY_DUMP_TARGETS",
                    "VICTORY_SKIP_PIPELINES", "VICTORY_AUDIO_CAPTURE", "VICTORY_D3D12_GBV"] {
            if profile == Profile::Balanced {
                std::env::remove_var(key);
            }
        }
        match profile {
            Profile::Balanced => {
                std::env::remove_var("VICTORY_D3D12_WARP");
                std::env::remove_var("VICTORY_D3D12_DEBUG");
                std::env::remove_var("VICTORY_D3D12_DRED");
            }
            Profile::Diagnostic => {
                std::env::set_var("VICTORY_D3D12_WARP", "1");
                std::env::set_var("VICTORY_D3D12_DEBUG", "1");
                std::env::set_var("VICTORY_D3D12_DRED", "1");
            }
            Profile::HardwareDiagnostic => {
                std::env::remove_var("VICTORY_D3D12_WARP");
                std::env::remove_var("VICTORY_D3D12_DEBUG");
                std::env::set_var("VICTORY_D3D12_DRED", "1");
            }
        }
    }
    Ok(())
}

pub(crate) fn doctor() -> Result<()> {
    println!("MACCA CL 0.1.0 - Compatibility Layer / VIctory fork");
    #[cfg(target_arch = "x86_64")]
    {
        let avx2 = std::is_x86_feature_detected!("avx2");
        println!("CPU AVX2       {avx2}");
        anyhow::ensure!(avx2, "the base runtime requires AVX2");
    }
    let config = victory_core::Config::load()?;
    for path in [&config.data_dir, &config.cache_dir] {
        victory_core::ensure_outside_repo(path)?;
    }
    println!("data           {}", config.data_dir.display());
    println!("cache          {}", config.cache_dir.display());
    println!("diagnostics    {}", cfg!(feature = "diagnostics"));
    println!("GPU            not exercised by doctor; validate with translate --validate --pipelines");
    println!("graphics base  fxceless/victory-gta6 578d459 + pipeline PR #1; see docs/FXCELESS-INTEGRATION.md");
    println!("cache writes   private staging files; see docs/UPSTREAM.md");
    Ok(())
}

/// A missing manifest must not make unrelated titles share `00000000` saves.
pub(crate) fn title_storage_key(id: u32, executable_hash: &str) -> String {
    if id == 0 {
        format!("unidentified-{executable_hash}")
    } else {
        format!("{id:08X}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unidentified_titles_do_not_share_storage() {
        assert_ne!(title_storage_key(0, "aaaa"), title_storage_key(0, "bbbb"));
        assert_eq!(title_storage_key(0x12ab, "aaaa"), "000012AB");
        assert_eq!(title_storage_key(0x12ab, "bbbb"), "000012AB");
    }
    #[test]
    fn rejects_relative_storage_before_any_runtime_write() {
        assert!(storage_paths(Path::new("relative")).is_err());
    }
    #[test]
    fn rejects_storage_inside_source_tree() {
        assert!(storage_paths(Path::new(env!("CARGO_MANIFEST_DIR"))).is_err());
    }
    #[test]
    fn keeps_saves_separate_from_cache() {
        let root = std::env::temp_dir().join("macca-policy-test");
        let (data, cache) = storage_paths(&root).unwrap();
        assert_eq!(data, root.join("data"));
        assert_eq!(cache, root.join("cache"));
        assert!(!data.starts_with(&cache));
        assert!(!cache.starts_with(&data));
    }
}
