//! Which sharpening the composed picture gets (`DILIH_SHARPEN`), and the NVIDIA Image Scaling
//! sharpen pass for it: NVIDIA's NVSharpen (the SDK's sharpen-only form, output the size of
//! its input) run over the scene plane before [`crate::compose`] puts the interface over it.
//!
//! - `DILIH_SHARPEN=nis` or `cas`, with a strength from 0 to 1 after a colon (`nis:0.6`) or
//!   in `DILIH_SHARPEN_STRENGTH`; 0.5 when neither says. `off`: none.
//! - Unset: `DILIH_CAS=<strength>` as before (CAS in the compose shader), else none.
//!
//! Both act where the compose does, so only while the title shows its interface plane (the
//! picture is otherwise copied to the screen as it is). The scene plane is display-referred
//! there: NIS runs in its SDR mode on a UNORM plane, in its linear HDR mode on a float one.
//!
//! NIS: the scene plane is read, the sharpened picture written into a texture of ours
//! (RGBA16F, the plane's size, one per presenter slot so a frame in flight keeps its own),
//! and the compose reads that instead. The shaders are NVIDIA's, unchanged (`nis/`, MIT, see
//! `nis/LICENSE`), compiled with the system's compiler on a thread of their own the first
//! time they are wanted; until then the picture is composed unsharpened.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

const MAIN: &str = include_str!("nis/NIS_Main.hlsl");
const SCALER: &str = include_str!("nis/NIS_Scaler.hlsli");

/// The pixels a thread group sharpens (a side of its square) and its threads: what NIS's
/// `NISOptimizer` picks for sharpening alone on NVIDIA.
pub(crate) const BLOCK: u32 = 32;
const THREADS: u32 = 128;

/// The words of NIS's constant buffer (`cb` in `NIS_Main.hlsl`).
pub(crate) const WORDS: usize = 28;

/// What the scene plane is sharpened with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Sharpen {
    Off,
    /// AMD's contrast adaptive sharpening, in the compose shader.
    Cas(f32),
    /// NVIDIA Image Scaling's NVSharpen, a pass before the compose.
    Nis(f32),
}

/// The switches' choice ([`choose`]), read once.
pub(crate) fn choice() -> Sharpen {
    // the settings menu's choice, once one is made, wins (`crate::menu::live`)
    if let Some(chosen) = crate::menu::live::sharpen() {
        return chosen;
    }
    static CHOICE: OnceLock<Sharpen> = OnceLock::new();
    *CHOICE.get_or_init(|| {
        let var = |name: &str| std::env::var(name).ok();
        let c = choose(
            var("DILIH_SHARPEN").as_deref(),
            var("DILIH_SHARPEN_STRENGTH").as_deref(),
            var("DILIH_CAS").as_deref(),
        );
        if c != Sharpen::Off {
            tracing::info!(choice = ?c, "DILIH_SHARPEN: the composed picture is sharpened");
        }
        c
    })
}

/// [`choice`] from the values of `DILIH_SHARPEN`, `DILIH_SHARPEN_STRENGTH` and `DILIH_CAS`.
pub(crate) fn choose(sharpen: Option<&str>, strength: Option<&str>, cas: Option<&str>) -> Sharpen {
    let number = |v: &str| v.trim().parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0));
    let (kind, own) = match sharpen.map(str::trim) {
        Some(v) => match v.split_once(':') {
            Some((k, s)) => (k.trim().to_ascii_lowercase(), number(s)),
            None => (v.to_ascii_lowercase(), None),
        },
        None => (String::new(), None),
    };
    let amount = |fallback: Option<f32>| own.or_else(|| strength.and_then(number)).or(fallback).unwrap_or(0.5);
    let picked = match kind.as_str() {
        "nis" => Sharpen::Nis(amount(None)),
        "cas" => Sharpen::Cas(amount(cas.and_then(number))),
        "off" | "none" | "0" => Sharpen::Off,
        // unset (or a name it does not know): `DILIH_CAS` as before
        _ => match cas.and_then(number) {
            Some(v) => Sharpen::Cas(v),
            None => Sharpen::Off,
        },
    };
    match picked {
        Sharpen::Cas(v) | Sharpen::Nis(v) if v <= 0.0 => Sharpen::Off,
        other => other,
    }
}

/// Whether a plane of `format` holds float colour (NIS's linear HDR mode) rather than UNORM.
pub(crate) fn is_float(format: DXGI_FORMAT) -> bool {
    // R32G32B32A32_FLOAT, R16G16B16A16_FLOAT, R11G11B10_FLOAT
    matches!(format.0, 2 | 10 | 26)
}

