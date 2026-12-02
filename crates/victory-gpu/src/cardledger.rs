//! (`VICTORY_HW_RT`) Darner's card-memory ledger, as far as `crate::hwrt` names it: the kinds it
//! tags its buffers with. DILIH keeps no such ledger yet, so tagging is a no-op (the buffers are
//! counted by the residency books as before).

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Resource};

/// What a buffer of the hardware ray-tracing path is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    AccelStructure,
    RtScratch,
    RtLeaseSpare,
    OtherLocal,
    Shared,
}

/// Notes `res`, just made on `device`, as `kind` (no-op).
pub(crate) fn made<D: windows::core::Interface>(_device: &D, _res: &ID3D12Resource, _kind: Kind) {
    let _ = std::marker::PhantomData::<ID3D12Device>;
}

/// Notes `res` as `kind` from now on (no-op).
pub(crate) fn retag(_res: &ID3D12Resource, _kind: Kind) {}
