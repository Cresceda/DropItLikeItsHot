//! One host texture for a texture shaders write and the R9G9B9E5 view the
//! title placed over it (`DILIH_ALIAS_SHARE=1`; off unless set to 1).
//!
//! Ported from Darner (tyr0nsur/Darner, GPL-3.0, `DARNER_ALIAS_SHARE`,
//! `crate::resource::alias_share` there), rewritten; the castable texture as
//! Tidewalk makes it (`TIDEWALK_ALIAS_CAST`: R9G9B9E5 the one extra format, its
//! layout from the legacy state).
//!
//! The title packs HDR light as R9G9B9E5 into R32_UINT textures with compute
//! shaders (which cannot store R9G9B9E5) and samples the same memory through
//! R9G9B9E5 textures placed there (`crate::resource::alias_of`). The host
//! makes two textures and copies the written one into the other
//! (`super::alias`): once a frame for each such view shaders pick by index
//! (`DILIH_PICKED_ALIAS`), 59 of them in run AO232, 0.45 ms of the card a
//! frame. With the switch the written texture is made castable to R9G9B9E5
//! ([`committed`]) and the placed texture takes that very host copy
//! (`crate::resource` `shared_source`): no copy. A list keeps its states by
//! host copy (`HostList::transition`), so a barrier for either title texture
//! moves the one texture both name.
//!
//! Why Darner's way and not Tidewalk's (which points the view's slot at the
//! written texture and keeps the view's own copy): here a slot is made once
//! from its record and kept, so a slot pointed elsewhere could not follow a
//! fallback, while a shared host copy needs nothing of the slots, the states
//! or the let-go sweeps (all skip a copy held twice). Tidewalk's other lesson
//! is kept as a rule: one draw that reads the view and writes the texture
//! cannot have the one texture in both states, so only textures of one level
//! and one layer (a volume's slices are one) share ([`pair_shares`]); a draw
//! reading and writing one subresource would race on the console too.
//!
//! Darner turned it off by default (its 09445ee) after device removals at
//! load (0x887A0001): Windows 11 23H2 (#226), and PCs whose CPU cannot map
//! the card's memory (no GPU upload heaps: 13 of 30 starts with shared
//! textures lost the card, none of 58 with them), and once a 4080 SUPER (#230,
//! #242). So it refuses itself, said once, unless Windows is 24H2 (build
//! 26100) or later, the card reports relaxed format casting, and the CPU maps
//! the card's memory ([`refusal`]). Without the switch nothing here runs.
//!
//! shortcut: a view shaders pick by index is read in the state the list left
//! the shared texture in (the once-a-frame pass puts it in the read state, as
//! it did the copy; a later write in the list moves it), as any texture the
//! host writes is read by index already.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};

use crate::object::This;

/// R9G9B9E5_SHAREDEXP: the format of the view that may share.
pub(crate) const R9G9B9E5: u32 = 67;

/// The written texture's host formats that may share: R32_UINT, R32_SINT.
const WRITTEN: [u32; 2] = [42, 43];

const TARGET: u32 = 1;
const DEPTH: u32 = 2;
const UNORDERED: u32 = 4;
const DENY_SHADER_RESOURCE: u32 = 8;
const TEXTURE_3D: u32 = 4;

/// Marks a host texture made castable ([`committed`]).
const MARK: windows::core::GUID =
    windows::core::GUID::from_u128(0x7d1c_5b0e_3a94_4f62_9e17_c8a0_2b6d_51f3);

/// Since the last line: reads of a placed view served by the shared copy,
/// alias copies still made. Since the start: placed textures given a shared
/// copy, host textures made castable, refused so by the host.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const READS: usize = 0;
const COPIES: usize = 1;
const SHARED: usize = 2;
const MADE: usize = 3;
const REFUSED: usize = 4;

/// Why the switch does nothing on this PC; `None`: it runs. `asked`:
/// `DILIH_ALIAS_SHARE=1`; `build`: Windows' build; `relaxed`: the card's
/// RelaxedFormatCastingSupported; `mapped`: GPU upload heaps (ReBAR).
pub(crate) fn refusal(
    asked: bool,
    build: Option<u32>,
    relaxed: bool,
    mapped: bool,
) -> Option<&'static str> {
    if !asked {
        Some("not asked for")
    } else if build.is_none_or(|b| b < 26_100) {
        Some(
            "Windows before 11 24H2 (build 26100) removed the device at the first shared texture (Darner #226)",
        )
    } else if !relaxed {
        Some("the card reports no relaxed format casting")
    } else if !mapped {
        Some(
            "the CPU cannot map the card's memory (ReBAR off or no GPU upload heaps), where Darner's players lost the card at load",
        )
    } else {
        None
    }
}

