//! What the host card lacks of what the layer uses, and what the layer does instead: said once
//! at the start, a line a feature ("this card lacks ...: ..."), after one line of every
//! feature the layer asks about. And `DILIH_PRETEND_GPU=pascal`: this PC's card taken for a
//! GeForce GTX 1080 Ti, to try that card's ways on a bigger one.
//!
//! A GTX 1080 Ti (Pascal, 11 GB, feature level 12_1) by NVIDIA's drivers (the 580 branch is
//! the last for Pascal): shader model 6.6 or later, waves of 32, resource binding tier 3,
//! root signature 1.1, typed UAV loads of the additional formats, rasterizer-ordered views,
//! tiled resources tier 3, the depth bounds test; no mesh shaders, no variable-rate shading,
//! no sampler feedback, no Resizable BAR (so no GPU upload heaps), no tensor cores (no DLSS);
//! ray tracing tier 1.0 or 1.1 only through the driver's emulation on the shader cores (a few
//! fps where the title traces: no ray-tracing hardware). Enhanced barriers, 64-bit atomics on
//! textures and a pixel program's stencil reference output are not known for it: the lines
//! below say what the card reports. Not run on such a card: the feature list is from the
//! vendors' published tables, the layer's ways around each are the ones below.
//!
//! What the layer does on such a card (each also where the card has the feature and
//! `DILIH_PRETEND_GPU=pascal` hides it):
//!
//! | lacks                        | instead                                                         |
//! |------------------------------|-----------------------------------------------------------------|
//! | mesh shaders                 | the mesh fallback (`crate::meshfall`, `DILIH_MESH_FALLBACK`)     |
//! | ray-tracing hardware         | native ray tracing refused (`crate::hwrt`), RTX Off by default  |
//! | DLSS                         | the title's own FidelityFX upscaling (`crate::streamline`)       |
//! | variable-rate shading        | full-rate shading (`DILIH_VRS` does nothing)                    |
//! | GPU upload heaps (ReBAR)     | copies through upload memory in the PC's (`crate::rebar`)       |
//! | enhanced barriers            | legacy resource barriers (`crate::host::place`)                 |
//!
//! `DILIH_PRETEND_GPU=pascal` hides all of those, and holds the card's budget to what an 11 GB
//! card shows ([`PASCAL_BUDGET_MB`]) and its memory to 11,264 MB: the low-VRAM profile's
//! low tier, the texture mip drop of a card under 12 GB. What it cannot imitate: the card's
//! speed, and features this card has that a GTX 1080 Ti may lack (64-bit texture atomics,
//! the stencil reference output): those are the start lines' to say on the card itself.

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;

const MB: u64 = 1 << 20;

/// The card `DILIH_PRETEND_GPU` takes this one for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pretend {
    /// A GeForce GTX 1080 Ti.
    Pascal,
}

/// [`Pretend`] of a `DILIH_PRETEND_GPU` value; anything else: none.
pub(crate) fn pretend_of(value: Option<&str>) -> Option<Pretend> {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("pascal" | "1080ti" | "gtx1080ti" | "gtx10") => Some(Pretend::Pascal),
        _ => None,
    }
}

/// `DILIH_PRETEND_GPU`, read (and said) once.
pub(crate) fn pretend() -> Option<Pretend> {
    static P: OnceLock<Option<Pretend>> = OnceLock::new();
    *P.get_or_init(|| {
        let given = std::env::var("DILIH_PRETEND_GPU").ok();
        let p = pretend_of(given.as_deref());
        if p == Some(Pretend::Pascal) {
            tracing::warn!(
                "DILIH_PRETEND_GPU=pascal: this card is taken for a GeForce GTX 1080 Ti (Pascal, 11 GB): no mesh shaders (the mesh \
                 fallback draws the world), no ray-tracing hardware (native ray tracing refused), no DLSS (the title's own \
                 FidelityFX), no variable-rate shading, no GPU upload heaps, legacy barriers, a card budget of at most {PASCAL_BUDGET_MB} MB \
                 of {PASCAL_CARD_MB} MB. Not its speed: frame rates are this card's"
            );
        } else if given.as_deref().is_some_and(|v| !v.trim().is_empty()) {
            tracing::warn!(value = given.as_deref().unwrap_or(""), "DILIH_PRETEND_GPU: not a card the layer can imitate (pascal); ignored");
        }
        p
    })
}

