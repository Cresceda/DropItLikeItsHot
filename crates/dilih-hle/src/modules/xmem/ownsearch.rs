//! (`DILIH_XMEM_OWN_SEARCH`, on by default; `0`: the system's search, as
//! before) The title's reservations at an address of our choice are placed
//! where our own walk of the window finds room, and that address is given to
//! the system, which then searches nothing. Ported from Darner (tyr0nsur/
//! Darner, GPL-3.0, `xmem.rs` `own_search`).
//!
//! Why: on a start with a saved pipeline library, its pipelines starting
//! early beside the title's 3.9 GB placeholder, the system's search for that
//! placeholder (`VirtualAlloc2` with address requirements) ran 27 s in the
//! kernel (`nt!RtlFindClearBitsEx` under `MiFindEmptyAddressRange`) holding
//! the process's address-space lock; the graphics kernel, waiting for that
//! lock under its own, held up every program's GPU allocations and the PC
//! froze. A walk of the regions (`VirtualQueryEx`, a few hundred) holds no
//! lock that long.
//!
//! The place is the first aligned room from the window's bottom, which is
//! where the system's bottom-up search puts it too. A top-down request, a
//! window with no room, or a place taken between the walk and the call
//! (tried 4 times) goes to the system's search as before.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualAlloc2, VirtualQueryEx};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The host's top-down flag (not in windows-sys' memory module).
const MEM_TOP_DOWN: u32 = 0x10_0000;
/// Windows' allocation granularity.
const GRANULE: usize = 64 << 10;

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DILIH_XMEM_OWN_SEARCH").is_none_or(|v| v != "0");
        tracing::info!(
            on,
            "the title's reservations are placed by our own walk of its window, not the system's search (DILIH_XMEM_OWN_SEARCH=0: the system's)"
        );
        on
    })
}

/// Reserves (or reserves and commits, as `kind` says) `size` bytes in
/// [`lowest`, `highest`] at the first place our walk finds, `align`ed (64
/// KiB at least). `None`: the switch is off, the request is top-down, or no
/// place was found or kept; the caller asks the system's search then.
pub(super) fn reserve(lowest: usize, highest: usize, size: usize, align: usize, kind: u32, protect: u32) -> Option<*mut c_void> {
    if kind & MEM_TOP_DOWN != 0 || !on() {
        return None;
    }
    let step = align.max(GRANULE).next_power_of_two();
    // Not from 0: a null address is the system's to choose, anywhere.
    let mut from = lowest.max(step);
    for _ in 0..4 {
        let at = first_fit(regions(from, highest), from, highest, size, align)?;
        // SAFETY: a free range of our own addresses as the walk just found
        // it; the system refuses it if it has been taken since.
        let got = unsafe { VirtualAlloc2(GetCurrentProcess(), at as *const c_void, size, kind, protect, std::ptr::null_mut(), 0) };
        if !got.is_null() {
            return Some(got);
        }
        from = at.saturating_add(step);
    }
    None
}

/// The first address from `from` at which `size` bytes, `align`ed (64 KiB
/// at least), fit inside one free region of `regions` (start, length, free;
/// in address order) and end by `highest` (inclusive). Regions are read only
/// as far as the first that holds it.
fn first_fit(
    regions: impl IntoIterator<Item = (usize, usize, bool)>,
    from: usize,
    highest: usize,
    size: usize,
    align: usize,
) -> Option<usize> {
    let align = align.max(GRANULE).next_power_of_two();
    let limit = highest.saturating_add(1);
    regions.into_iter().filter(|&(_, _, free)| free).find_map(|(start, len, _)| {
        let end = start.saturating_add(len).min(limit);
        let at = start.max(from).checked_add(align - 1)? & !(align - 1);
        (at < end && end - at >= size).then_some(at)
    })
}

