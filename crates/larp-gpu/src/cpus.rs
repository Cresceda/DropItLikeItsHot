//! The processors this process may run on, which the layer's pools size
//! themselves by (pipeline workers, the wide jobs, DirectStorage's
//! workers).
//!
//! `std::thread::available_parallelism` counts every processor of the PC on
//! Windows, also where the process was started on fewer (a launcher's or a
//! job's affinity, `start /affinity`): pools sized by it put more threads
//! than processors on that share of the PC. A process started on all of
//! them gets the same count as before.

use std::sync::OnceLock;

/// The logical processors in the process's affinity mask, at least 1; the
/// PC's count where the system does not say. Asked once.
pub fn usable() -> usize {
    static USABLE: OnceLock<usize> = OnceLock::new();
    *USABLE.get_or_init(|| {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
        let all = std::thread::available_parallelism().map_or(4, |n| n.get());
        let (mut process, mut system) = (0usize, 0usize);
        // SAFETY: out pointers to locals; the pseudo handle needs no closing.
        let told = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) } != 0;
        let usable = in_mask(told.then_some(process), all);
        if usable < all {
            tracing::info!("processors: the process was started on {usable} of the PC's {all}; the layer's pools are sized by {usable}");
        }
        usable
    })
}

/// The processors of `mask` (none: `all`), never more than `all` (a mask
/// names one processor group) and at least 1.
fn in_mask(mask: Option<usize>, all: usize) -> usize {
    match mask {
        Some(mask) if mask != 0 => (mask.count_ones() as usize).min(all).max(1),
        _ => all.max(1),
    }
}

#[cfg(test)]
mod tests {
    use super::in_mask;

    #[test]
    fn counts_the_mask() {
        assert_eq!(in_mask(Some(0xffff), 16), 16);
        assert_eq!(in_mask(Some(0x3f), 16), 6);
        assert_eq!(in_mask(Some(0x555), 16), 6);
    }

    #[test]
    fn falls_back_to_the_pc() {
        assert_eq!(in_mask(None, 12), 12);
        assert_eq!(in_mask(Some(0), 12), 12);
        // a 64-processor group's mask on a PC that counts fewer
        assert_eq!(in_mask(Some(usize::MAX), 32), 32);
        assert_eq!(in_mask(None, 0), 1);
    }

    #[test]
    fn this_process() {
        let n = super::usable();
        assert!(n >= 1 && n <= std::thread::available_parallelism().map_or(usize::MAX, |n| n.get()));
    }
}