/// Whether `DILIH_PRETEND_GPU=pascal` is on.
pub(crate) fn pretend_pascal() -> bool {
    pretend() == Some(Pretend::Pascal)
}

/// A GTX 1080 Ti's memory.
pub(crate) const PASCAL_CARD_MB: u64 = 11_264;
/// The budget the system gives of it, by the share this PC's 16 GB card shows (15,209 of
/// 16,303 MB, 93 %): the low-VRAM profile's low tier (`crate::lowvram`).
pub(crate) const PASCAL_BUDGET_MB: u64 = 10_496;

/// The card's budget as the layer takes it: `real`, or with `DILIH_PRETEND_GPU=pascal` no
/// more than an 11 GB card's.
pub(crate) fn budget(real: u64) -> u64 {
    if pretend_pascal() { real.min(PASCAL_BUDGET_MB * MB) } else { real }
}

/// The card's own memory as the layer takes it (as [`budget`]).
pub(crate) fn card_bytes(real: u64) -> u64 {
    if pretend_pascal() { real.min(PASCAL_CARD_MB * MB) } else { real }
}

/// An adapter's name from its description.
pub(crate) fn utf16_name(description: &[u16]) -> String {
    let n = description.iter().position(|&c| c == 0).unwrap_or(description.len());
    String::from_utf16_lossy(&description[..n])
}

/// NVIDIA's PCI vendor id.
const NVIDIA: u32 = 0x10DE;

/// Whether a card runs DLSS: an NVIDIA card whose name says RTX (GeForce RTX, TITAN RTX,
/// Quadro RTX, RTX A-series and later: tensor cores). A GTX, a TITAN Xp or V, a Quadro P does
/// not.
pub(crate) fn dlss_card(vendor: u32, name: &str) -> bool {
    vendor == NVIDIA && name.to_ascii_uppercase().contains("RTX")
}

/// Whether a card's ray tracing, where it reports any, is the driver's emulation on its
/// shader cores: an NVIDIA card whose name does not say RTX (NVIDIA's driver offers DXR on
/// the GTX 10 series with 6 GB or more and on the GTX 16 series, without ray-tracing
/// hardware: a few fps where the title traces).
pub(crate) fn emulated_rt_card(vendor: u32, name: &str) -> bool {
    vendor == NVIDIA && !name.to_ascii_uppercase().contains("RTX")
}

/// The PCI vendor and name of `device`'s adapter.
fn adapter_of(device: &ID3D12Device) -> Option<(u32, String)> {
    use windows::Win32::Graphics::Dxgi::*;
    // SAFETY: plain DXGI queries on objects of our own.
    unsafe {
        let luid = device.GetAdapterLuid();
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(luid).ok()?;
        let desc = adapter.GetDesc1().ok()?;
        Some((desc.VendorId, utf16_name(&desc.Description)))
    }
}

/// Whether the layer may use the ray tracing `device` reports: it is hardware (not the
/// driver's emulation, [`emulated_rt_card`]) and `DILIH_PRETEND_GPU` does not hide it.
/// Decided for the first device asked about (the host's).
pub(crate) fn rt_hardware(device: &ID3D12Device) -> bool {
    static HW: OnceLock<bool> = OnceLock::new();
    *HW.get_or_init(|| !pretend_pascal() && !adapter_of(device).is_some_and(|(v, name)| emulated_rt_card(v, &name)))
}

/// What the layer asks of a card, as the card reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Facts {
    /// The highest shader model, as 0x60 + minor (0x66: 6.6).
    pub(crate) shader_model: u32,
    pub(crate) wave_ops: bool,
    pub(crate) wave_lanes: (u32, u32),
    pub(crate) mesh: bool,
    /// The DirectX Raytracing tier as 10 or 11 (0: none), and whether it is hardware.
    pub(crate) rt_tier: u32,
    pub(crate) rt_hardware: bool,
    pub(crate) vrs_tier: u32,
    pub(crate) sampler_feedback: bool,
    pub(crate) upload_heaps: bool,
    pub(crate) enhanced_barriers: bool,
    pub(crate) typed_uav_loads: bool,
    pub(crate) rovs: bool,
    pub(crate) stencil_ref: bool,
    pub(crate) binding_tier: u32,
    pub(crate) heap_tier: u32,
    pub(crate) tiled_tier: u32,
    pub(crate) root_1_1: bool,
    pub(crate) depth_bounds: bool,
    pub(crate) int64: bool,
    pub(crate) atomic64_typed: bool,
    pub(crate) atomic64_heap: bool,
    pub(crate) dlss: bool,
}

