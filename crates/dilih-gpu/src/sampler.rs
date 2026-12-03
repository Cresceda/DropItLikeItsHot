//! Samplers as the host describes them, from the console's sampler
//! description (`CreateSamplerX`), which names the hardware's sampler
//! fields. (Immediate samplers in shader code come decoded with the
//! translation.)

use windows::Win32::Graphics::Direct3D12::*;

/// The fields both forms share.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fields {
    /// Point 0, bilinear 1, anisotropic point 2, anisotropic bilinear 3.
    mag: u32,
    min: u32,
    /// None 0, point 1, linear 2.
    mip: u32,
    /// Plain 0, minimum 1, maximum 2.
    mode: u32,
    /// Host address modes.
    address: [u32; 3],
    anisotropy: u32,
    /// Host comparison function.
    compare: u32,
    min_lod: f32,
    max_lod: f32,
    bias: f32,
    border: [f32; 4],
}

impl Fields {
    /// `point_mips`: an anisotropic sampler whose console mip filter is not linear filters
    /// with point mips on the host as on the console ([`console_for`]), where else it takes
    /// linear mips.
    fn host(&self, point_mips: bool) -> D3D12_SAMPLER_DESC {
        let linear = |f: u32| u32::from(f == 1 || f == 3);
        let aniso = self.mag >= 2 || self.min >= 2;
        // The console compares when the instruction says so, with the
        // sampler's function; the host needs a comparison sampler for that.
        // A sampler given a real test (less ... greater-or-equal) is one;
        // never, always and none are plain samplers.
        const LESS: u32 = 2;
        const GREATER_EQUAL: u32 = 7;
        let compares = (LESS..=GREATER_EQUAL).contains(&self.compare);
        let reduction = match self.mode {
            1 => 2,
            2 => 3,
            _ => u32::from(compares),
        };
        let filter = if aniso {
            // D3D12_FILTER_ANISOTROPIC (linear mips), or ..._MIN_MAG_ANISOTROPIC_MIP_POINT
            if point_mips && self.mip != 2 { 0x54 } else { 0x55 }
        } else {
            linear(self.min) << 4 | linear(self.mag) << 2 | u32::from(self.mip == 2)
        };
        let min_lod = finite_lod(self.min_lod, 0.0);
        // Without a mip filter the console clamps sampling to `min_lod`.
        let max_lod = if self.mip == 0 {
            min_lod
        } else {
            finite_lod(self.max_lod, min_lod).max(min_lod)
        };
        D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER((reduction << 7 | filter) as i32),
            AddressU: address_mode(self.address[0]),
            AddressV: address_mode(self.address[1]),
            AddressW: address_mode(self.address[2]),
            MipLODBias: if self.bias.is_nan() {
                0.0
            } else {
                self.bias
                    .clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX)
            },
            MaxAnisotropy: if aniso {
                self.anisotropy.clamp(1, 16)
            } else {
                1
            },
            ComparisonFunc: if reduction == 1 {
                D3D12_COMPARISON_FUNC(self.compare as i32)
            } else {
                D3D12_COMPARISON_FUNC_NEVER
            },
            BorderColor: self.border,
            MinLOD: min_lod,
            MaxLOD: max_lod,
        }
    }
}

/// Maps a console address mode (`1..=5`) to host D3D12, falling back to `CLAMP`.
fn address_mode(mode: u32) -> D3D12_TEXTURE_ADDRESS_MODE {
    match mode {
        1..=5 => D3D12_TEXTURE_ADDRESS_MODE(mode as i32),
        _ => D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
    }
}

/// A sampler description the title wrote in the host's own layout (the plain
/// `CreateSampler`), held to what the host accepts, as [`console`] holds the
/// console's: address modes outside the host's five clamp, a NaN bias is 0
/// and any bias stays in the host's range, LOD bounds are finite and ordered,
/// and an anisotropic filter asks for 1 to 16 samples. Such descriptions
/// went to the driver as written; one with a console-only address mode, a NaN
/// bound or an anisotropy past 16 is outside what D3D12 defines, and what a
/// driver makes of it differs by vendor. Valid descriptions are unchanged.
pub(crate) fn bounded(mut desc: D3D12_SAMPLER_DESC) -> D3D12_SAMPLER_DESC {
    let mode = |m: D3D12_TEXTURE_ADDRESS_MODE| address_mode(u32::try_from(m.0).unwrap_or(0));
    desc.AddressU = mode(desc.AddressU);
    desc.AddressV = mode(desc.AddressV);
    desc.AddressW = mode(desc.AddressW);
    desc.MipLODBias = if desc.MipLODBias.is_nan() {
        0.0
    } else {
        desc.MipLODBias.clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX)
    };
    desc.MinLOD = finite_lod(desc.MinLOD, 0.0);
    desc.MaxLOD = finite_lod(desc.MaxLOD, desc.MinLOD).max(desc.MinLOD);
    // Anisotropic filters: 0x55, or 0x54 with point mips; the reduction
    // (comparison, minimum, maximum) sits in the bits above.
    if matches!(desc.Filter.0 & 0x7f, 0x54 | 0x55) {
        desc.MaxAnisotropy = desc.MaxAnisotropy.clamp(1, 16);
    }
    desc
}