/// NIS's constant buffer for sharpening a `width` x `height` texture into one of the same
/// size at `sharpness` (0..1), in the linear HDR mode or not. The numbers are those of the
/// SDK's `NVSharpenUpdateConfig` (`NIS_Config.h`): the slider's 0..1 is taken as -0.5..0.5,
/// with a gentler scale below the middle, so that 0 sharpens next to nothing and 1 not too
/// much. `None` for an empty texture.
pub(crate) fn constants(sharpness: f32, width: u32, height: u32, hdr: bool) -> Option<[u32; WORDS]> {
    if width == 0 || height == 0 {
        return None;
    }
    let slider = sharpness.clamp(0.0, 1.0) - 0.5;
    let upper = slider >= 0.0;
    let (strength_scale_max, strength_scale_min, limit_scale) = if upper { (1.25, 1.25, 1.25) } else { (1.75, 1.0, 1.0) };
    // (detect threshold, contrast ratios min and max, luma where sharpening starts and ends,
    // strength min and max, limit min and max)
    let (detect, contrast, luma, strength, limit) = if hdr {
        (
            32.0 / 1024.0,
            (1.5f32, 5.0f32),
            (0.3f32, 0.5f32),
            ((0.4 + slider * strength_scale_min * 1.1f32).max(0.0), 2.2 + slider * strength_scale_max * 1.8),
            ((0.10 + slider * limit_scale * 0.28f32).max(0.06), 0.6 + slider * limit_scale * 0.6),
        )
    } else {
        (
            64.0 / 1024.0,
            (2.0, 10.0),
            (0.45, 0.9),
            ((0.4 + slider * strength_scale_min * 1.2f32).max(0.0), 1.6 + slider * strength_scale_max * 1.8),
            ((0.14 + slider * limit_scale * 0.32f32).max(0.1), 0.5 + slider * limit_scale * 0.6),
        )
    };
    let (nx, ny) = (1.0 / width as f32, 1.0 / height as f32);
    let floats = [
        2.0 * 1127.0 / 1024.0, // kDetectRatio
        detect,
        contrast.0,
        1.0 / (contrast.1 - contrast.0), // kRatioNorm
        1.0,                             // kContrastBoost
        1.0 / 255.0,                     // kEps
        luma.0,
        1.0 / (luma.1 - luma.0), // kSharpScaleY
        strength.0,
        strength.1 - strength.0,
        limit.0,
        limit.1 - limit.0,
        1.0, // kScaleX, kScaleY: the output is the input's size
        1.0,
        nx, // kDstNorm
        ny,
        nx, // kSrcNorm
        ny,
    ];
    let mut words = [0u32; WORDS];
    for (w, f) in words.iter_mut().zip(floats) {
        *w = f.to_bits();
    }
    // the input and output viewports: the whole texture, at 0, 0
    words[20] = width;
    words[21] = height;
    words[24] = width;
    words[25] = height;
    Some(words)
}

/// The root signature the pass is made with: NIS's constant buffer as root constants, its
/// input and output as a table, its linear clamping sampler.
const ROOT: &str = "RootConstants(num32BitConstants=28, b0), DescriptorTable(SRV(t0), UAV(u0)), \
     StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, \
     addressV=TEXTURE_ADDRESS_CLAMP, addressW=TEXTURE_ADDRESS_CLAMP)";

/// What is compiled: NVIDIA's main file with its scaler header in place of the `#include`
/// (the system's compiler is given no include handler), the settings for sharpening alone
/// before it, and an entry of ours after it that carries the root signature and calls
/// NVSharpen as NVIDIA's `main` does.
fn source(hdr: bool) -> String {
    let main = MAIN.replacen("#include \"NIS_Scaler.h\"", SCALER, 1);
    format!(
        "#define NIS_SCALER 0\n#define NIS_HDR_MODE {mode}\n#define NIS_BLOCK_WIDTH {BLOCK}\n\
         #define NIS_BLOCK_HEIGHT {BLOCK}\n#define NIS_THREAD_GROUP_SIZE {THREADS}\n\
         #define NIS_USE_HALF_PRECISION 0\n#define DILIH_NIS_ROOT \"{ROOT}\"\n{main}\n\
         [RootSignature(DILIH_NIS_ROOT)]\n[numthreads(NIS_THREAD_GROUP_SIZE, 1, 1)]\n\
         void dilih_sharpen(uint3 group_id : SV_GroupID, uint3 thread_id : SV_GroupThreadID)\n\
         {{\n    NVSharpen(group_id.xy, thread_id.x);\n}}\n",
        mode = u32::from(hdr),
    )
}

/// The compiled pass.
pub(crate) struct Pass {
    pub(crate) root: ID3D12RootSignature,
    pub(crate) pso: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// The pass in the mode asked for (SDR, linear HDR) once it is made; the first ask starts
/// making it on a thread of its own, and a pass that fails to make stays absent (said once).
pub(crate) fn pass(hdr: bool) -> Option<&'static Pass> {
    static MADE: [OnceLock<Option<Pass>>; 2] = [OnceLock::new(), OnceLock::new()];
    static STARTED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
    let k = usize::from(hdr);
    if let Some(made) = MADE[k].get() {
        return made.as_ref();
    }
    if !STARTED[k].swap(true, Ordering::AcqRel) {
        let spawned = std::thread::Builder::new().name("dilih-nis-compile".into()).spawn(move || {
            let _ = MADE[k].set(make(hdr));
        });
        if spawned.is_err() {
            let _ = MADE[k].set(None);
        }
    }
    None
}

