//! AMD-only defaults against device losses and compiler faults, ported from
//! Darner (tyr0nsur/Darner, GPL-3.0: `play.rs` 0be5355, 1cc3562, 8796899).
//! Decided once, when the host device is made ([`decide`]); nothing changes
//! on other cards.
//!
//! `DILIH_AMD_LOSS_GUARD` (`split` when unset; `relay0`; `off`): Darner's
//! players' AMD runs with ray tracing off lost the device 4.8 times an hour at
//! relay stage 2 with Resizable BAR and 16 times without. With GPU upload
//! heaps (ReBAR on) an RX 6700 XT got past its loss spot at full speed with
//! Darner's placed constants off; DILIH has no placed constants, so `split`
//! keeps the relay where the card has GPU upload heaps and turns it off
//! (`DILIH_RELAY=0`'s stage 0, about half the frame rate) where it has none.
//! `relay0` turns it off on every AMD card; `off` leaves `DILIH_RELAY` alone.
//! The launcher sets `DILIH_RELAY=2` for every card, so on AMD this guard
//! wins over it; `DILIH_AMD_LOSS_GUARD=off` gives `DILIH_RELAY` back.
//!
//! `DILIH_AMD_GLASS_PREPASS=1` keeps the breakable glass's alpha prepass
//! (pixel shader cad3ecfdcdcf2a7d), which is otherwise left out on AMD:
//! AMD's compiler faulted building its pipeline in every Darner AMD crash
//! report that named one (RX 9060 XT, RX 7900 XTX; drivers 26.6.2 and
//! 26.10.44). DILIH's compile guard (`pipeline::driver_guard`) catches only
//! faults in the null pages, so this stays.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Graphics::Direct3D12::{D3D12_FEATURE_D3D12_OPTIONS16, D3D12_FEATURE_DATA_D3D12_OPTIONS16, ID3D12Device};

/// The breakable glass's alpha prepass pixel shader.
pub(crate) const GLASS_PREPASS: &str = "cad3ecfdcdcf2a7d";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Guard {
    Split,
    Relay0,
    Off,
}

fn guard(value: Option<&str>) -> Guard {
    match value.map(str::trim) {
        Some("off" | "0") => Guard::Off,
        Some("relay0") => Guard::Relay0,
        _ => Guard::Split,
    }
}

/// Whether the relay goes off: on AMD by `guard`; `upload_heaps` is asked
/// only for `split`.
fn relay_off_for(guard: Guard, amd: bool, upload_heaps: impl FnOnce() -> bool) -> bool {
    amd && match guard {
        Guard::Off => false,
        Guard::Relay0 => true,
        Guard::Split => !upload_heaps(),
    }
}

/// What [`decide`] found: (AMD card, relay off).
static DECIDED: OnceLock<(bool, bool)> = OnceLock::new();
/// The relay was asked about before [`decide`] ran (the guard then came late).
static ASKED_EARLY: AtomicBool = AtomicBool::new(false);

/// Called once the host device exists, before anything reads the relay.
pub(crate) fn decide(device: &ID3D12Device) {
    let amd = crate::indirect::amd(device);
    let asked = std::env::var("DILIH_AMD_LOSS_GUARD").ok();
    let g = guard(asked.as_deref());
    let mut heaps = None;
    let off = relay_off_for(g, amd, || *heaps.insert(upload_heaps(device)));
    if DECIDED.set((amd, off)).is_err() {
        return;
    }
    if !amd {
        return;
    }
    if ASKED_EARLY.load(Ordering::Relaxed) {
        tracing::warn!("AMD loss guard came after the relay was decided: DILIH_RELAY stays as set");
    }
    tracing::info!(
        guard = ?g,
        upload_heaps = ?heaps,
        relay_off = off,
        "AMD card: relay {} (DILIH_AMD_LOSS_GUARD=split|relay0|off; fewer device losses at stage 0, about half the frame rate)",
        if off { "off (stage 0)" } else { "as DILIH_RELAY says" }
    );
    if glass_prepass_left_out() {
        tracing::info!("AMD card: the breakable glass's alpha prepass ({GLASS_PREPASS}) left out (DILIH_AMD_GLASS_PREPASS=1 keeps it)");
    }
}

/// Whether the AMD loss guard turned the relay off (`crate::shadow::relay`).
pub(crate) fn relay_off() -> bool {
    match DECIDED.get() {
        Some(&(_, off)) => off,
        None => {
            ASKED_EARLY.store(true, Ordering::Relaxed);
            false
        }
    }
}

/// Whether the glass prepass is left out (`pipeline::make`'s leave-out list).
pub(crate) fn glass_prepass_left_out() -> bool {
    glass_left_out_for(DECIDED.get().is_some_and(|d| d.0), std::env::var_os("DILIH_AMD_GLASS_PREPASS").as_deref())
}

fn glass_left_out_for(amd: bool, keep: Option<&std::ffi::OsStr>) -> bool {
    amd && keep.is_none_or(|v| v != "1")
}

/// Whether the card has GPU upload heaps (ReBAR on, and a Windows and driver
/// that offer them), as `Host::mapped_card_memory` asks it.
fn upload_heaps(device: &ID3D12Device) -> bool {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
    // SAFETY: writes `options` of the given size.
    let ok = unsafe {
        device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS16, (&raw mut options).cast(), size_of_val(&options) as u32)
            .is_ok()
    };
    ok && options.GPUUploadHeapSupported.as_bool() && !crate::hostcaps::pretend_pascal()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn the_guard_reads_its_values() {
        assert_eq!(guard(None), Guard::Split);
        assert_eq!(guard(Some("split")), Guard::Split);
        assert_eq!(guard(Some(" relay0 ")), Guard::Relay0);
        assert_eq!(guard(Some("off")), Guard::Off);
        assert_eq!(guard(Some("0")), Guard::Off);
    }

    #[test]
    fn the_relay_goes_off_on_amd_only_and_by_upload_heaps_only_when_split() {
        let never = || panic!("not asked");
        assert!(!relay_off_for(Guard::Split, false, never));
        assert!(!relay_off_for(Guard::Relay0, false, never));
        assert!(!relay_off_for(Guard::Split, true, || true));
        assert!(relay_off_for(Guard::Split, true, || false));
        assert!(relay_off_for(Guard::Relay0, true, never));
        assert!(!relay_off_for(Guard::Off, true, never));
    }

    #[test]
    fn the_glass_prepass_is_left_out_on_amd_unless_kept() {
        assert!(glass_left_out_for(true, None));
        assert!(glass_left_out_for(true, Some(OsStr::new("0"))));
        assert!(!glass_left_out_for(true, Some(OsStr::new("1"))));
        assert!(!glass_left_out_for(false, None));
    }
}