/// Sanitizes an LOD bound for D3D12, substituting `fallback` for `NaN` and clamping infinities.
fn finite_lod(value: f32, fallback: f32) -> f32 {
    if value.is_nan() {
        fallback
    } else {
        value.clamp(-D3D12_FLOAT32_MAX, D3D12_FLOAT32_MAX)
    }
}

/// The console's sampler description (27 words): flags, magnification,
/// minification, mip and depth filters, filter mode, three address modes,
/// minimum and maximum LOD, LOD bias, secondary bias, anisotropy, its bias
/// and threshold, comparison, border color, then tuning words.
#[cfg(test)]
pub(crate) fn console(words: &[u32; 27]) -> D3D12_SAMPLER_DESC {
    decode(words).host(false)
}

/// The host's sampler for the console's description `words` (see `console`), made on
/// `device`. With `DILIH_CONSOLE_SAMPLERS` (on by default; `=0` turns it off): an anisotropic sampler filters its mips as the console's says, by the nearest
/// level where the console takes point mips, where the device can
/// (`D3D12_OPTIONS19.AnisoFilterWithPointMipSupported`). Without the switch, or on a device
/// without it, anisotropic samplers take linear mips as before. (The shaders' immediate
/// samplers already do this wherever the device can: `StaticSampler::filter_for_host`.)
pub(crate) fn console_for(words: &[u32; 27], device: &ID3D12Device) -> D3D12_SAMPLER_DESC {
    decode(words).host(console_point_mips(device))
}

/// Whether [`console_for`] gives point mips: the switch, and the device's answer (asked
/// once, of the first device).
fn console_point_mips(device: &ID3D12Device) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        if std::env::var_os("DILIH_CONSOLE_SAMPLERS").is_some_and(|v| v == "0") {
            return false;
        }
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
        // SAFETY: the query writes the structure of the size given. A runtime that predates
        // OPTIONS19 refuses it: no support.
        let can = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS19,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            )
        }
        .is_ok()
            && options.AnisoFilterWithPointMipSupported.as_bool();
        if can {
            tracing::info!("DILIH_CONSOLE_SAMPLERS: anisotropic samplers take point mips where the console's do");
        } else {
            tracing::warn!("DILIH_CONSOLE_SAMPLERS: the device has no anisotropic filter with point mips; linear mips as before");
        }
        can
    })
}