fn make(hdr: bool) -> Option<Pass> {
    let host = crate::host::host()?;
    let began = std::time::Instant::now();
    let mode = if hdr { "linear HDR" } else { "SDR" };
    let code = match crate::host::compile(&source(hdr), s!("dilih_sharpen"), s!("cs_5_1")) {
        Ok(code) => code,
        Err(e) => {
            tracing::warn!(error = %e, mode, "DILIH_SHARPEN=nis: the sharpen shader did not compile; no sharpening");
            return None;
        }
    };
    // SAFETY: the code's own bytes, the root signature inside it; plain creations.
    let made = unsafe {
        host.device.CreateRootSignature::<ID3D12RootSignature>(0, &code).and_then(|root| {
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let pso = host.device.CreateComputePipelineState::<ID3D12PipelineState>(&desc)?;
            Ok(Pass { root, pso })
        })
    };
    let ms = began.elapsed().as_secs_f64() * 1000.0;
    match made {
        Ok(pass) => {
            tracing::info!(mode, ms, "DILIH_SHARPEN=nis: the sharpen pass is made");
            Some(pass)
        }
        Err(e) => {
            tracing::warn!(error = %e, mode, "DILIH_SHARPEN=nis: the sharpen pass was not made; no sharpening");
            None
        }
    }
}

/// The texture the sharpened scene goes into: RGBA16F, `width` x `height`, writable by a
/// shader, made in the unordered access state.
pub(crate) fn target(device: &ID3D12Device, width: u32, height: u32) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation into our own out value.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            None,
            &mut made,
        )?;
    }
    made.ok_or_else(windows::core::Error::empty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_choose() {
        assert_eq!(choose(None, None, None), Sharpen::Off);
        assert_eq!(choose(None, None, Some("0.3")), Sharpen::Cas(0.3));
        assert_eq!(choose(Some("nis"), None, None), Sharpen::Nis(0.5));
        assert_eq!(choose(Some(" NIS:0.8 "), Some("0.2"), None), Sharpen::Nis(0.8));
        assert_eq!(choose(Some("nis"), Some("0.2"), Some("0.9")), Sharpen::Nis(0.2));
        assert_eq!(choose(Some("cas"), None, Some("0.7")), Sharpen::Cas(0.7));
        assert_eq!(choose(Some("cas:2"), None, None), Sharpen::Cas(1.0));
        assert_eq!(choose(Some("off"), None, Some("0.7")), Sharpen::Off);
        assert_eq!(choose(Some("nis:0"), None, None), Sharpen::Off);
        assert_eq!(choose(Some("nis:x"), None, None), Sharpen::Nis(0.5));
        assert_eq!(choose(Some("blur"), None, Some("0.4")), Sharpen::Cas(0.4));
    }

    #[test]
    fn constants_follow_the_sdk() {
        let w = constants(0.5, 1920, 1080, false).expect("words");
        let f = |i: usize| f32::from_bits(w[i]);
        // the slider's middle, SDR: NVIDIA's base values
        assert!((f(0) - 2.2011719).abs() < 1e-6);
        assert_eq!(f(1), 64.0 / 1024.0);
        assert_eq!(f(2), 2.0);
        assert!((f(3) - 0.125).abs() < 1e-7);
        assert_eq!(f(6), 0.45);
        assert!((f(7) - 1.0 / 0.45).abs() < 1e-5);
        assert!((f(8) - 0.4).abs() < 1e-6);
        assert!((f(9) - 1.2).abs() < 1e-6);
        assert!((f(10) - 0.14).abs() < 1e-6);
        assert!((f(11) - 0.36).abs() < 1e-6);
        assert_eq!((f(12), f(13)), (1.0, 1.0));
        assert_eq!(f(14), 1.0 / 1920.0);
        assert_eq!(f(17), 1.0 / 1080.0);
        assert_eq!(&w[18..28], &[0, 0, 1920, 1080, 0, 0, 1920, 1080, 0, 0]);
        // fully on, linear HDR: strength 0.4 + 0.5 * 1.25 * 1.1 to 2.2 + 0.5 * 1.25 * 1.8
        let h = constants(1.0, 64, 64, true).expect("words");
        let g = |i: usize| f32::from_bits(h[i]);
        assert!((g(8) - 1.0875).abs() < 1e-5);
        assert!((g(9) - (3.325 - 1.0875)).abs() < 1e-5);
        assert_eq!(g(6), 0.3);
        // off: no strength at all below the middle's floor
        let o = constants(0.0, 64, 64, false).expect("words");
        assert_eq!(f32::from_bits(o[8]), 0.0);
        assert!(constants(0.5, 0, 64, false).is_none());
    }

    #[test]
    fn the_source_splices_the_header_and_adds_the_entry() {
        let s = source(true);
        assert!(!s.contains("#include \"NIS_Scaler.h\""));
        assert!(s.contains("void NVSharpen("));
        assert!(s.contains("#define NIS_HDR_MODE 1"));
        assert!(s.contains("void dilih_sharpen("));
        // NVIDIA's notice stays in what is compiled too
        assert!(s.contains("NVIDIA CORPORATION"));
    }
}
