//! `memory, last minute`: once a minute, at info in every build, where the
//! process's memory is and what of it changed since the line before, so a
//! long run's log names what grows (N12-long: private bytes 22.9 -> 25.8 GB
//! and the working set 10.9 -> 14.9 GB over 40 minutes, and no line said
//! whose). Written by the driver cache's thread (`crate::drivercache`).
//!
//! The process: private bytes (what the system charges it), working set and
//! of it private, the PC's available memory. Then the address space by
//! kind, committed bytes (a walk of `VirtualQuery`, no names asked): the
//! title's heaps (private at console addresses), the title's pages (mapped
//! at console addresses), private memory at host addresses (the heaps of the
//! process, ours with the runtime's and the driver's, `HeapSummary`, and of
//! them the layer's own allocations with its blocks of 16 MB and more and
//! where they were made, `crate::heapcount`; write-
//! combined, the driver's buffers the CPU writes; the rest, big allocations
//! of ours, the runtime's and the driver's), mappings at host addresses (the
//! driver's shader cache and other files, sections). Last, the layer's own
//! host-device pools, by place (`crate::hostmem`).
//!
//! Off by default (its once-a-minute walk of the address space held the game for
//! seconds on players' PCs in 1.2); `LARP_MEMORY_LINE=1` turns it on.

/// Console addresses lie below this (as `crate::copystat`'s map).
const HOST: usize = 1 << 40;

/// The figures of a line, bytes: [`NAMES`]' order.
pub(crate) type Figures = [u64; 13];

const NAMES: [&str; 13] = [
    "private",
    "working set",
    "of it private",
    "PC available",
    "title heaps (private, console addresses)",
    "title pages (mapped, console addresses)",
    "host private: process heaps",
    "write-combined",
    "other",
    "host mappings (driver shader cache, files, sections)",
    "the layer's pools in the PC's memory",
    "on the card",
    "of the process heaps the layer's own allocations",
];

/// Whether the line is written.
pub(crate) fn on() -> bool {
    std::env::var_os("LARP_MEMORY_LINE").is_some_and(|v| v == "1")
}

/// Writes the line; `last` holds the figures of the line before (zeros at
/// first) and gets these.
pub(crate) fn line(last: &mut Figures, cache_views_mb: u64) {
    let now = figures();
    let [entries, room, high, shape_none, _] = crate::descriptor::table_figures();
    let [shapes_used, shapes] = crate::descriptor::shapes_in_use();
    tracing::info!(
        "memory, last minute (MB, change since the line before): {}; driver shader cache views {cache_views_mb} MB; the layer's own blocks of 16 MB and more: {}; the views' table: {entries} entries (room for {room}), views of placed memory made entries since the start: {high} at or above 1 TiB, {shape_none} with no shape number; placed views' shapes: {shapes_used} named in the last two minutes of {shapes} ever made (at most 4194304)",
        text(&now, last),
        ours().1
    );
    *last = now;
}

/// The line's text: each figure and its change.
fn text(now: &Figures, last: &Figures) -> String {
    let mb = |b: u64| (b >> 20) as i64;
    let first = last.iter().all(|&b| b == 0);
    let part = |i: usize| {
        if first {
            format!("{} {}", NAMES[i], mb(now[i]))
        } else {
            format!("{} {} ({:+})", NAMES[i], mb(now[i]), mb(now[i]) - mb(last[i]))
        }
    };
    let parts: Vec<String> = (0..NAMES.len()).map(part).collect();
    format!(
        "process: {}, {}, {}; {}; committed: {}, {}, {} ({}), {}, {}, {}; {}, {}",
        parts[0], parts[1], parts[2], parts[3], parts[4], parts[5], parts[6], parts[12], parts[7], parts[8], parts[9], parts[10], parts[11]
    )
}

fn figures() -> Figures {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    let [title_private, title_mapped, host_private, write_combined, host_mapped] = walk();
    let heaps = heaps().min(host_private);
    let account = crate::hostmem::now();
    [
        c.PagefileUsage as u64,
        c.WorkingSetSize as u64,
        crate::host::private_resident(),
        crate::host::available_physical_ram().unwrap_or(0),
        title_private,
        title_mapped,
        heaps,
        write_combined,
        host_private.saturating_sub(heaps),
        host_mapped,
        account.total(crate::hostmem::Place::Pc),
        account.total(crate::hostmem::Place::Card),
        ours().0,
    ]
}

