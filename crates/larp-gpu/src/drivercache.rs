//! The graphics driver's shader cache files, mapped into the process, kept
//! out of its working set.
//!
//! NVIDIA's driver maps its disk cache of compiled shaders
//! (`%LOCALAPPDATA%\NVIDIA\DXCache\*.nvph`) whole into the process, and the
//! pages it has read stay in the process's working set: in one run at 1440p,
//! views of 8 and 2 GB with 6.9 GB of them in memory, of a working set of
//! 17.5 GB, while the PC had under 1 GB available and paged the layer's own
//! memory out (hundreds of reads from disk a second). They are pages of a
//! file, shared, so a task manager's private column never shows them.
//!
//! The driver reads its whole cache file in at the start (5 of the 8 GB in
//! the first two minutes, stale entries of earlier shader builds included)
//! and afterwards only the entries of the pipelines it makes. So each view
//! is taken out of the working set once, at the first look that finds it,
//! and never again (unless the PC runs short, below): what the start-up read
//! and nothing used since leaves, and every page the driver reads after that
//! stays where it is. A thread of its own looks every [`every`] seconds (the
//! driver maps one of its files only once loading is under way).
//! `VirtualUnlock` on memory that is not locked takes the pages out. They are
//! clean pages of a file, never in the page file: they go to the standby
//! list, still in memory and counted as available, and one read again is a
//! soft fault (or a read of the cache file, if the system has reused it).
//! Pieces of [`PIECE`] bytes with a pause between keep page faults of other
//! threads from waiting on the working set's lock for long.
//!
//! `LARP_DRIVER_CACHE_TRIM`: seconds between looks, 0 for none (default
//! [`DEFAULT_EVERY`]).
//!
//! Since 1.2.2 the looks stop after the first [`LOOKS`] (as in 1.1), unless the
//! memory line or the pressure re-trim is on: each look walks the address space,
//! and a look every minute all session hung the game for seconds (1.2). In 1.2 the
//! looks went on for the whole session, not the first [`LOOKS`] only: the
//! driver maps another of its files when it first compiles a pipeline with
//! no blob, which can be half an hour in (N12-long: at 22 minutes, a few
//! pipelines made without their blob, and the working set grew 1.8 GB in
//! ten seconds with no read from disk and the private bytes flat), and that
//! view is taken out once as well. And while the PC has less than
//! `LARP_DRIVER_CACHE_PRESSURE_MB` available (default [`DEFAULT_LOW_MB`], 0
//! never), every view is taken out again at each look: those pages are the
//! cheapest the system can have back (clean, a soft fault if read again),
//! where left in the working set the system trims the layer's and the
//! title's own pages beside them and reads them back from the page file.
//!
//! The thread also writes the `memory, last minute` line (`crate::memline`).

use std::time::Duration;

const DEFAULT_EVERY: u64 = 60;
/// Looks after which a view found new is said to be mapped late.
const LOOKS: u32 = 5;
/// Available memory under which views are taken out again, in MB.
// 0 = off by default: in 1.2 (3072) the re-trim each minute under memory pressure
// made the driver page its cache back in, hanging the game for seconds.
const DEFAULT_LOW_MB: u64 = 0;
const PIECE: usize = 64 << 20;

/// Seconds between looks, 0 for none.
fn every() -> u64 {
    std::env::var("LARP_DRIVER_CACHE_TRIM")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_EVERY)
}

/// `LARP_DRIVER_CACHE_PRESSURE_MB`: available MB under which every view is
/// taken out again at each look, 0 for never.
fn low_mb() -> u64 {
    std::env::var("LARP_DRIVER_CACHE_PRESSURE_MB")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_LOW_MB)
}

/// Whether the views are taken out again: the PC has under `low_mb`
/// available (and `low_mb` is not 0).
fn short_of_memory(available: u64, low_mb: u64) -> bool {
    low_mb != 0 && available < low_mb << 20
}

