//! Texture filtering past the console's, as taste options (both off unless set).
//!
//! The title describes every sampler itself. Those of its surface textures ask for anisotropic
//! filtering with 4 or 8 samples (the console's budget); its lookups of data (shadow
//! comparisons, colour tables, noise, depth pyramids, screen-sized buffers) ask for point or
//! plain linear filtering. A PC card has room for more on the first kind. The second kind must
//! read exactly what the title wrote, so nothing here touches a sampler that is not for surface
//! textures ([`kind`]).
//!
//! - `DILIH_ANISO=<n>[,tiled]` (`n` 2 to 16; unset, 0 or 1: the title's own): samplers the
//!   title made anisotropic take at least `n` samples, never fewer than the title asks. With
//!   `,tiled`, the trilinear samplers of tiling textures (wrap or mirror on both axes, more
//!   than one level, no comparison) become anisotropic with `n` samples too: the title filters
//!   some surface textures (detail, normal and tint maps) that way. A sampler that clamps is
//!   left alone even then: page atlases, screen buffers and tables clamp.
//! - `DILIH_LOD_BIAS=<bias>` (-3 to 3; unset or 0: the title's own): added to the LOD bias of
//!   the same samplers, the anisotropic ones and, with `DILIH_ANISO=<n>,tiled`, the tiled
//!   trilinear ones. Below 0 a finer level is sampled: sharper surfaces, and shimmer where the
//!   title's temporal pass cannot settle it. A program that names its level itself gets the
//!   bias on top of it, which is why samplers of data are never given one.
//!
//! Where: the samplers the title makes in its sampler heap (`crate::descriptor::host`), and the
//! immediate samplers of its shaders, which are static samplers of our root signatures
//! (`crate::pipeline::host`). Neither changes a shader's translation, so the shader cache is
//! not keyed by these switches; a root signature with other static samplers is another pipeline
//! to the pipeline library (a pipeline's name there holds its root signature), so a pipeline
//! made with one setting is never loaded with another. The pipeline warm-up's list of what it
//! has made is kept apart by the settings too ([`key`], `crate::pipeline::known::fingerprint`),
//! so the pipelines whose samplers changed are compiled before the first run with them, not
//! during it.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;

/// What the switches ask for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Set {
    /// The least samples an anisotropic sampler takes (1: the title's own).
    pub(crate) aniso: u32,
    /// Tiling trilinear samplers too.
    pub(crate) tiled: bool,
    /// Added to the LOD bias (0: nothing).
    pub(crate) bias: f32,
}

impl Set {
    /// Whether no sampler is changed.
    pub(crate) fn is_off(&self) -> bool {
        self.aniso <= 1 && self.bias == 0.0
    }
}

/// The most the bias is, either way.
const BIAS_MOST: f32 = 3.0;

/// [`Set`] from the texts of `DILIH_ANISO` and `DILIH_LOD_BIAS`. Pure, for testing.
pub(crate) fn parse(aniso: Option<&str>, bias: Option<&str>) -> Set {
    let mut set = Set { aniso: 1, tiled: false, bias: 0.0 };
    if let Some(text) = aniso {
        let mut parts = text.split(',').map(str::trim);
        // (`16x` is how the count is usually written.)
        let count = parts.next().map(|n| n.trim_end_matches(['x', 'X'])).and_then(|n| n.parse::<u32>().ok());
        if let Some(n) = count {
            set.aniso = n.clamp(1, 16);
            set.tiled = parts.any(|p| p.eq_ignore_ascii_case("tiled"));
        }
    }
    if let Some(v) = bias.and_then(|t| t.trim().parse::<f32>().ok()).filter(|v| v.is_finite()) {
        set.bias = v.clamp(-BIAS_MOST, BIAS_MOST);
    }
    set
}

/// The switches, read once (and said once when they change anything).
pub(crate) fn set() -> &'static Set {
    static SET: OnceLock<Set> = OnceLock::new();
    SET.get_or_init(|| {
        let var = |name: &str| std::env::var(name).ok();
        let set = parse(var("DILIH_ANISO").as_deref(), var("DILIH_LOD_BIAS").as_deref());
        if !set.is_off() {
            tracing::info!(
                samples = set.aniso,
                tiled = set.tiled,
                bias = set.bias,
                "texture filtering past the title's own (DILIH_ANISO, DILIH_LOD_BIAS): its anisotropic samplers take at least \
                 that many samples and that LOD bias more{}; samplers of data are left as they are",
                if set.tiled { ", its trilinear samplers of tiling textures too" } else { "" }
            );
        }
        set
    })
}