impl Facts {
    /// What `device` reports (named `vendor`, `name`).
    fn query(device: &ID3D12Device, vendor: u32, name: &str) -> Facts {
        fn ask<T: Default>(device: &ID3D12Device, feature: D3D12_FEATURE, mut data: T) -> Option<T> {
            // SAFETY: a feature structure of the asked kind and its size, into a local.
            unsafe { device.CheckFeatureSupport(feature, (&raw mut data).cast(), size_of::<T>() as u32) }.ok()?;
            Some(data)
        }
        let model = [D3D_SHADER_MODEL_6_9, D3D_SHADER_MODEL_6_8, D3D_SHADER_MODEL_6_7, D3D_SHADER_MODEL_6_6]
            .into_iter()
            .find_map(|m| ask(device, D3D12_FEATURE_SHADER_MODEL, D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: m }))
            .map_or(0, |m| m.HighestShaderModel.0 as u32);
        let o = ask(device, D3D12_FEATURE_D3D12_OPTIONS, D3D12_FEATURE_DATA_D3D12_OPTIONS::default()).unwrap_or_default();
        let o1 = ask(device, D3D12_FEATURE_D3D12_OPTIONS1, D3D12_FEATURE_DATA_D3D12_OPTIONS1::default()).unwrap_or_default();
        let o2 = ask(device, D3D12_FEATURE_D3D12_OPTIONS2, D3D12_FEATURE_DATA_D3D12_OPTIONS2::default()).unwrap_or_default();
        let o5 = ask(device, D3D12_FEATURE_D3D12_OPTIONS5, D3D12_FEATURE_DATA_D3D12_OPTIONS5::default()).unwrap_or_default();
        let o6 = ask(device, D3D12_FEATURE_D3D12_OPTIONS6, D3D12_FEATURE_DATA_D3D12_OPTIONS6::default()).unwrap_or_default();
        let o7 = ask(device, D3D12_FEATURE_D3D12_OPTIONS7, D3D12_FEATURE_DATA_D3D12_OPTIONS7::default()).unwrap_or_default();
        let o9 = ask(device, D3D12_FEATURE_D3D12_OPTIONS9, D3D12_FEATURE_DATA_D3D12_OPTIONS9::default()).unwrap_or_default();
        let o11 = ask(device, D3D12_FEATURE_D3D12_OPTIONS11, D3D12_FEATURE_DATA_D3D12_OPTIONS11::default()).unwrap_or_default();
        let o12 = ask(device, D3D12_FEATURE_D3D12_OPTIONS12, D3D12_FEATURE_DATA_D3D12_OPTIONS12::default()).unwrap_or_default();
        let o16 = ask(device, D3D12_FEATURE_D3D12_OPTIONS16, D3D12_FEATURE_DATA_D3D12_OPTIONS16::default()).unwrap_or_default();
        let root = ask(
            device,
            D3D12_FEATURE_ROOT_SIGNATURE,
            D3D12_FEATURE_DATA_ROOT_SIGNATURE { HighestVersion: D3D_ROOT_SIGNATURE_VERSION_1_1 },
        );
        let rt_tier = match o5.RaytracingTier.0 {
            t if t >= D3D12_RAYTRACING_TIER_1_1.0 => 11,
            t if t >= D3D12_RAYTRACING_TIER_1_0.0 => 10,
            _ => 0,
        };
        Facts {
            shader_model: model,
            wave_ops: o1.WaveOps.as_bool(),
            wave_lanes: (o1.WaveLaneCountMin, o1.WaveLaneCountMax),
            mesh: o7.MeshShaderTier != D3D12_MESH_SHADER_TIER_NOT_SUPPORTED && model >= 0x66,
            rt_tier,
            rt_hardware: rt_tier > 0 && !emulated_rt_card(vendor, name),
            vrs_tier: o6.VariableShadingRateTier.0 as u32,
            sampler_feedback: o7.SamplerFeedbackTier.0 != 0,
            upload_heaps: o16.GPUUploadHeapSupported.as_bool(),
            enhanced_barriers: o12.EnhancedBarriersSupported.as_bool(),
            typed_uav_loads: o.TypedUAVLoadAdditionalFormats.as_bool(),
            rovs: o.ROVsSupported.as_bool(),
            stencil_ref: o.PSSpecifiedStencilRefSupported.as_bool(),
            binding_tier: o.ResourceBindingTier.0 as u32,
            heap_tier: o.ResourceHeapTier.0 as u32,
            tiled_tier: o.TiledResourcesTier.0 as u32,
            root_1_1: root.is_some_and(|r| r.HighestVersion.0 >= D3D_ROOT_SIGNATURE_VERSION_1_1.0),
            depth_bounds: o2.DepthBoundsTestSupported.as_bool(),
            int64: o1.Int64ShaderOps.as_bool(),
            atomic64_typed: o9.AtomicInt64OnTypedResourceSupported.as_bool(),
            atomic64_heap: o11.AtomicInt64OnDescriptorHeapResourceSupported.as_bool(),
            dlss: dlss_card(vendor, name),
        }
    }

    /// These facts with what `DILIH_PRETEND_GPU=pascal` hides: a GTX 1080 Ti's lacks.
    pub(crate) fn into_pascal(self) -> Facts {
        Facts {
            mesh: false,
            rt_hardware: false,
            vrs_tier: 0,
            sampler_feedback: false,
            upload_heaps: false,
            enhanced_barriers: false,
            dlss: false,
            ..self
        }
    }

    /// One line of every feature.
    pub(crate) fn line(&self) -> String {
        let yes = |b: bool| if b { "yes" } else { "no" };
        format!(
            "host card features: shader model {}.{}, wave ops {} ({}-{} lanes), mesh shaders {}, ray tracing {} ({}), \
             variable-rate shading tier {}, sampler feedback {}, GPU upload heaps {}, enhanced barriers {}, typed UAV loads {}, \
             rasterizer-ordered views {}, stencil reference output {}, resource binding tier {}, resource heap tier {}, \
             tiled resources tier {}, root signature 1.1 {}, depth bounds {}, 64-bit integers {}, 64-bit atomics on textures {} \
             and in the heap {}, DLSS {}",
            self.shader_model >> 4,
            self.shader_model & 0xF,
            yes(self.wave_ops),
            self.wave_lanes.0,
            self.wave_lanes.1,
            yes(self.mesh),
            match self.rt_tier {
                11 => "tier 1.1",
                10 => "tier 1.0",
                _ => "none",
            },
            if self.rt_hardware { "hardware" } else if self.rt_tier > 0 { "the driver's emulation, or hidden" } else { "no hardware" },
            self.vrs_tier,
            yes(self.sampler_feedback),
            yes(self.upload_heaps),
            yes(self.enhanced_barriers),
            yes(self.typed_uav_loads),
            yes(self.rovs),
            yes(self.stencil_ref),
            self.binding_tier,
            self.heap_tier,
            self.tiled_tier,
            yes(self.root_1_1),
            yes(self.depth_bounds),
            yes(self.int64),
            yes(self.atomic64_typed),
            yes(self.atomic64_heap),
            yes(self.dlss),
        )
    }
}