/// Whether a mapped file is the driver's shader cache, by its path as the
/// system gives it (`\Device\HarddiskVolume3\Users\...\NVIDIA\DXCache\x.nvph`).
fn is_driver_cache(path: &str) -> bool {
    path.to_ascii_lowercase().contains("\\nvidia\\dxcache\\")
}

/// Starts the thread once (the frame line's second calls this).
pub(crate) fn second() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let every = every();
        if every == 0 {
            tracing::info!(
                "driver shader cache: left in the working set (LARP_DRIVER_CACHE_TRIM=0)"
            );
            if !crate::memline::on() {
                return;
            }
        }
        let _ = std::thread::Builder::new()
            .name("larp driver cache trim".into())
            .spawn(move || run(every));
    });
}

fn run(every: u64) {
    let low_mb = low_mb();
    let line = crate::memline::on();
    let mut last: crate::memline::Figures = Default::default();
    let mut done = Vec::new();
    let mut looks = 0u32;
    loop {
        std::thread::sleep(Duration::from_secs(if every == 0 { 60 } else { every }));
        looks = looks.saturating_add(1);
        let found = if every == 0 { Vec::new() } else { find() };
        let cache_mb = found.iter().map(|v| v.1 as u64).sum::<u64>() >> 20;
        let views = fresh(found.clone(), &done);
        let available = crate::host::available_physical_ram().unwrap_or(u64::MAX);
        let (views, again) = if views.is_empty() && short_of_memory(available, low_mb) {
            (found, true)
        } else {
            (views, false)
        };
        if !views.is_empty() {
            let before = working_set();
            for &(base, len) in &views {
                take_out(base, len, Duration::from_millis(2));
            }
            let after = working_set();
            let mb = |b: u64| b >> 20;
            if again {
                tracing::info!(
                    "driver shader cache: the PC has {} MB available (under LARP_DRIVER_CACHE_PRESSURE_MB {low_mb}): {} views of {} MB taken out of the working set again; the working set {} -> {} MB",
                    mb(available),
                    views.len(),
                    mb(views.iter().map(|v| v.1 as u64).sum()),
                    mb(before),
                    mb(after),
                );
            } else {
                done.extend(views.iter().map(|v| v.0));
                tracing::info!(
                    "driver shader cache: {} views of {} MB taken out of the working set once{}; the working set {} -> {} MB",
                    views.len(),
                    mb(views.iter().map(|v| v.1 as u64).sum()),
                    if looks > LOOKS { " (mapped late)" } else { "" },
                    mb(before),
                    mb(after),
                );
            }
        }
        if line {
            crate::memline::line(&mut last, cache_mb);
        }
        // Each look walks the address space (`find`) while the title maps and
        // unmaps memory: in 1.2, looking every minute all session hung the game
        // for seconds each minute. As in 1.1, look only during the first LOOKS,
        // unless the memory line or the pressure re-trim was asked for.
        if looks >= LOOKS && !line && low_mb == 0 {
            break;
        }
    }
}

/// The views of `found` whose base is not among those taken out already.
fn fresh(found: Vec<(usize, usize)>, done: &[usize]) -> Vec<(usize, usize)> {
    found.into_iter().filter(|v| !done.contains(&v.0)).collect()
}

/// The views of the driver's shader cache in the process: base and length.
fn find() -> Vec<(usize, usize)> {
    use windows_sys::Win32::System::Memory::{MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery};
    use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut views = Vec::new();
    let mut at = 0usize;
    let mut name = [0u16; 1024];
    loop {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        let base = m.BaseAddress as usize;
        // One entry per view: its first region (a view's regions share its allocation base).
        if m.Type == MEM_MAPPED && m.AllocationBase as usize == base {
            // SAFETY: our own process; `name` holds that many characters.
            let n = unsafe {
                K32GetMappedFileNameW(
                    GetCurrentProcess(),
                    base as *const _,
                    name.as_mut_ptr(),
                    name.len() as u32,
                )
            };
            if n > 0 && is_driver_cache(&String::from_utf16_lossy(&name[..n as usize])) {
                views.push((base, view_len(base)));
            }
        }
        match base.checked_add(m.RegionSize) {
            Some(next) if next > at => at = next,
            _ => break,
        }
    }
    views
}

