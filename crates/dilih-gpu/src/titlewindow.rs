//! (`DILIH_DLSS_WINDOW_HOLD=1`, off by default) The title's address window
//! is reserved whole while NVIDIA's libraries load, so their big
//! reservations go elsewhere. Ported from Darner (tyr0nsur/Darner, GPL-3.0,
//! `title_window.rs`, CodeFloe #238).
//!
//! Loading DLSS (`slSetD3DDevice`: NGX and CUDA) reserved 36,864 MB at
//! 0xf00000000 and 20,480 MB at 0x1800000000 on an RTX 4080, the same round
//! addresses at every start: inside [4 GiB, 128 GiB), where the title's
//! reservations go first (`dilih_hle`'s `xmem`, bottom-up) and where the
//! layer looks for ray-tracing structures (`dxr`, `memory`). The window's
//! largest free run fell from 53 GB to 4 GB; on smaller PCs a 2.2-2.5 GB
//! request of the title's was refused.
//!
//! With the switch every free run of the window is reserved (address space
//! only) for the time of the load and given back after it; the title's
//! reservations that pick their place wait for that time ([`allocating`]).

use std::sync::{OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// The window: [4 GiB, 128 GiB).
const LOWEST: usize = 4 << 30;
const HIGHEST: usize = 1 << 37;
/// Windows' allocation granularity.
const GRANULE: usize = 64 << 10;

static GATE: RwLock<()> = RwLock::new(());

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("DILIH_DLSS_WINDOW_HOLD"))
}

/// Held by a title reservation that picks its own place, so none falls in the
/// time the window is held. `None` (no lock) with the switch off.
pub fn allocating() -> Option<RwLockReadGuard<'static, ()>> {
    on().then(|| GATE.read().unwrap_or_else(|e| e.into_inner()))
}

/// The window's free runs reserved; given back when dropped.
pub(crate) struct Hold {
    runs: Vec<usize>,
    bytes: usize,
    _gate: RwLockWriteGuard<'static, ()>,
}

/// Holds the window when the switch is on.
pub(crate) fn hold() -> Option<Hold> {
    if !on() {
        return None;
    }
    let gate = GATE.write().unwrap_or_else(|e| e.into_inner());
    let (runs, bytes) = reserve_free_runs();
    tracing::info!(
        runs = runs.len(),
        mb = bytes >> 20,
        "title window [4, 128) GiB held while NVIDIA's libraries load (DILIH_DLSS_WINDOW_HOLD=1)"
    );
    Some(Hold { runs, bytes, _gate: gate })
}

impl Drop for Hold {
    fn drop(&mut self) {
        release(&self.runs);
        let (largest, _) = largest_free_run();
        tracing::info!(
            runs = self.runs.len(),
            mb = self.bytes >> 20,
            largest_free_mb = largest >> 20,
            "title window given back after NVIDIA's libraries loaded (DILIH_DLSS_WINDOW_HOLD=1)"
        );
    }
}

/// The window's free runs as granule-aligned (start, length), by `query`
/// (region at an address: base, size, free).
fn free_runs(query: impl Fn(usize) -> Option<(usize, usize, bool)>) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = LOWEST;
    while at < HIGHEST {
        let Some((base, size, free)) = query(at) else { break };
        let end = base.saturating_add(size).min(HIGHEST);
        if free {
            let start = at.max(base).next_multiple_of(GRANULE);
            let stop = end / GRANULE * GRANULE;
            if stop > start {
                out.push((start, stop - start));
            }
        }
        if end <= at {
            break;
        }
        at = end;
    }
    out
}

fn query(at: usize) -> Option<(usize, usize, bool)> {
    use windows_sys::Win32::System::Memory::{MEM_FREE, MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: plain data, filled by the call.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a query of our own address space into a structure of ours.
    let n = unsafe { VirtualQuery(at as *const std::ffi::c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
    (n != 0).then_some((info.BaseAddress as usize, info.RegionSize, info.State == MEM_FREE))
}

/// The largest free run of the window and the sum of them, bytes.
fn largest_free_run() -> (usize, usize) {
    let runs = free_runs(query);
    (runs.iter().map(|r| r.1).max().unwrap_or(0), runs.iter().map(|r| r.1).sum())
}

fn reserve_free_runs() -> (Vec<usize>, usize) {
    use windows_sys::Win32::System::Memory::{MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc};
    let (mut runs, mut bytes) = (Vec::new(), 0);
    for (start, len) in free_runs(query) {
        // SAFETY: address space only, in a run that was free.
        let got = unsafe { VirtualAlloc(start as *const std::ffi::c_void, len, MEM_RESERVE, PAGE_NOACCESS) };
        if !got.is_null() {
            runs.push(got as usize);
            bytes += len;
        }
    }
    (runs, bytes)
}

fn release(runs: &[usize]) {
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
    for &at in runs {
        // SAFETY: a reservation of ours, released whole.
        unsafe { VirtualFree(at as *mut std::ffi::c_void, 0, MEM_RELEASE) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_runs_are_cut_to_granules_inside_the_window() {
        const G: usize = GRANULE;
        // A taken run, a free one off the granule, a taken one, a free one past the top.
        let regions = [
            (LOWEST, 10 * G, false),
            (LOWEST + 10 * G, 5 * G + 4096, true),
            (LOWEST + 15 * G + 4096, 3 * G - 4096, false),
            (LOWEST + 18 * G, HIGHEST, true),
        ];
        let query = |at: usize| regions.iter().find(|(b, s, _)| at >= *b && at < b + s).copied();
        let runs = free_runs(query);
        assert_eq!(runs, [(LOWEST + 10 * G, 5 * G), (LOWEST + 18 * G, HIGHEST - LOWEST - 18 * G)]);
    }

    #[test]
    fn a_hold_leaves_no_free_run_and_gives_all_back() {
        let (runs, bytes) = reserve_free_runs();
        assert!(bytes > 0);
        // (Other test threads may free a little meanwhile.)
        let (_, free_now) = largest_free_run();
        assert!(free_now < bytes / 100, "{free_now} of {bytes} still free");
        release(&runs);
        let (_, free_after) = largest_free_run();
        assert!(free_after >= bytes - bytes / 100, "{free_after} of {bytes} free again");
    }
}
