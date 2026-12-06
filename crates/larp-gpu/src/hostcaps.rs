//! The device features the translations use. A card without one of them
//! refuses every pipeline whose program uses it (the driver answers
//! `E_INVALIDARG`), so the start's "host GPU" line (`crate::vendor`) names
//! what is missing instead of leaving a refused pipeline to be explained
//! later. The narrowest wave also goes to the translator
//! (`larp_shader::emit::set_host_min_wave`): where every wave has one size,
//! the retry after a refusal leaves the wave-size pin out
//! (`crate::pipeline::host`).

use windows::Win32::Graphics::Direct3D12::*;

/// The device features the translated programs use, as the device says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Caps {
    /// Shader model 6.6 or later (`createHandleFromHeap`, `WaveSize`).
    pub sm66: bool,
    /// Resource binding tier 3: heaps indexed from shaders.
    pub binding_tier3: bool,
    /// 64-bit integers in shaders.
    pub int64: bool,
    /// Wave operations.
    pub wave_ops: bool,
    /// Typed unordered-access loads of the additional formats.
    pub typed_uav_loads: bool,
    /// The narrowest and widest wave.
    pub waves: (u32, u32),
}

impl Caps {
    /// The device's answers; a query that fails leaves its features off.
    pub(crate) fn of(device: &ID3D12Device) -> Caps {
        let mut caps = Caps::default();
        let mut model = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        // SAFETY: feature structures of the asked kinds and sizes.
        unsafe {
            if device
                .CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut model).cast(), size_of_val(&model) as u32)
                .is_ok()
            {
                caps.sm66 = model.HighestShaderModel.0 >= D3D_SHADER_MODEL_6_6.0;
            }
            if device
                .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut o).cast(), size_of_val(&o) as u32)
                .is_ok()
            {
                caps.binding_tier3 = o.ResourceBindingTier.0 >= D3D12_RESOURCE_BINDING_TIER_3.0;
                caps.typed_uav_loads = o.TypedUAVLoadAdditionalFormats.as_bool();
            }
            if device
                .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32)
                .is_ok()
            {
                caps.int64 = o1.Int64ShaderOps.as_bool();
                caps.wave_ops = o1.WaveOps.as_bool();
                caps.waves = (o1.WaveLaneCountMin, o1.WaveLaneCountMax);
            }
        }
        caps
    }

    /// The features the translations use that the device lacks.
    pub(crate) fn missing(&self) -> Vec<&'static str> {
        [
            (self.sm66, "shader model 6.6"),
            (self.binding_tier3, "resource binding tier 3 (heaps indexed from shaders)"),
            (self.int64, "64-bit integer shader operations"),
            (self.wave_ops, "wave operations"),
            (self.typed_uav_loads, "typed unordered-access loads of additional formats"),
        ]
        .into_iter()
        .filter(|(has, _)| !has)
        .map(|(_, what)| what)
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_with_everything_misses_nothing() {
        let all = Caps {
            sm66: true,
            binding_tier3: true,
            int64: true,
            wave_ops: true,
            typed_uav_loads: true,
            waves: (32, 32),
        };
        assert!(all.missing().is_empty());
        let old = Caps { sm66: false, int64: false, ..all };
        assert_eq!(old.missing(), ["shader model 6.6", "64-bit integer shader operations"]);
        assert_eq!(Caps::default().missing().len(), 5);
    }
}