/// Whether placed textures share ([`refusal`]), decided at the first ask the
/// host can answer; said once.
pub(crate) fn on() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ASKED.get_or_init(|| std::env::var_os("DILIH_ALIAS_SHARE").is_some_and(|v| v == "1")) {
        return false;
    }
    if let Some(&on) = ON.get() {
        return on;
    }
    let Some(host) = crate::host::host() else {
        return false;
    };
    *ON.get_or_init(|| {
        let mut o12 = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        // SAFETY: a feature structure of its size, into a local.
        let relaxed = unsafe {
            host.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS12, (&raw mut o12).cast(), size_of_val(&o12) as u32)
        }
        .is_ok()
            && o12.RelaxedFormatCastingSupported.as_bool();
        let build = crate::rebar::windows_build();
        match refusal(true, build, relaxed, host.mapped_card_memory()) {
            None => {
                tracing::info!(build, "DILIH_ALIAS_SHARE=1: R9G9B9E5 views placed over textures shaders write share their host copy (no alias copy)");
                true
            }
            Some(why) => {
                tracing::warn!(build, relaxed, "DILIH_ALIAS_SHARE=1 stays off: {why}; alias copies as without it");
                false
            }
        }
    })
}

/// Whether a host texture of host `format`, resource `flags` and `samples`
/// is made castable to R9G9B9E5: one shaders write, in [`WRITTEN`].
pub(crate) fn castable_kind(format: u32, flags: u32, samples: u32) -> bool {
    WRITTEN.contains(&format)
        && flags & UNORDERED != 0
        && flags & (DEPTH | DENY_SHADER_RESOURCE) == 0
        && samples <= 1
}

/// The layout a texture to be in legacy `state` is made in: the one that
/// state equals for legacy barriers. `None`: none does (made as before).
pub(crate) fn layout_for(state: u32) -> Option<D3D12_BARRIER_LAYOUT> {
    Some(match state {
        0 => D3D12_BARRIER_LAYOUT_COMMON,
        0x4 => D3D12_BARRIER_LAYOUT_RENDER_TARGET,
        0x8 => D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
        0xc0 => D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
        0x400 => D3D12_BARRIER_LAYOUT_COPY_DEST,
        0x800 => D3D12_BARRIER_LAYOUT_COPY_SOURCE,
        _ => return None,
    })
}

/// Whether a placed title texture (host `format`, `flags`, `levels`,
/// `layers`, `dimension`, `samples`) may take the host copy, of host format
/// `written`, of the texture it lies over (same shape: `alias_of`'s check).
/// Read only, R9G9B9E5, one subresource (see the module's text).
pub(crate) fn pair_shares(
    format: u32,
    flags: u32,
    written: u32,
    levels: u32,
    layers: u32,
    dimension: u32,
    samples: u32,
) -> bool {
    format == R9G9B9E5
        && flags & (TARGET | DEPTH | UNORDERED) == 0
        && WRITTEN.contains(&written)
        && levels == 1
        && (dimension == TEXTURE_3D || layers == 1)
        && samples <= 1
}

/// Whether a placed title texture of host `format` is worth looking at for
/// a shared copy at all.
pub(crate) fn candidate(placed: bool, format: u32) -> bool {
    placed && format == R9G9B9E5 && on()
}

/// Whether host texture `t` was made castable ([`committed`]).
pub(crate) fn is_castable(t: &ID3D12Resource) -> bool {
    let (mut one, mut size) = (0u8, 1u32);
    // SAFETY: a live resource; one byte to fill.
    unsafe { t.GetPrivateData(&MARK, &mut size, Some((&raw mut one).cast())) }.is_ok() && one == 1
}