/// What the layer does for each thing `f` lacks: "this card lacks X: Y", one a feature, in
/// the order that matters most; `mesh_fallback`: whether `DILIH_MESH_FALLBACK` lets the
/// fallback draw where mesh shaders are missing. Sampler feedback is not in it: the layer
/// does not use it.
pub(crate) fn lacks(f: &Facts, mesh_fallback: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut lack = |what: &str, instead: &str| out.push(format!("this card lacks {what}: {instead}"));
    if f.shader_model < 0x66 {
        lack(
            "shader model 6.6 (the translations' floor: descriptor heap indexing)",
            "the layer starts on another card if the PC has one; on this one most pipelines are refused (a newer driver may offer it)",
        );
    }
    if f.binding_tier < 3 {
        lack("resource binding tier 3 (descriptor heap indexing)", "most pipelines are refused");
    }
    if !f.mesh {
        lack(
            "mesh shaders",
            if mesh_fallback {
                "using the mesh fallback: each mesh draw as a compute pass that writes its vertices and primitives to a buffer, \
                 then a draw of that buffer (DILIH_MESH_FALLBACK; slower; its line every 600 frames counts them)"
            } else {
                "the mesh fallback is off (DILIH_MESH_FALLBACK=0): every mesh draw is dropped (most of the world)"
            },
        );
    }
    if !f.rt_hardware {
        lack(
            if f.rt_tier > 0 {
                "ray-tracing hardware (the DirectX Raytracing it reports is the driver's emulation on the shader cores, or hidden)"
            } else {
                "DirectX Raytracing"
            },
            "native ray tracing (DILIH_RT_NATIVE) is refused; RTX Off is the default (the launcher's RTX On on such a card is the \
             title's own ray casting, -Raycast: slow)",
        );
    }
    if !f.dlss {
        lack(
            "DLSS (an NVIDIA RTX card's)",
            "the title's own FidelityFX upscaling; no DLSS frame generation (FSR 3 frame generation: DILIH_FSR_FRAMEGEN=1, Series S)",
        );
    }
    if f.vrs_tier == 0 {
        lack("variable-rate shading", "full-rate shading everywhere (DILIH_VRS does nothing)");
    }
    if !f.upload_heaps {
        lack(
            "GPU upload heaps (card memory the CPU maps: Resizable BAR)",
            "copies through upload memory in the PC's (DILIH_REBAR, the heap mirror and the windows in card memory stay off)",
        );
    }
    if !f.enhanced_barriers {
        lack("enhanced barriers", "legacy resource barriers");
    }
    if !f.typed_uav_loads {
        lack("typed UAV loads of the additional formats", "programs that read such views get no pipeline (their draws are dropped)");
    }
    if !f.rovs {
        lack("rasterizer-ordered views", "programs that use them get no pipeline (their draws are dropped)");
    }
    if !f.stencil_ref {
        lack(
            "a pixel program's stencil reference output",
            // (Said at the start from the card's bit alone: no pipeline has been refused yet.)
            "a title pixel program that writes it would have its pipeline refused (then a \"host pipeline \
             refused\" line, its draws in \"whose pipeline's creation failed\")",
        );
    }
    if !(f.atomic64_typed && f.atomic64_heap) {
        lack(
            "64-bit atomics on textures",
            "the programs that use them (64-bit image atomics) get no pipeline (their passes are dropped)",
        );
    }
    if !f.int64 {
        lack("64-bit integer shader operations", "the programs that use them get no pipeline");
    }
    if !f.root_1_1 {
        lack("root signature 1.1", "no host pipeline at all: the layer's root signatures are 1.1");
    }
    if !f.depth_bounds {
        lack("the depth bounds test", "draws that ask for it pass at every depth");
    }
    if f.tiled_tier < 2 {
        lack("tiled resources tier 2", "the tiled pools (DILIH_TILED, the pool mirror) stay off");
    }
    out
}

