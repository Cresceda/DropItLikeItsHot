//! Native RT parts that can be left out one at a time, to tell which of them a
//! device removal or hang follows. Every one is on unless its variable is `0`;
//! each left out takes something from what the rays see and says so once.
//!
//! - `DILIH_HW_RT_BLAS=0`: no BLAS is built or refitted on the card. Inputs
//!   are still made safe and the size answers the title waits for are still
//!   written; no BLAS is ever shown, so every TLAS instance is masked.
//! - `DILIH_HW_RT_TLAS_INSTANCES=0`: every TLAS is built empty, with no
//!   instance remap before it; BLASes are built as usual.
//! - `DILIH_HW_RT_REHYDRATE=0`: the title's rehydrated (console-built,
//!   static) BLASes are never built; their instances are masked, so static
//!   geometry is missing from ray-traced shadows and reflections.

use std::sync::OnceLock;

fn read(cell: &OnceLock<bool>, name: &str, left_out: &str) -> bool {
    *cell.get_or_init(|| {
        let on = std::env::var_os(name).is_none_or(|v| v != "0");
        if !on {
            tracing::warn!("hardware RT: {name}=0, {left_out}");
        }
        on
    })
}

/// `DILIH_HW_RT_BLAS`: whether BLASes are built on the card.
pub(crate) fn blas_builds_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    read(&ON, "DILIH_HW_RT_BLAS", "no BLAS is built on the card; every instance is masked and rays hit nothing")
}

/// `DILIH_HW_RT_TLAS_INSTANCES`: whether a TLAS is given its instances.
pub(crate) fn tlas_instances_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    read(&ON, "DILIH_HW_RT_TLAS_INSTANCES", "every TLAS is built with no instances; rays hit nothing")
}

/// `DILIH_HW_RT_REHYDRATE`: whether the title's rehydrated BLASes are built.
pub(crate) fn rehydrate_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    read(&ON, "DILIH_HW_RT_REHYDRATE", "the title's rehydrated BLASes are left out; static geometry is missing from RT")
}

/// Of a BLAS's postbuild requests, those answered without the card reading
/// the structure (its sizes, `hwrt::postbuild_answer`): with no BLAS built
/// these alone can be answered.
pub(crate) fn size_answers_only(descs: &[(u64, u32)]) -> Vec<(u64, u32)> {
    descs.iter().copied().filter(|&(_, t)| t == 0 || t == 3).collect()
}

#[cfg(test)]
mod tests {
    use super::size_answers_only;

    #[test]
    fn keeps_size_answers_alone() {
        let descs = [(0x10, 0), (0x20, 1), (0x30, 2), (0x40, 3)];
        assert_eq!(size_answers_only(&descs), vec![(0x10, 0), (0x40, 3)]);
    }

    #[test]
    fn nothing_to_answer() {
        assert!(size_answers_only(&[(0x20, 2)]).is_empty());
    }
}