/// A committed texture of host description `d` and legacy initial `state`
/// with R9G9B9E5 among its castable formats, if it is of [`castable_kind`]
/// and the switch is on. `None`: made as before by the caller (a refusal is
/// counted and said once).
pub(crate) fn committed(
    device: &ID3D12Device,
    heap: &D3D12_HEAP_PROPERTIES,
    heap_flags: D3D12_HEAP_FLAGS,
    d: &D3D12_RESOURCE_DESC,
    state: u32,
    clear: Option<*const D3D12_CLEAR_VALUE>,
) -> Option<ID3D12Resource> {
    if !castable_kind(d.Format.0 as u32, d.Flags.0 as u32, d.SampleDesc.Count) || !on() {
        return None;
    }
    let layout = layout_for(state)?;
    let device10: ID3D12Device10 = windows::core::Interface::cast(device).ok()?;
    let d1 = D3D12_RESOURCE_DESC1 {
        Dimension: d.Dimension,
        Alignment: d.Alignment,
        Width: d.Width,
        Height: d.Height,
        DepthOrArraySize: d.DepthOrArraySize,
        MipLevels: d.MipLevels,
        Format: d.Format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: d.SampleDesc.Count,
            Quality: d.SampleDesc.Quality,
        },
        Layout: d.Layout,
        Flags: d.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    };
    let castable = [DXGI_FORMAT(R9G9B9E5 as i32)];
    let mut texture: Option<ID3D12Resource> = None;
    // SAFETY: the description, clear value and list live through the call;
    // the out pointer is ours.
    let made = unsafe {
        device10.CreateCommittedResource3(
            heap,
            heap_flags,
            &d1,
            layout,
            clear,
            None::<&ID3D12ProtectedResourceSession>,
            Some(&castable),
            &mut texture,
        )
    };
    match (made, texture) {
        (Ok(()), Some(t)) => {
            let one = 1u8;
            // SAFETY: a live resource; one byte. (Unmarked, it is never shared.)
            if unsafe { t.SetPrivateData(&MARK, 1, Some((&raw const one).cast())) }.is_ok() {
                COUNTS[MADE].fetch_add(1, Relaxed);
            }
            Some(t)
        }
        (made, _) => {
            if COUNTS[REFUSED].fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = ?made.err(), width = d.Width, height = d.Height, "DILIH_ALIAS_SHARE: the host refused a castable texture; made as before (copied)");
            }
            None
        }
    }
}

/// Whether a view of host texture `texture` in `view` format is one it was
/// made castable to (a shader view in R9G9B9E5).
pub(crate) fn view_fits(texture: &ID3D12Resource, view: u32, unordered: bool) -> bool {
    !unordered && view == R9G9B9E5 && on() && is_castable(texture)
}

/// The title's view without a description of placed texture `this` whose
/// host copy `texture` is shared: all of it in R9G9B9E5, not the copy's own
/// format. `None` otherwise.
pub(crate) fn whole_view(
    this: This,
    texture: &ID3D12Resource,
) -> Option<D3D12_SHADER_RESOURCE_VIEW_DESC> {
    if !on() || crate::resource::view_format(this) != Some(R9G9B9E5) || !is_castable(texture) {
        return None;
    }
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    let levels = u32::from(d.MipLevels);
    let (dimension, view) = match d.Dimension {
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => (
            D3D12_SRV_DIMENSION_TEXTURE3D,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture3D: D3D12_TEX3D_SRV {
                    MipLevels: levels,
                    ..Default::default()
                },
            },
        ),
        D3D12_RESOURCE_DIMENSION_TEXTURE2D => (
            D3D12_SRV_DIMENSION_TEXTURE2D,
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: levels,
                    ..Default::default()
                },
            },
        ),
        _ => return None,
    };
    Some(D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT(R9G9B9E5 as i32),
        ViewDimension: dimension,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: view,
    })
}

/// Placed texture `this` took the host copy of the texture it lies over.
pub(crate) fn shared(this: This) {
    let n = COUNTS[SHARED].fetch_add(1, Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        tracing::info!(times = n, view = ?this, "a placed R9G9B9E5 texture shares the host copy of the texture it lies over (DILIH_ALIAS_SHARE)");
    }
}

/// Whether `placed` and `source` hold one host copy (`super::alias` then has
/// nothing to copy); counted as a shared read. With the switch off, false.
pub(crate) fn same_copy(placed: This, source: This) -> bool {
    if !on() {
        return false;
    }
    let same = matches!(
        (crate::resource::host_copy(placed), crate::resource::host_copy(source)),
        (Some(a), Some(b)) if std::sync::Arc::ptr_eq(&a, &b)
    );
    if same {
        COUNTS[READS].fetch_add(1, Relaxed);
    }
    same
}

