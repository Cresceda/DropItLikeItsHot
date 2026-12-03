//! A table's constant buffer view made straight in its dynamic slot
//! (`DILIH_DIRECT_DYNAMIC_CBV=1`; off by default: made in this thread's
//! staging slot and copied, as every descriptor is).
//!
//! Why: [`HostHeap::constant_at`] makes the view (and its raw twin) in a
//! slot of this thread's that the card does not see, then copies each into
//! the heap: a `CopyDescriptorsSimple` per descriptor, two for most of the
//! constant buffers the tables made afresh hold, thousands a frame. Staging
//! is there because a descriptor made in place is seen half written by a
//! shader reading it meanwhile (`super::staged`). A dynamic slot is the
//! list's alone from when it is taken until the list has run, and no
//! submission is given it before then, so nothing should read it while it
//! is made.
//!
//! Why off: a list the title runs again without a reset reads slots that
//! went back after its first run (`crate::draw::State::tables_done` warns
//! of it), and a shader that picks slots by a computed index can reach any
//! slot; staging also covers those. Until a run shows no difference it is a
//! switch to measure with.
//!
//! [`HostHeap::constant_at`]: super::HostHeap::constant_at

use windows::Win32::Graphics::Direct3D12::D3D12_CPU_DESCRIPTOR_HANDLE;

use super::HostHeap;

/// Whether a dynamic slot's constant buffer view is made in place
/// (`DILIH_DIRECT_DYNAMIC_CBV=1`).
fn direct_dynamic_cbv() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_DIRECT_DYNAMIC_CBV").is_some_and(|v| v == "1"))
}

impl HostHeap {
    /// Whether slot `index`'s constant buffer view is made in place
    /// ([`direct_dynamic_cbv`]: a dynamic slot of a view heap).
    pub(super) fn cbv_in_place(&self, index: u32) -> bool {
        !self.sampler && index >= self.count && direct_dynamic_cbv()
    }

    /// The raw twin of slot `index` itself, when it has one.
    pub(super) fn twin_in_place(&self, index: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        (index < self.twins.len() as u32).then(|| self.cpu(self.raw + index))
    }

    /// Slot `to` was written in place (when, with `crate::book`).
    pub(super) fn written_in_place(&self, #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))] to: u32) {
        #[cfg(feature = "diagnostics")]
        if let Some(written) = self.written.get(to as usize) {
            written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
        }
    }
}