/// The fields of the console's sampler description (see `console`).
fn decode(words: &[u32; 27]) -> Fields {
    let f = |i: usize| f32::from_bits(words[i]);
    Fields {
        mag: words[1],
        min: words[2],
        mip: words[3],
        mode: words[5],
        address: [words[6], words[7], words[8]],
        min_lod: f(9),
        max_lod: f(10),
        bias: f(11),
        anisotropy: words[13],
        compare: words[16],
        border: [f(17), f(18), f(19), f(20)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_descriptions_decode() {
        let mut w = [0u32; 27];
        w[1] = 1; // bilinear magnification
        w[2] = 0; // point minification
        w[3] = 2; // linear mips
        w[6..9].copy_from_slice(&[3, 3, 3]);
        w[10] = 1000.0f32.to_bits();
        let d = console(&w);
        assert_eq!(d.Filter.0, 0x5, "min point, mag and mip linear");
        assert_eq!(d.AddressW, D3D12_TEXTURE_ADDRESS_MODE_CLAMP);
        assert_eq!(d.MaxLOD, 1000.0);
        // A less-or-equal test makes a comparison sampler; never does not.
        w[16] = 4;
        assert_eq!(console(&w).Filter.0, 0x85);
        assert_eq!(console(&w).ComparisonFunc, D3D12_COMPARISON_FUNC_LESS_EQUAL);
        w[16] = 1;
        assert_eq!(console(&w).Filter.0, 0x5);
    }

    #[test]
    fn anisotropic_point_mips_only_when_asked_and_not_linear() {
        let mut w = [0u32; 27];
        w[1] = 3; // anisotropic bilinear magnification
        w[2] = 3;
        w[13] = 8;
        for (mip, asked, filter) in [(1, false, 0x55), (1, true, 0x54), (0, true, 0x54), (2, true, 0x55)] {
            w[3] = mip;
            assert_eq!(decode(&w).host(asked).Filter.0, filter, "mip {mip}, point mips {asked}");
        }
        // a comparison sampler keeps its reduction bits
        w[3] = 1;
        w[16] = 4;
        assert_eq!(decode(&w).host(true).Filter.0, 0xD4);
        assert_eq!(console(&w).Filter.0, 0xD5);
    }

    #[test]
    fn mip_none_clamps_to_min_lod_and_inverted_lod_range_clamps() {
        let mut w = [0u32; 27];
        w[3] = 0; // mip none
        w[9] = 3.0f32.to_bits();
        w[10] = 8.0f32.to_bits();
        let d = console(&w);
        assert_eq!((d.MinLOD, d.MaxLOD), (3.0, 3.0));

        w[9] = f32::NAN.to_bits();
        w[10] = 8.0f32.to_bits();
        let d = console(&w);
        assert_eq!((d.MinLOD, d.MaxLOD), (0.0, 0.0));

        w[9] = f32::INFINITY.to_bits();
        w[10] = 8.0f32.to_bits();
        let d = console(&w);
        assert_eq!((d.MinLOD, d.MaxLOD), (D3D12_FLOAT32_MAX, D3D12_FLOAT32_MAX));

        w[3] = 2; // linear mips
        w[9] = 4.0f32.to_bits();
        w[10] = 1.0f32.to_bits();
        let d = console(&w);
        assert_eq!((d.MinLOD, d.MaxLOD), (4.0, 4.0));

        w[9] = f32::NAN.to_bits();
        w[10] = f32::INFINITY.to_bits();
        let d = console(&w);
        assert_eq!((d.MinLOD, d.MaxLOD), (0.0, D3D12_FLOAT32_MAX));

        w[9] = 2.5f32.to_bits();
        w[10] = f32::NAN.to_bits();
        let d = console(&w);
        assert_eq!((d.MinLOD, d.MaxLOD), (2.5, 2.5));

        w[9] = f32::NEG_INFINITY.to_bits();
        w[10] = f32::NEG_INFINITY.to_bits();
        let d = console(&w);
        assert_eq!(
            (d.MinLOD, d.MaxLOD),
            (-D3D12_FLOAT32_MAX, -D3D12_FLOAT32_MAX)
        );
    }

    #[test]
    fn bias_address_and_comparison_stay_in_host_bounds() {
        let mut w = [0u32; 27];
        w[6..9].copy_from_slice(&[0, 6, 3]);
        w[11] = 24.0f32.to_bits();
        w[16] = 99;
        let d = console(&w);
        assert_eq!(d.MipLODBias, D3D12_MIP_LOD_BIAS_MAX);
        assert_eq!(
            [d.AddressU, d.AddressV, d.AddressW],
            [D3D12_TEXTURE_ADDRESS_MODE_CLAMP; 3]
        );
        assert_eq!(d.ComparisonFunc, D3D12_COMPARISON_FUNC_NEVER);

        w[11] = (-24.0f32).to_bits();
        w[5] = 1; // minimum reduction
        w[16] = 4; // less-or-equal, ignored when reduction != 1
        let d = console(&w);
        assert_eq!(d.MipLODBias, D3D12_MIP_LOD_BIAS_MIN);
        assert_eq!(d.ComparisonFunc, D3D12_COMPARISON_FUNC_NEVER);

        w[11] = f32::NAN.to_bits();
        w[5] = 0; // plain mode, reduction == 1 from compare == 4
        w[6..9].copy_from_slice(&[1, 4, 5]);
        w[16] = 4;
        let d = console(&w);
        assert_eq!(d.MipLODBias, 0.0);
        assert_eq!(
            [d.AddressU, d.AddressV, d.AddressW],
            [
                D3D12_TEXTURE_ADDRESS_MODE_WRAP,
                D3D12_TEXTURE_ADDRESS_MODE_BORDER,
                D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE,
            ]
        );
        assert_eq!(d.ComparisonFunc, D3D12_COMPARISON_FUNC_LESS_EQUAL);
    }

    #[test]
    fn host_layout_descriptions_are_held_to_the_hosts_bounds() {
        let valid = D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER(0x15),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_MIRROR,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_BORDER,
            MipLODBias: -1.5,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            BorderColor: [0.0; 4],
            MinLOD: 0.0,
            MaxLOD: 13.0,
        };
        let same = bounded(valid);
        assert_eq!(
            (same.Filter, same.AddressU, same.AddressV, same.AddressW, same.MipLODBias, same.MaxAnisotropy, same.MinLOD, same.MaxLOD),
            (valid.Filter, valid.AddressU, valid.AddressV, valid.AddressW, valid.MipLODBias, valid.MaxAnisotropy, valid.MinLOD, valid.MaxLOD),
            "a valid description is left alone"
        );
        let wild = D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER(0x80 | 0x55),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE(7),
            AddressV: D3D12_TEXTURE_ADDRESS_MODE(0),
            AddressW: D3D12_TEXTURE_ADDRESS_MODE(-1),
            MipLODBias: f32::NAN,
            MaxAnisotropy: 64,
            MinLOD: f32::NAN,
            MaxLOD: -4.0,
            ..valid
        };
        let held = bounded(wild);
        assert_eq!([held.AddressU, held.AddressV, held.AddressW], [D3D12_TEXTURE_ADDRESS_MODE_CLAMP; 3]);
        assert_eq!(held.MipLODBias, 0.0);
        assert_eq!(held.MaxAnisotropy, 16);
        assert_eq!((held.MinLOD, held.MaxLOD), (0.0, 0.0));
        let none = bounded(D3D12_SAMPLER_DESC { MaxAnisotropy: 0, ..wild });
        assert_eq!(none.MaxAnisotropy, 1, "an anisotropic filter samples at least once");
    }
}