/// Says, once, every feature the layer asks of `device` and what it lacks (with
/// `DILIH_PRETEND_GPU=pascal`, as a GTX 1080 Ti).
pub(crate) fn say(device: &ID3D12Device) {
    static SAID: OnceLock<()> = OnceLock::new();
    SAID.get_or_init(|| {
        let (vendor, name) = adapter_of(device).unwrap_or_default();
        let mut f = Facts::query(device, vendor, &name);
        if pretend_pascal() {
            f = f.into_pascal();
        }
        tracing::info!(card = %name, pretend = pretend_pascal(), "{}", f.line());
        let fallback = crate::meshfall::applies(crate::meshfall::mode_of(std::env::var("DILIH_MESH_FALLBACK").ok().as_deref()), false);
        for line in lacks(&f, fallback) {
            tracing::warn!("{line}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a GTX 1080 Ti reports by the vendors' tables (with the features not known for it
    /// taken as there).
    fn gtx_1080_ti() -> Facts {
        Facts {
            shader_model: 0x66,
            wave_ops: true,
            wave_lanes: (32, 32),
            mesh: false,
            rt_tier: 10,
            rt_hardware: false,
            vrs_tier: 0,
            sampler_feedback: false,
            upload_heaps: false,
            enhanced_barriers: true,
            typed_uav_loads: true,
            rovs: true,
            stencil_ref: true,
            binding_tier: 3,
            heap_tier: 1,
            tiled_tier: 3,
            root_1_1: true,
            depth_bounds: true,
            int64: true,
            atomic64_typed: true,
            atomic64_heap: true,
            dlss: false,
        }
    }

    #[test]
    fn the_switch_names_the_card() {
        assert_eq!(pretend_of(Some("pascal")), Some(Pretend::Pascal));
        assert_eq!(pretend_of(Some(" Pascal ")), Some(Pretend::Pascal));
        assert_eq!(pretend_of(Some("1080ti")), Some(Pretend::Pascal));
        assert_eq!(pretend_of(Some("")), None);
        assert_eq!(pretend_of(Some("turing")), None);
        assert_eq!(pretend_of(None), None);
    }

    #[test]
    fn rtx_names_run_dlss_and_trace_on_hardware() {
        for name in ["NVIDIA GeForce RTX 5080", "NVIDIA TITAN RTX", "Quadro RTX 4000", "NVIDIA RTX A4000"] {
            assert!(dlss_card(NVIDIA, name), "{name}");
            assert!(!emulated_rt_card(NVIDIA, name), "{name}");
        }
        for name in ["NVIDIA GeForce GTX 1080 Ti", "NVIDIA GeForce GTX 1660 SUPER", "NVIDIA TITAN Xp", "Quadro P5000"] {
            assert!(!dlss_card(NVIDIA, name), "{name}");
            assert!(emulated_rt_card(NVIDIA, name), "{name}");
        }
        assert!(!dlss_card(0x1002, "AMD Radeon RX 7900 XTX"));
        assert!(!emulated_rt_card(0x1002, "AMD Radeon RX 7900 XTX"), "AMD's ray tracing is the card's");
    }

    /// A GTX 1080 Ti is told the six ways round, in order, and nothing else.
    #[test]
    fn a_gtx_1080_ti_lacks_six_things() {
        let lines = lacks(&gtx_1080_ti().into_pascal(), true);
        let what: Vec<&str> = lines.iter().map(|l| l.split(':').next().unwrap_or("")).collect();
        assert_eq!(
            what,
            [
                "this card lacks mesh shaders",
                "this card lacks ray-tracing hardware (the DirectX Raytracing it reports is the driver's emulation on the shader cores, or hidden)",
                "this card lacks DLSS (an NVIDIA RTX card's)",
                "this card lacks variable-rate shading",
                "this card lacks GPU upload heaps (card memory the CPU maps",
                "this card lacks enhanced barriers",
            ]
        );
        assert!(lines[0].contains("using the mesh fallback"));
        let off = lacks(&gtx_1080_ti(), false);
        assert!(off[0].contains("every mesh draw is dropped"), "{off:?}");
    }

    /// This PC's card with everything (an RTX 5080) is told nothing; as a GTX 1080 Ti, what
    /// the switch hides.
    #[test]
    fn the_switch_hides_what_a_gtx_1080_ti_lacks() {
        let rtx = Facts { mesh: true, rt_tier: 11, rt_hardware: true, vrs_tier: 2, sampler_feedback: true, upload_heaps: true, dlss: true, ..gtx_1080_ti() };
        assert!(lacks(&rtx, true).is_empty(), "{:?}", lacks(&rtx, true));
        assert_eq!(lacks(&rtx.clone().into_pascal(), true), lacks(&gtx_1080_ti().into_pascal(), true));
        let p = rtx.into_pascal();
        assert!(!p.mesh && !p.rt_hardware && !p.dlss && !p.upload_heaps && !p.enhanced_barriers && p.vrs_tier == 0);
        assert_eq!(p.shader_model, 0x66, "the rest as the card's");
    }

    /// A card that lacks the floor is told so first.
    #[test]
    fn missing_floors_come_first() {
        let old = Facts { shader_model: 0x65, binding_tier: 2, root_1_1: false, ..gtx_1080_ti() };
        let lines = lacks(&old, true);
        assert!(lines[0].starts_with("this card lacks shader model 6.6"), "{lines:?}");
        assert!(lines[1].starts_with("this card lacks resource binding tier 3"), "{lines:?}");
        assert!(lines.iter().any(|l| l.starts_with("this card lacks root signature 1.1")));
    }

    /// An 11 GB card's budget is the low-VRAM profile's low tier.
    #[test]
    fn an_11_gb_budget_is_the_low_tier() {
        use crate::lowvram::{Mode, Tier, tier_of};
        assert_eq!(tier_of(Some(PASCAL_BUDGET_MB), Mode::Auto), Tier::Low);
    }
}