/// What tells the pipelines made with `set` from those made with another: nothing when it
/// changes no sampler (every run without the switches keeps what it had). Pure, for testing.
pub(crate) fn key_of(set: &Set) -> Vec<u8> {
    if set.is_off() {
        return Vec::new();
    }
    let mut key = b"texture filtering:".to_vec();
    key.extend_from_slice(&set.aniso.to_le_bytes());
    key.push(u8::from(set.tiled));
    key.extend_from_slice(&set.bias.to_bits().to_le_bytes());
    key
}

/// [`key_of`] the switches as set.
pub(crate) fn key() -> Vec<u8> {
    key_of(set())
}

/// The part of a sampler's state the rules read and write, in D3D12's values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct State {
    pub(crate) filter: i32,
    /// U and V (W is not read: flat textures do not use it).
    pub(crate) address: [i32; 2],
    pub(crate) bias: f32,
    pub(crate) aniso: u32,
    pub(crate) min_lod: f32,
    pub(crate) max_lod: f32,
}

/// What a sampler is for, as far as its state tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The title made it anisotropic: a surface texture's.
    Anisotropic,
    /// Trilinear over a tiling texture with more than one level: most likely a surface
    /// texture's (only with `,tiled`).
    Tiled,
    /// Anything else: left exactly as the title wrote it.
    Other,
}

/// `D3D12_FILTER`: bit 0 linear mips, bit 2 linear magnification, bit 4 linear minification,
/// bit 6 anisotropic; bits 7 and 8 the reduction (0 none, 1 comparison, 2 minimum, 3 maximum).
const ANISOTROPIC: i32 = 0x55;
const ANISOTROPIC_POINT_MIPS: i32 = 0x54;
const TRILINEAR: i32 = 0x15;

/// [`Kind`] of a sampler. A reduction (shadow comparisons, minimum and maximum filters of
/// depth pyramids) is never a surface texture's, whatever its filter.
pub(crate) fn kind(s: &State) -> Kind {
    if (s.filter >> 7) & 3 != 0 {
        return Kind::Other;
    }
    let tiles = |a: i32| a == D3D12_TEXTURE_ADDRESS_MODE_WRAP.0 || a == D3D12_TEXTURE_ADDRESS_MODE_MIRROR.0;
    match s.filter & 0x7f {
        ANISOTROPIC | ANISOTROPIC_POINT_MIPS => Kind::Anisotropic,
        TRILINEAR if tiles(s.address[0]) && tiles(s.address[1]) && s.max_lod > s.min_lod => Kind::Tiled,
        _ => Kind::Other,
    }
}

/// `s` as `set` asks. Pure, for testing.
pub(crate) fn apply(set: &Set, s: State) -> State {
    if set.is_off() {
        return s;
    }
    let biased = |bias: f32| {
        if set.bias == 0.0 { bias } else { (bias + set.bias).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX) }
    };
    match kind(&s) {
        // The filter stays (point mips where the title has them), only the count rises.
        Kind::Anisotropic => State { aniso: s.aniso.max(set.aniso).clamp(1, 16), bias: biased(s.bias), ..s },
        Kind::Tiled if set.tiled => {
            let (filter, aniso) = if set.aniso > 1 { (ANISOTROPIC, set.aniso) } else { (s.filter, s.aniso) };
            State { filter, aniso, bias: biased(s.bias), ..s }
        }
        Kind::Tiled | Kind::Other => s,
    }
}

/// Samplers changed since the start: the heap's, the root signatures' static ones.
static CHANGED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Counts a changed sampler and says the counts when one of them reaches 1, 10, 100, ...
fn changed(which: usize, before: &State, after: &State) {
    let n = CHANGED[which].fetch_add(1, Ordering::Relaxed) + 1;
    let mut power = n;
    while power >= 10 && power.is_multiple_of(10) {
        power /= 10;
    }
    if power == 1 {
        tracing::info!(
            heap = CHANGED[0].load(Ordering::Relaxed),
            fixed = CHANGED[1].load(Ordering::Relaxed),
            filter = format_args!("{:#x} -> {:#x}", before.filter, after.filter),
            samples = format_args!("{} -> {}", before.aniso, after.aniso),
            bias = format_args!("{} -> {}", before.bias, after.bias),
            "texture filtering: samplers changed so far (the title's heap samplers, its shaders' immediate ones), the last one"
        );
    }
}