/// The layer's own allocations alive (bytes) and its big blocks
/// (`crate::heapcount`); diagnostics builds count them in their own lines.
#[cfg(not(feature = "diagnostics"))]
fn ours() -> (u64, String) {
    (crate::heapcount::live(), crate::heapcount::big_blocks())
}

#[cfg(feature = "diagnostics")]
fn ours() -> (u64, String) {
    (0, "in the diagnostics lines".into())
}

/// Committed bytes of the address space: title private, title mapped, host
/// private (write-combined left out), write-combined, host mapped.
fn walk() -> [u64; 5] {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut sums = [0u64; 5];
    let mut at = 0usize;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        if m.State == MEM_COMMIT
            && let Some(i) = kind(m.AllocationBase as usize, m.Type, m.Protect)
        {
            sums[i] += m.RegionSize as u64;
        }
        match (m.BaseAddress as usize).checked_add(m.RegionSize) {
            Some(next) if next > at => at = next,
            _ => break,
        }
    }
    sums
}

/// The sum of [`walk`] a committed region counts in, `None` for programs
/// and libraries.
fn kind(allocation: usize, kind: u32, protect: u32) -> Option<usize> {
    use windows_sys::Win32::System::Memory::{MEM_MAPPED, MEM_PRIVATE, PAGE_WRITECOMBINE};
    let console = allocation < HOST;
    match kind {
        MEM_PRIVATE if console => Some(0),
        MEM_MAPPED if console => Some(1),
        MEM_PRIVATE if protect & PAGE_WRITECOMBINE != 0 => Some(3),
        MEM_PRIVATE => Some(2),
        MEM_MAPPED => Some(4),
        _ => None,
    }
}

/// Bytes committed by the process's heaps (`HeapSummary`).
fn heaps() -> u64 {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Memory::{GetProcessHeaps, HEAP_SUMMARY, HeapSummary};
    let mut handles: Vec<HANDLE> = vec![std::ptr::null_mut(); 256];
    // SAFETY: room for that many handles.
    let n = unsafe { GetProcessHeaps(handles.len() as u32, handles.as_mut_ptr()) } as usize;
    handles.truncate(n.min(handles.len()));
    handles
        .iter()
        .map(|&h| {
            let mut s = HEAP_SUMMARY { cb: size_of::<HEAP_SUMMARY>() as u32, ..Default::default() };
            // SAFETY: a heap of the process and a sized structure.
            if unsafe { HeapSummary(h, 0, &mut s) } != 0 { s.cbCommitted as u64 } else { 0 }
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, PAGE_READWRITE, PAGE_WRITECOMBINE};

    #[test]
    fn regions_count_by_place_and_kind() {
        assert_eq!(kind(0x1_0000_0000, MEM_PRIVATE, PAGE_READWRITE), Some(0));
        assert_eq!(kind(0x1_0000_0000, MEM_MAPPED, PAGE_READWRITE), Some(1));
        assert_eq!(kind(HOST + 0x1000, MEM_PRIVATE, PAGE_READWRITE), Some(2));
        assert_eq!(kind(HOST + 0x1000, MEM_PRIVATE, PAGE_READWRITE | PAGE_WRITECOMBINE), Some(3));
        assert_eq!(kind(HOST + 0x1000, MEM_MAPPED, PAGE_READWRITE), Some(4));
        assert_eq!(kind(HOST + 0x1000, MEM_IMAGE, PAGE_READWRITE), None);
    }

    #[test]
    fn the_line_gives_changes_after_the_first() {
        let mut now = [0u64; 13];
        now[0] = 3 << 30;
        let first = text(&now, &[0; 13]);
        assert!(first.starts_with("process: private 3072, "), "{first}");
        let mut later = now;
        later[0] += 100 << 20;
        let second = text(&later, &now);
        assert!(second.starts_with("process: private 3172 (+100), "), "{second}");
    }

    #[test]
    fn the_walk_sees_a_private_commit() {
        let before = walk()[0] + walk()[2];
        let held = vec![1u8; 64 << 20];
        let after = walk()[0] + walk()[2];
        assert!(after >= before + (32 << 20), "{before} -> {after}");
        drop(held);
        assert!(heaps() > 0);
    }
}