/// `super::alias` recorded a copy.
pub(crate) fn copied() {
    COUNTS[COPIES].fetch_add(1, Relaxed);
}

/// The line every 5 s, over `frames` frames: with the switch on only.
pub(crate) fn line(frames: f64) {
    let [reads, copies] = [READS, COPIES].map(|i| COUNTS[i].swap(0, Relaxed) as f64 / frames);
    if !on() {
        return;
    }
    let [shared, made, refused] = [SHARED, MADE, REFUSED].map(|i| COUNTS[i].load(Relaxed));
    tracing::info!(
        "alias share (DILIH_ALIAS_SHARE=1) per frame: {reads:.1} reads of placed views shared (no copy), {copies:.1} alias copies made; \
         since the start {shared} placed textures shared, {made} host textures made castable, {refused} refused"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_runs_only_on_24h2_with_relaxed_casting_and_rebar() {
        assert_eq!(refusal(true, Some(26_100), true, true), None);
        assert_eq!(refusal(true, Some(26_300), true, true), None);
        assert!(
            refusal(false, Some(26_300), true, true).is_some(),
            "not asked"
        );
        assert!(
            refusal(true, Some(22_631), true, true).is_some(),
            "23H2 (#226)"
        );
        assert!(refusal(true, None, true, true).is_some(), "build not known");
        assert!(
            refusal(true, Some(26_300), false, true).is_some(),
            "no relaxed casting"
        );
        assert!(
            refusal(true, Some(26_300), true, false).is_some(),
            "no GPU upload heaps"
        );
    }

    #[test]
    fn only_32_bit_integer_textures_shaders_write_are_castable() {
        assert!(castable_kind(42, UNORDERED, 1));
        assert!(castable_kind(43, UNORDERED | TARGET, 1));
        assert!(!castable_kind(42, 0, 1), "not written by shaders");
        assert!(!castable_kind(41, UNORDERED, 1), "R32_FLOAT");
        assert!(!castable_kind(10, UNORDERED, 1), "16-bit float RGBA");
        assert!(!castable_kind(42, UNORDERED, 4), "several samples");
        assert!(
            !castable_kind(42, UNORDERED | DENY_SHADER_RESOURCE, 1),
            "never read"
        );
        assert!(!castable_kind(42, UNORDERED | DEPTH, 1), "depth");
    }

    #[test]
    fn a_layout_for_each_plain_state() {
        assert_eq!(layout_for(0), Some(D3D12_BARRIER_LAYOUT_COMMON));
        assert_eq!(layout_for(0x8), Some(D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS));
        assert_eq!(layout_for(0x4), Some(D3D12_BARRIER_LAYOUT_RENDER_TARGET));
        assert_eq!(layout_for(0xc0), Some(D3D12_BARRIER_LAYOUT_SHADER_RESOURCE));
        assert_eq!(layout_for(0x80), None, "pixel shader only");
        assert_eq!(layout_for(0x8 | 0x800), None, "mixed");
    }

    #[test]
    fn a_read_only_r9g9b9e5_view_of_one_subresource_shares() {
        const TEXTURE_2D: u32 = 3;
        assert!(pair_shares(R9G9B9E5, 0, 42, 1, 1, TEXTURE_2D, 1));
        assert!(pair_shares(R9G9B9E5, 0, 43, 1, 1, TEXTURE_2D, 1));
        assert!(
            pair_shares(R9G9B9E5, 0, 42, 1, 32, TEXTURE_3D, 1),
            "a volume's slices are one subresource"
        );
        assert!(
            !pair_shares(R9G9B9E5, 0, 42, 4, 1, TEXTURE_2D, 1),
            "levels: one draw may read one and write another"
        );
        assert!(
            !pair_shares(R9G9B9E5, 0, 42, 1, 6, TEXTURE_2D, 1),
            "layers, as levels"
        );
        assert!(
            !pair_shares(41, 0, 42, 1, 1, TEXTURE_2D, 1),
            "an R32_FLOAT view"
        );
        assert!(
            !pair_shares(R9G9B9E5, UNORDERED, 42, 1, 1, TEXTURE_2D, 1),
            "the view is written too"
        );
        assert!(
            !pair_shares(R9G9B9E5, 0, 41, 1, 1, TEXTURE_2D, 1),
            "a texture not made castable"
        );
        assert!(
            !pair_shares(R9G9B9E5, 0, 42, 1, 1, TEXTURE_2D, 2),
            "samples"
        );
    }
}
