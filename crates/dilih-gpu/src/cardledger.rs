//! What the buffers of the hardware ray-tracing path are for: noted in the
//! video memory book (`crate::host::vidbook`), which counts them by pool
//! on its line and holds the structures and their scratch in the card's
//! memory first (`DILIH_HOT_RESIDENCY`).

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Resource};

use crate::host::vidbook::{self, Pool};

/// What a buffer of the hardware ray-tracing path is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    AccelStructure,
    RtScratch,
    RtLeaseSpare,
    OtherLocal,
    Shared,
}

/// The book's pool of `kind`; `None`: as the buffer's heap says.
const fn pool_of(kind: Kind) -> Option<Pool> {
    match kind {
        Kind::AccelStructure => Some(Pool::RtStructures),
        Kind::RtScratch => Some(Pool::RtScratch),
        Kind::RtLeaseSpare => Some(Pool::RtSpare),
        Kind::OtherLocal | Kind::Shared => None,
    }
}

/// Notes `res`, just made on `device`, as `kind`.
pub(crate) fn made<D: windows::core::Interface>(device: &D, res: &ID3D12Resource, kind: Kind) {
    let Ok(device) = device.cast::<ID3D12Device>() else { return };
    match pool_of(kind) {
        Some(pool) => vidbook::made_as(&device, res, pool),
        None => vidbook::made(&device, res),
    }
}

/// Notes `res` as `kind` from now on.
pub(crate) fn retag(res: &ID3D12Resource, kind: Kind) {
    if let Some(pool) = pool_of(kind) {
        vidbook::retag(res, pool);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structures_and_scratch_are_hot_spares_are_not() {
        assert!(pool_of(Kind::AccelStructure).is_some_and(Pool::hot));
        assert!(pool_of(Kind::RtScratch).is_some_and(Pool::hot));
        assert!(pool_of(Kind::RtLeaseSpare).is_some_and(|p| !p.hot()));
        assert_eq!(pool_of(Kind::Shared), None);
    }
}