/// This process's regions from `from` up to `highest`: start, length and
/// whether free, in address order, each asked for as it is read.
fn regions(from: usize, highest: usize) -> impl Iterator<Item = (usize, usize, bool)> {
    const MEM_FREE: u32 = 0x1_0000;
    let mut at = from;
    std::iter::from_fn(move || {
        if at > highest {
            return None;
        }
        // SAFETY: plain data, filled by the call.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is an out-parameter of the right size.
        let n = unsafe { VirtualQueryEx(GetCurrentProcess(), at as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        let start = info.BaseAddress as usize;
        let next = start.saturating_add(info.RegionSize);
        if n == 0 || info.RegionSize == 0 || next <= at {
            return None;
        }
        at = next;
        Some((start, info.RegionSize, info.State == MEM_FREE))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualFree};

    const M2: usize = 2 << 20;

    /// Taken regions and gaps too small are passed over, the start is
    /// aligned up, and nothing past the window's end is used.
    #[test]
    fn the_first_aligned_room_in_the_window() {
        let regions = [
            (0x1_0000_0000, 0x1000_0000, false), // taken
            (0x1_1000_0000, 0x10_0000, true),    // 1 MiB free: too small
            (0x1_1010_0000, 0x1000_0000, false), // taken
            (0x1_2010_0000, 0x4000_0000, true),  // 1 GiB free, not 2 MiB aligned
        ];
        let fit = |from, highest, size, align| first_fit(regions, from, highest, size, align);
        assert_eq!(fit(0x1_0000_0000, usize::MAX, 0x2000_0000, GRANULE), Some(0x1_2010_0000));
        assert_eq!(fit(0x1_0000_0000, usize::MAX, 0x2000_0000, 0), Some(0x1_2010_0000));
        assert_eq!(fit(0x1_0000_0000, usize::MAX, 0x2000_0000, M2), Some(0x1_2020_0000));
        assert_eq!(fit(0x1_0000_0000, usize::MAX, 0x8_0000, GRANULE), Some(0x1_1000_0000));
        assert_eq!(fit(0x1_0000_0000, usize::MAX, 0x8000_0000, GRANULE), None);
        assert_eq!(fit(0x1_0000_0000, 0x1_2010_0000 + 0x2000_0000 - 1, 0x2000_0000, GRANULE), Some(0x1_2010_0000));
        assert_eq!(fit(0x1_0000_0000, 0x1_2010_0000 + 0x1000_0000 - 1, 0x2000_0000, GRANULE), None);
        // A retry from further in: past the first place.
        assert_eq!(fit(0x1_2010_0000 + GRANULE, usize::MAX, 0x2000_0000, GRANULE), Some(0x1_2011_0000));
    }

    /// On this process's own addresses: a reservation lands in the window,
    /// aligned; the walk sees it taken; a second one goes elsewhere; a
    /// top-down request and a window with no room give nothing.
    #[test]
    fn reservations_land_in_the_window() {
        let (lowest, highest) = super::super::address_range(0);
        let release = |p: *mut c_void| {
            // SAFETY: a reservation of this test's, nothing in it.
            assert!(unsafe { VirtualFree(p, 0, MEM_RELEASE) } != 0);
        };
        let take = |size| reserve(lowest, highest, size, M2, MEM_RESERVE, PAGE_NOACCESS);
        let a = take(8 * M2).expect("room in the title's window");
        let at = a as usize;
        assert!(at >= lowest && at + 8 * M2 - 1 <= highest && at.is_multiple_of(M2), "{at:#x}");
        assert_eq!(regions(at, at).next(), Some((at, 8 * M2, false)));
        assert!(reserve(at, at + 8 * M2 - 1, M2, M2, MEM_RESERVE, PAGE_NOACCESS).is_none());
        assert!(reserve(lowest, highest, M2, M2, MEM_RESERVE | MEM_TOP_DOWN, PAGE_NOACCESS).is_none());
        let b = take(8 * M2).expect("more room in the title's window");
        assert!(b as usize >= at + 8 * M2 || (b as usize) + 8 * M2 <= at, "{b:p} overlaps {a:p}");
        release(b);
        release(a);
    }
}