/// A sampler of the title's sampler heap as `set` asks.
fn heap_with(set: &Set, desc: D3D12_SAMPLER_DESC) -> D3D12_SAMPLER_DESC {
    let before = State {
        filter: desc.Filter.0,
        address: [desc.AddressU.0, desc.AddressV.0],
        bias: desc.MipLODBias,
        aniso: desc.MaxAnisotropy,
        min_lod: desc.MinLOD,
        max_lod: desc.MaxLOD,
    };
    let after = apply(set, before);
    if after == before {
        return desc;
    }
    changed(0, &before, &after);
    D3D12_SAMPLER_DESC { Filter: D3D12_FILTER(after.filter), MipLODBias: after.bias, MaxAnisotropy: after.aniso, ..desc }
}

/// An immediate sampler of a shader (a static sampler of our root signature) as `set` asks.
fn fixed_with(set: &Set, desc: D3D12_STATIC_SAMPLER_DESC) -> D3D12_STATIC_SAMPLER_DESC {
    let before = State {
        filter: desc.Filter.0,
        address: [desc.AddressU.0, desc.AddressV.0],
        bias: desc.MipLODBias,
        aniso: desc.MaxAnisotropy,
        min_lod: desc.MinLOD,
        max_lod: desc.MaxLOD,
    };
    let after = apply(set, before);
    if after == before {
        return desc;
    }
    changed(1, &before, &after);
    D3D12_STATIC_SAMPLER_DESC { Filter: D3D12_FILTER(after.filter), MipLODBias: after.bias, MaxAnisotropy: after.aniso, ..desc }
}

/// The host's description of a sampler in the title's sampler heap, as the switches ask
/// (unchanged without them).
pub(crate) fn heap(desc: D3D12_SAMPLER_DESC) -> D3D12_SAMPLER_DESC {
    let set = set();
    if set.is_off() { desc } else { heap_with(set, desc) }
}

