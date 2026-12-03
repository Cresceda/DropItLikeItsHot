//! DLSS on a PC without an NVIDIA card (`DILIH_DLSS=1` or `DILIH_FRAMEGEN=1`
//! carried over in a config, a harness or a launcher that could not name the
//! card): Streamline is not loaded at all, instead of being initialised,
//! given the device and asked for features its plugins then refuse; and the
//! upscaling asked for becomes the title's own FidelityFX upscaling at the
//! same scale (`DILIH_FSR_PATH`, as on Series X with `DILIH_FSR_PATH=1`;
//! `DILIH_FSR_PATH=0` keeps the title's own path at the output's size).

use std::sync::OnceLock;

/// NVIDIA's PCI vendor id.
pub(crate) const NVIDIA: u32 = 0x10DE;

/// Whether Streamline is worth loading on a PC whose hardware cards have
/// these PCI vendors: one is NVIDIA's, or none could be listed (it is
/// then tried, as before, and its own check says).
pub(crate) fn worth_loading(vendors: &[u32]) -> bool {
    vendors.is_empty() || vendors.contains(&NVIDIA)
}

/// Whether the upscaling asked for (`dlss` asked, not available) is to be the
/// title's FidelityFX path instead: only with no NVIDIA card in the PC
/// (`no_nvidia`) and `DILIH_FSR_PATH` not `0` (`fsr_path`: its value).
pub(crate) fn fsr_instead_of(dlss_asked: bool, dlss_available: bool, no_nvidia: bool, fsr_path: Option<&str>) -> bool {
    dlss_asked && !dlss_available && no_nvidia && fsr_path.is_none_or(|v| v.trim() != "0")
}

/// The PCI vendors of the PC's hardware cards (software adapters left out),
/// listed once.
pub(crate) fn vendors() -> &'static [u32] {
    static VENDORS: OnceLock<Vec<u32>> = OnceLock::new();
    VENDORS.get_or_init(|| {
        use windows::Win32::Graphics::Dxgi::*;
        let mut out = Vec::new();
        // SAFETY: plain DXGI queries on objects of our own.
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return out };
            for index in 0..16 {
                let Ok(adapter) = factory.EnumAdapters1(index) else { break };
                let Ok(desc) = adapter.GetDesc1() else { continue };
                if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 {
                    out.push(desc.VendorId);
                }
            }
        }
        out
    })
}

/// Whether the PC has hardware cards and none of them is NVIDIA's.
pub fn no_nvidia_card() -> bool {
    let v = vendors();
    !worth_loading(v)
}

/// What `dilih run` does with an upscaling Streamline could not give: whether
/// the title's own FidelityFX path is to run at the scale asked for.
pub fn fsr_instead(dlss_asked: bool, dlss_available: bool) -> bool {
    fsr_instead_of(dlss_asked, dlss_available, no_nvidia_card(), std::env::var("DILIH_FSR_PATH").ok().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streamline_is_loaded_only_with_an_nvidia_card_or_when_none_can_be_listed() {
        assert!(worth_loading(&[NVIDIA]));
        // A laptop: Intel's or AMD's processor graphics first, NVIDIA's card second.
        assert!(worth_loading(&[0x8086, NVIDIA]));
        assert!(worth_loading(&[0x1002, NVIDIA]));
        assert!(!worth_loading(&[0x1002]), "an AMD card alone");
        assert!(!worth_loading(&[0x8086, 0x1002]));
        assert!(worth_loading(&[]), "nothing listed: tried, as before");
    }

    #[test]
    fn fsr_takes_dlss_place_only_without_an_nvidia_card() {
        assert!(fsr_instead_of(true, false, true, None));
        assert!(fsr_instead_of(true, false, true, Some("1")));
        assert!(!fsr_instead_of(true, false, true, Some(" 0")), "DILIH_FSR_PATH=0");
        assert!(!fsr_instead_of(true, true, true, None), "DLSS runs");
        assert!(!fsr_instead_of(true, false, false, None), "an NVIDIA card whose DLSS failed: as before");
        assert!(!fsr_instead_of(false, false, true, None), "nothing asked");
    }
}