/// The length of the view at `base`: its regions while they share it as
/// their allocation base.
fn view_len(base: usize) -> usize {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut at = base;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0
            || m.AllocationBase as usize != base
        {
            return at - base;
        }
        at = m.BaseAddress as usize + m.RegionSize;
    }
}

/// Takes `[base, base + len)` out of the working set, [`PIECE`] bytes at a
/// time with `pause` between.
fn take_out(base: usize, len: usize, pause: Duration) {
    use windows_sys::Win32::System::Memory::VirtualUnlock;
    let mut at = base;
    while at < base + len {
        let n = PIECE.min(base + len - at);
        // SAFETY: a view of the process's own; on memory that is not locked the call
        // fails with ERROR_NOT_LOCKED and has taken the pages out of the working set.
        unsafe { VirtualUnlock(at as *const _, n) };
        at += n;
        std::thread::sleep(pause);
    }
}

/// The process's working set in bytes.
fn working_set() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.WorkingSetSize as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_is_taken_out_once() {
        let found = vec![(0x1000_0000, 8 << 30), (0x9000_0000, 2 << 30)];
        assert_eq!(fresh(found.clone(), &[]), found);
        assert_eq!(
            fresh(found.clone(), &[0x1000_0000]),
            vec![(0x9000_0000, 2 << 30)]
        );
        assert!(fresh(found, &[0x1000_0000, 0x9000_0000]).is_empty());
    }

    #[test]
    fn views_are_taken_out_again_only_when_short() {
        assert!(short_of_memory(2 << 30, 3072));
        assert!(!short_of_memory(4 << 30, 3072));
        assert!(!short_of_memory(0, 0));
    }

    #[test]
    fn names_the_driver_cache() {
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DXCache\408da91c99a368bd.nvph"
        ));
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DxCache\0002a91c.nvph"
        ));
        assert!(!is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\D3DSCache\31ef\a.dxcache-shm"
        ));
        assert!(!is_driver_cache(
            r"\Device\HarddiskVolume3\Windows\System32\locale.nls"
        ));
    }

    /// A touched view of a section is in the working set, and out of it
    /// after `take_out`; its bytes stay readable.
    #[test]
    fn takes_a_view_out_of_the_working_set() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            PAGE_READWRITE, UnmapViewOfFile,
        };
        use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const LEN: usize = 8 << 20;
        let resident = |base: usize| {
            let mut q: Vec<[usize; 2]> = (0..LEN / 4096).map(|i| [base + i * 4096, 0]).collect();
            // SAFETY: our own process; `q` holds that many entries of two words.
            assert!(
                unsafe {
                    K32QueryWorkingSetEx(
                        GetCurrentProcess(),
                        q.as_mut_ptr().cast(),
                        (q.len() * 16) as u32,
                    )
                } != 0
            );
            q.iter().filter(|e| e[1] & 1 != 0).count()
        };
        // SAFETY: a section of ours, mapped, written, read and unmapped here.
        unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                LEN as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, LEN).Value as *mut u8;
            assert!(!view.is_null());
            for i in (0..LEN).step_by(4096) {
                view.add(i).write(i as u8 | 1);
            }
            let base = view as usize;
            assert_eq!(resident(base), LEN / 4096);
            assert_eq!(view_len(base), LEN);
            take_out(base, LEN, Duration::ZERO);
            assert!(
                resident(base) < LEN / 4096 / 8,
                "{} pages still in the working set",
                resident(base)
            );
            assert!(
                (0..LEN)
                    .step_by(4096)
                    .all(|i| view.add(i).read() == i as u8 | 1)
            );
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.cast() });
            CloseHandle(section);
        }
    }
}