/// The host's description of a shader's immediate sampler, as the switches ask (unchanged
/// without them).
pub(crate) fn fixed(desc: D3D12_STATIC_SAMPLER_DESC) -> D3D12_STATIC_SAMPLER_DESC {
    let set = set();
    if set.is_off() { desc } else { fixed_with(set, desc) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WRAP: i32 = 1;
    const MIRROR: i32 = 2;
    const CLAMP: i32 = 3;

    fn state(filter: i32, address: i32, aniso: u32) -> State {
        State { filter, address: [address; 2], bias: 0.0, aniso, min_lod: 0.0, max_lod: 12.0 }
    }

    #[test]
    fn the_switches_read() {
        let off = Set { aniso: 1, tiled: false, bias: 0.0 };
        assert_eq!(parse(None, None), off);
        assert!(parse(None, None).is_off());
        for text in ["", "0", "1", "off", "x", "-4", "tiled", "1.5"] {
            assert!(parse(Some(text), None).is_off(), "{text:?}");
        }
        assert_eq!(parse(Some("16"), None), Set { aniso: 16, ..off });
        assert_eq!(parse(Some(" 8x "), None), Set { aniso: 8, ..off });
        assert_eq!(parse(Some("16X,Tiled"), None), Set { aniso: 16, tiled: true, ..off });
        assert_eq!(parse(Some("4, tiled"), None), Set { aniso: 4, tiled: true, ..off });
        // Never past what the host takes.
        assert_eq!(parse(Some("64"), None).aniso, 16);
        // The count alone at 1 with `tiled`: only who gets the bias changes.
        assert_eq!(parse(Some("1,tiled"), Some("-0.5")), Set { aniso: 1, tiled: true, bias: -0.5 });
        assert!(parse(Some("1,tiled"), None).is_off());
        assert_eq!(parse(None, Some(" -0.75 ")).bias, -0.75);
        assert_eq!(parse(None, Some("-9")).bias, -3.0);
        assert_eq!(parse(None, Some("9")).bias, 3.0);
        for text in ["", "nan", "inf", "sharp"] {
            assert_eq!(parse(None, Some(text)).bias, 0.0, "{text:?}");
        }
        assert!(!parse(None, Some("-0.5")).is_off());
    }

    #[test]
    fn pipelines_made_with_other_settings_are_kept_apart() {
        // Nothing without the switches: the lists of every other run stay as they are.
        assert!(key_of(&parse(None, None)).is_empty());
        assert!(key_of(&parse(Some("1,tiled"), None)).is_empty());
        let keys = [
            key_of(&parse(Some("16"), None)),
            key_of(&parse(Some("8"), None)),
            key_of(&parse(Some("16,tiled"), None)),
            key_of(&parse(Some("16"), Some("-0.5"))),
            key_of(&parse(None, Some("-0.5"))),
            key_of(&parse(Some("1,tiled"), Some("-0.5"))),
        ];
        for (i, a) in keys.iter().enumerate() {
            assert!(!a.is_empty());
            for b in &keys[i + 1..] {
                assert_ne!(a, b);
            }
        }
        // The same settings, the same key, however they were written.
        assert_eq!(key_of(&parse(Some(" 16x , TILED"), Some("-0.50"))), key_of(&parse(Some("16,tiled"), Some("-0.5"))));
    }

    #[test]
    fn only_surface_samplers_are_named() {
        // The title's anisotropic samplers, linear or point mips, wrapping or clamping.
        assert_eq!(kind(&state(0x55, WRAP, 4)), Kind::Anisotropic);
        assert_eq!(kind(&state(0x55, CLAMP, 8)), Kind::Anisotropic);
        assert_eq!(kind(&state(0x54, WRAP, 4)), Kind::Anisotropic);
        // Trilinear over a tiling texture.
        assert_eq!(kind(&state(0x15, WRAP, 1)), Kind::Tiled);
        assert_eq!(kind(&state(0x15, MIRROR, 1)), Kind::Tiled);
        assert_eq!(kind(&State { address: [WRAP, MIRROR], ..state(0x15, WRAP, 1) }), Kind::Tiled);
        // Not when it clamps on either axis (atlases, screen buffers, tables), ...
        assert_eq!(kind(&state(0x15, CLAMP, 1)), Kind::Other);
        assert_eq!(kind(&State { address: [WRAP, CLAMP], ..state(0x15, WRAP, 1) }), Kind::Other);
        assert_eq!(kind(&State { address: [4, 4], ..state(0x15, WRAP, 1) }), Kind::Other);
        // ... nor with one level only (no mips to choose between: a lookup).
        assert_eq!(kind(&State { max_lod: 0.0, ..state(0x15, WRAP, 1) }), Kind::Other);
        assert_eq!(kind(&State { min_lod: 3.0, max_lod: 3.0, ..state(0x15, WRAP, 1) }), Kind::Other);
        // Point and bilinear samplers are lookups of data.
        for filter in [0x00, 0x01, 0x04, 0x05, 0x10, 0x11, 0x14] {
            assert_eq!(kind(&state(filter, WRAP, 1)), Kind::Other, "{filter:#x}");
        }
        // Comparisons, minimum and maximum filters: never, whatever the filter under them.
        for reduction in [0x80, 0x100, 0x180] {
            for filter in [0x15, 0x54, 0x55] {
                assert_eq!(kind(&state(reduction | filter, WRAP, 16)), Kind::Other, "{:#x}", reduction | filter);
            }
        }
    }

    #[test]
    fn anisotropic_samplers_take_more_samples_never_fewer() {
        let set = parse(Some("16"), None);
        assert_eq!(apply(&set, state(0x55, WRAP, 4)), state(0x55, WRAP, 16));
        // Point mips stay point mips.
        assert_eq!(apply(&set, state(0x54, CLAMP, 8)), state(0x54, CLAMP, 16));
        // The title's own count where it is higher.
        let four = parse(Some("4"), None);
        assert_eq!(apply(&four, state(0x55, WRAP, 8)), state(0x55, WRAP, 8));
        assert_eq!(apply(&four, state(0x55, WRAP, 2)), state(0x55, WRAP, 4));
        // Without `tiled` a trilinear sampler is left alone; nothing else ever changes.
        for other in [state(0x15, WRAP, 1), state(0x15, CLAMP, 1), state(0x14, WRAP, 1), state(0x00, CLAMP, 1), state(0x95, CLAMP, 1), state(0xD5, WRAP, 16)] {
            assert_eq!(apply(&set, other), other);
        }
    }

    #[test]
    fn tiled_trilinear_samplers_only_when_asked() {
        let set = parse(Some("16,tiled"), None);
        assert_eq!(apply(&set, state(0x15, WRAP, 1)), state(0x55, WRAP, 16));
        assert_eq!(apply(&set, state(0x15, MIRROR, 1)), state(0x55, MIRROR, 16));
        // Clamping trilinear samplers, bilinear ones and comparisons stay.
        for other in [state(0x15, CLAMP, 1), state(0x14, WRAP, 1), state(0x95, WRAP, 1), state(0x115, WRAP, 1)] {
            assert_eq!(apply(&set, other), other);
        }
    }

    #[test]
    fn the_bias_goes_to_the_same_samplers() {
        let set = parse(None, Some("-0.5"));
        assert_eq!(apply(&set, state(0x55, WRAP, 4)), State { bias: -0.5, ..state(0x55, WRAP, 4) });
        // On top of the title's own bias, inside the host's range.
        let had = State { bias: -0.5, ..state(0x55, CLAMP, 8) };
        assert_eq!(apply(&set, had).bias, -1.0);
        let low = State { bias: D3D12_MIP_LOD_BIAS_MIN + 0.25, ..state(0x55, WRAP, 4) };
        assert_eq!(apply(&set, low).bias, D3D12_MIP_LOD_BIAS_MIN);
        // Trilinear samplers only with `tiled` (their filter kept when the count is 1).
        assert_eq!(apply(&set, state(0x15, WRAP, 1)), state(0x15, WRAP, 1));
        let tiled = parse(Some("1,tiled"), Some("-0.5"));
        assert_eq!(apply(&tiled, state(0x15, WRAP, 1)), State { bias: -0.5, ..state(0x15, WRAP, 1) });
        let both = parse(Some("8,tiled"), Some("-1"));
        assert_eq!(apply(&both, state(0x15, WRAP, 1)), State { bias: -1.0, ..state(0x55, WRAP, 8) });
        // Samplers of data never: a program that names its level itself would read another.
        for other in [state(0x15, CLAMP, 1), state(0x00, WRAP, 1), state(0x95, CLAMP, 1), state(0x14, CLAMP, 1)] {
            assert_eq!(apply(&both, other), other);
        }
    }

    #[test]
    fn nothing_changes_without_the_switches() {
        let off = parse(None, None);
        for s in [state(0x55, WRAP, 4), state(0x15, WRAP, 1), state(0x95, CLAMP, 1), State { aniso: 0, ..state(0x55, WRAP, 0) }] {
            assert_eq!(apply(&off, s), s);
        }
    }

    #[test]
    fn host_descriptions_keep_everything_else() {
        let set = parse(Some("16,tiled"), Some("-0.5"));
        let heap = D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER(0x55),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MipLODBias: 0.25,
            MaxAnisotropy: 4,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            BorderColor: [0.1, 0.2, 0.3, 0.4],
            MinLOD: 0.0,
            MaxLOD: 13.0,
        };
        let h = heap_with(&set, heap);
        assert_eq!((h.Filter.0, h.MaxAnisotropy, h.MipLODBias), (0x55, 16, -0.25));
        assert_eq!((h.AddressU, h.AddressV, h.AddressW), (heap.AddressU, heap.AddressV, heap.AddressW));
        assert_eq!((h.ComparisonFunc, h.BorderColor, h.MinLOD, h.MaxLOD), (heap.ComparisonFunc, heap.BorderColor, 0.0, 13.0));
        // A comparison sampler comes back as it went in.
        let shadow = D3D12_SAMPLER_DESC { Filter: D3D12_FILTER(0x95), ComparisonFunc: D3D12_COMPARISON_FUNC_LESS_EQUAL, ..heap };
        let s = heap_with(&set, shadow);
        assert_eq!((s.Filter.0, s.MaxAnisotropy, s.MipLODBias, s.ComparisonFunc), (0x95, 4, 0.25, D3D12_COMPARISON_FUNC_LESS_EQUAL));

        let fixed = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER(0x15),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            MipLODBias: -0.5,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            BorderColor: D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE,
            MinLOD: 0.0,
            MaxLOD: 12.0,
            ShaderRegister: 5,
            RegisterSpace: 3,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        };
        let f = fixed_with(&set, fixed);
        assert_eq!((f.Filter.0, f.MaxAnisotropy, f.MipLODBias), (0x55, 16, -1.0));
        assert_eq!((f.ShaderRegister, f.RegisterSpace, f.ShaderVisibility, f.BorderColor), (5, 3, D3D12_SHADER_VISIBILITY_PIXEL, D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE));
        // The title's clamping trilinear sampler (its tables and screen buffers) as it was.
        let table = D3D12_STATIC_SAMPLER_DESC { AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP, AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP, ..fixed };
        let t = fixed_with(&set, table);
        assert_eq!((t.Filter.0, t.MaxAnisotropy, t.MipLODBias), (0x15, 1, -0.5));
    }
}
