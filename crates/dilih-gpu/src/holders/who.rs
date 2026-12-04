//! What the address-space walk (`super::log_memory_map`) says beyond bytes by kind:
//!
//! - **Where committed memory lies** (always, with the walk): of each kind's committed bytes,
//!   what is in the working set, what Windows trimmed but still holds in RAM (standby or
//!   modified pages: a touch is a soft fault), what is in a page file (a touch is a hard
//!   fault) and what was never touched ([`page_state`], from `QueryWorkingSetEx`'s answer for
//!   one page in sixteen). The memory-by-owner line ends with the same ([`out_text`]).
//! - **Whose the private memory is** (`DILIH_MEMORY_BREAKDOWN=1`, live, off by default): the
//!   walk names no owner for the driver's and other private memory (5 allocations of 1 GiB
//!   holding 3.1 GB, 39 of 32 MB holding 0.9 GB in run AO195). Windows keeps no owner of an
//!   allocation, so the memory is asked itself: of each private allocation at a host address
//!   up to eight pages that are in memory are read, and their words that point into a loaded
//!   program or library are counted by module ([`votes`]). Memory holding a module's objects
//!   holds pointers to its code (virtual tables, callbacks); memory with none is plain data.
//!   Heap segments (the system heap's signature) are counted by heap. Only counts are kept:
//!   no byte read is logged, and the title's own memory (console addresses) is not read.
//! - **Pages back from the page file** (`DILIH_PAGE_BACK=<MB>`, live, off by default): after
//!   a walk, up to that many MB of private pages found in a page file are read back in one
//!   batch (`PrefetchVirtualMemory`) and touched, on the walk's thread, so that the frame
//!   that needs them next does not wait for the disk. Meant to go with `DILIH_WS_FLOOR`,
//!   which keeps Windows from trimming them again. What it costs: that much RAM, taken from
//!   the standby list and other processes; with no RAM to spare Windows pages something else
//!   out, ours included, and the next walk reads it back: disk traffic every walk.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::Region;

pub(super) static BREAKDOWN: crate::live::Switch = crate::live::Switch::new("DILIH_MEMORY_BREAKDOWN", crate::live::one);
pub(super) static PAGE_BACK: crate::live::Switch = crate::live::Switch::new("DILIH_PAGE_BACK", crate::live::number);

/// A page in the working set; trimmed but in RAM; in a page file; never touched or not told.
pub(super) const STATES: usize = 4;
pub(super) const IN_FILE: usize = 2;

/// Where a page is, from `QueryWorkingSetEx`'s answer (`PSAPI_WORKING_SET_EX_BLOCK`): bit 0
/// valid (in the working set); else bits 22-23 its location (1 resident, 2 a page file).
pub(crate) fn page_state(answer: usize) -> usize {
    if answer & 1 != 0 {
        return 0;
    }
    match (answer >> 22) & 3 {
        1 => 1,
        2 => IN_FILE,
        _ => 3,
    }
}

/// The owners the lines name, by the walk's kinds: the title's heaps, heap segments, other
/// private memory (4 MiB allocations, 1 MB and more, smaller), write-combined.
const OWNERS: [(&str, &[usize]); 4] = [
    ("the title's heaps", &[0]),
    ("process heaps", &[3]),
    ("the driver's and other private memory", &[4, 6, 7]),
    ("write-combined (shared with the card, and card memory the CPU maps)", &[5]),
];

/// The last walk's bytes trimmed-but-in-RAM and in a page file, per owner of [`OWNERS`].
static OUT: [[AtomicU64; 4]; 2] = [const { [const { AtomicU64::new(0) }; 4] }; 2];
/// Since the start: MB asked back by [`page_back`], batches, ms they took.
static BACK: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// At the last walk: the PC's hard faults (a wrapping count), the frame, whether set.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn by_owner(states: &[[u64; 10]; STATES], state: usize) -> [u64; 4] {
    std::array::from_fn(|o| OWNERS[o].1.iter().map(|&k| states[state][k]).sum())
}

/// The line of where committed memory lies. `faults`: the PC's hard faults and the frames
/// since the walk before; `private`: the private working set and the shared commit (bytes).
pub(super) fn states_text(states: &[[u64; 10]; STATES], faults: Option<(u64, u64)>, private: Option<[u64; 2]>, back: [u64; 4]) -> String {
    let per: [[u64; 4]; STATES] = std::array::from_fn(|s| by_owner(states, s));
    let owners: Vec<String> =
        (0..4).map(|o| format!("{} {}/{}/{}/{}", OWNERS[o].0, per[0][o] >> 20, per[1][o] >> 20, per[2][o] >> 20, per[3][o] >> 20)).collect();
    let faults = match faults {
        Some((hard, frames)) => {
            format!("{hard} in {frames} frames ({:.1} a frame)", if frames == 0 { 0.0 } else { hard as f64 / frames as f64 })
        }
        None => "not counted yet".into(),
    };
    let private = match private {
        Some([ws, shared]) => format!(
            "private working set {} MB (Task Manager's Memory column), shared commit {} MB (sections: the title's page pool; not in the \
             process's commit)",
            ws >> 20,
            shared >> 20
        ),
        None => "private working set not told by this Windows".into(),
    };
    format!(
        "memory map, where committed private memory lies (1 page in 16 asked), MB in the working set / trimmed but in RAM / in a page \
         file / never touched: {}; in a page file {} MB in all, trimmed but in RAM {} MB; hard faults of the whole PC since the walk \
         before: {faults}; {private}; pages read back from the page file (DILIH_PAGE_BACK={}): {} MB in {} batches, {} ms, since the start",
        owners.join("; "),
        per[IN_FILE].iter().sum::<u64>() >> 20,
        per[1].iter().sum::<u64>() >> 20,
        back[0],
        back[1],
        back[2],
        back[3],
    )
}

/// For the memory-by-owner line: the last walk's memory out of the working set.
pub(crate) fn out_text() -> String {
    let at = |s: usize, o: usize| OUT[s][o].load(Relaxed) >> 20;
    format!(
        "out of the working set as last walked: in a page file {} MB (the title's heaps {}, process heaps {}, the driver's and other \
         private {}, write-combined {}), trimmed but still in RAM {} MB",
        (0..4).map(|o| at(1, o)).sum::<u64>(),
        at(1, 0),
        at(1, 1),
        at(1, 2),
        at(1, 3),
        (0..4).map(|o| at(0, o)).sum::<u64>(),
    )
}

/// The private working set and the shared commit (`PROCESS_MEMORY_COUNTERS_EX2`, Windows 11
/// 22H2 and later).
fn private_working_set() -> Option<[u64; 2]> {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: plain data the call fills in.
    let mut c: PROCESS_MEMORY_COUNTERS_EX2 = unsafe { std::mem::zeroed() };
    c.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
    // SAFETY: our own process and a sized structure.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) } != 0;
    ok.then_some([c.PrivateWorkingSetSize as u64, c.SharedCommitUsage as u64])
}

/// The walk's end: the states kept for [`out_text`], pages asked back, the line.
pub(super) fn walked(states: &[[u64; 10]; STATES], paged: &[(usize, usize)]) {
    for (s, kept) in [1, IN_FILE].into_iter().zip(&OUT) {
        for (o, bytes) in by_owner(states, s).into_iter().enumerate() {
            kept[o].store(bytes, Relaxed);
        }
    }
    let most = PAGE_BACK.get().min(4096);
    if most > 0 {
        page_back(&ranges(paged, (most as usize) << 20));
    }
    let (hard, frame) = (u64::from(crate::framelog::pc_counts()[crate::framelog::PC_PAGE_READS]), crate::frame::current());
    let faults = (LAST[2].swap(1, Relaxed) != 0)
        .then(|| ((hard as u32).wrapping_sub(LAST[0].load(Relaxed) as u32) as u64, frame.saturating_sub(LAST[1].load(Relaxed))));
    LAST[0].store(hard, Relaxed);
    LAST[1].store(frame, Relaxed);
    let back = [most, BACK[0].load(Relaxed), BACK[1].load(Relaxed), BACK[2].load(Relaxed)];
    tracing::info!(target: "dilih_gpu::framelog", "{}", states_text(states, faults, private_working_set(), back));
}

/// The pieces found in a page file (address, bytes; in address order) as ranges to read
/// back: neighbours joined, `most` bytes in all at most.
pub(super) fn ranges(paged: &[(usize, usize)], most: usize) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut left = most;
    for &(at, len) in paged {
        let len = len.min(left);
        if len == 0 {
            break;
        }
        left -= len;
        match out.last_mut() {
            Some((start, bytes)) if *start + *bytes == at => *bytes += len,
            _ => out.push((at, len)),
        }
    }
    out
}

/// Reads `ranges` back from the page file in one batch, then touches each page (read through
/// the kernel: a page gone meanwhile fails the read, it does not fault) so that it is in the
/// working set, where a floor (`DILIH_WS_FLOOR`) keeps it.
fn page_back(ranges: &[(usize, usize)]) {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Memory::{PrefetchVirtualMemory, WIN32_MEMORY_RANGE_ENTRY};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if ranges.is_empty() {
        return;
    }
    let started = std::time::Instant::now();
    let entries: Vec<WIN32_MEMORY_RANGE_ENTRY> =
        ranges.iter().map(|&(at, len)| WIN32_MEMORY_RANGE_ENTRY { VirtualAddress: at as *mut _, NumberOfBytes: len }).collect();
    // SAFETY: our own process and that many entries; ranges gone meanwhile are skipped by the call.
    unsafe { PrefetchVirtualMemory(GetCurrentProcess(), entries.len(), entries.as_ptr(), 0) };
    let mut byte = 0u8;
    for &(at, len) in ranges {
        for page in (at..at + len).step_by(4096) {
            // SAFETY: one byte into a local; the source may be anything.
            unsafe { ReadProcessMemory(GetCurrentProcess(), page as *const _, (&raw mut byte).cast(), 1, std::ptr::null_mut()) };
        }
    }
    BACK[0].fetch_add(ranges.iter().map(|r| r.1 as u64).sum::<u64>() >> 20, Relaxed);
    BACK[1].fetch_add(1, Relaxed);
    BACK[2].fetch_add(started.elapsed().as_millis() as u64, Relaxed);
}

/// Of `words`, how many point into each of `images` (start, end; sorted, apart).
pub(super) fn votes(words: &[usize], images: &[(usize, usize)], into: &mut [u32]) {
    for &w in words {
        let i = images.partition_point(|&(start, _)| start <= w);
        if i > 0 && w < images[i - 1].1 {
            into[i - 1] += 1;
        }
    }
}

/// An allocation's bytes shared out by its votes: `(image, bytes)` for each image voted for,
/// in proportion; nothing with fewer than [`LEAST`] votes in all (plain data).
pub(super) fn shares(bytes: u64, votes: &[u32]) -> Vec<(usize, u64)> {
    let all: u64 = votes.iter().map(|&v| u64::from(v)).sum();
    if all < LEAST {
        return Vec::new();
    }
    votes.iter().enumerate().filter(|(_, v)| **v > 0).map(|(i, &v)| (i, bytes * u64::from(v) / all)).collect()
}

/// Fewer pointers into code than this in an allocation's pages read: plain data.
const LEAST: u64 = 4;
/// Pages read of an allocation.
const PAGES: usize = 8;
/// The system heap's segment signature, at byte 16 of a segment; its heap's address at byte 40.
const SEGMENT: u32 = 0xFFEE_FFEE;

/// A module's file name, lower case.
fn module_name(base: usize) -> String {
    use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
    let mut path = [0u16; 512];
    // SAFETY: a buffer of the size given; a base that is no module gives 0.
    let len = unsafe { GetModuleFileNameW(base as _, path.as_mut_ptr(), path.len() as u32) } as usize;
    let path = String::from_utf16_lossy(&path[..len.min(path.len())]);
    match path.rsplit(['\\', '/']).next() {
        Some(name) if !name.is_empty() => name.to_ascii_lowercase(),
        _ => format!("an image at {base:#x}"),
    }
}

/// The breakdown's line (`DILIH_MEMORY_BREAKDOWN`): private allocations at host addresses
/// (kinds 3, 4, 6 of the walk) by the modules their memory points into and by heap.
pub(super) fn breakdown(regions: &[Region], kind: impl Fn(&Region) -> usize, whole: &HashMap<usize, usize>) -> String {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Memory::{GetProcessHeap, MEM_IMAGE, PAGE_GUARD, PAGE_NOACCESS};
    use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let started = std::time::Instant::now();
    // The images, by allocation: start and end.
    let mut images: Vec<(usize, usize)> = Vec::new();
    for r in regions.iter().filter(|r| r.4 == MEM_IMAGE) {
        match images.last_mut() {
            Some((start, end)) if *start == r.0 => *end = r.1 + r.2,
            _ => images.push((r.0, r.1 + r.2)),
        }
    }
    images.sort_unstable();
    // The allocations asked: their committed, readable regions.
    let mut allocations: Vec<(usize, usize, Vec<(usize, usize)>)> = Vec::new();
    for r in regions.iter().filter(|r| r.3 && r.5 & (PAGE_GUARD | PAGE_NOACCESS) == 0) {
        let k = kind(r);
        if !matches!(k, 3 | 4 | 6) {
            continue;
        }
        match allocations.last_mut() {
            Some((base, _, parts)) if *base == r.0 => parts.push((r.1, r.2)),
            _ => allocations.push((r.0, k, vec![(r.1, r.2)])),
        }
    }
    // SAFETY: plain calls on our own process.
    let (process, process_heap) = unsafe { (GetCurrentProcess(), GetProcessHeap() as usize) };
    let mut by_module = vec![0u64; images.len()];
    let (mut data, mut unread) = (0u64, 0u64);
    // Heap -> segments, bytes.
    let mut heaps: HashMap<usize, (u64, u64)> = HashMap::new();
    // (Kind, whole size) -> allocations, bytes, votes; then pages asked about and of them in memory.
    let mut groups: HashMap<(usize, usize), (u64, u64, Vec<u32>, [u64; 2])> = HashMap::new();
    let mut page = [0usize; 512];
    for (base, k, parts) in &allocations {
        let bytes: usize = parts.iter().map(|p| p.1).sum();
        // Up to `PAGES` pages, evenly over the committed bytes; the first is the allocation's first.
        let mut asked: Vec<[usize; 2]> = Vec::with_capacity(PAGES);
        for i in 0..PAGES.min(bytes / 4096) {
            let mut offset = (bytes / PAGES.min(bytes / 4096) * i) & !4095;
            for &(at, len) in parts {
                if offset < len {
                    asked.push([at + offset, 0]);
                    break;
                }
                offset -= len;
            }
        }
        // SAFETY: that many entries of two words each.
        if unsafe { K32QueryWorkingSetEx(process, asked.as_mut_ptr().cast(), (asked.len() * 16) as u32) } == 0 {
            asked.clear();
        }
        let mut voted = vec![0u32; images.len()];
        let mut read = 0;
        let size = whole.get(base).copied().unwrap_or(0);
        for a in asked.iter().filter(|a| a[1] & 1 != 0) {
            // Only pages in memory are read: a read would bring others in.
            let mut got = 0usize;
            // SAFETY: a page into a page-sized buffer; the source may be gone, the call then fails.
            unsafe { ReadProcessMemory(process, a[0] as *const _, page.as_mut_ptr().cast(), 4096, &mut got) };
            if got != 4096 {
                continue;
            }
            read += 1;
            if a[0] == *base && page[2] as u32 == SEGMENT {
                let heap = heaps.entry(page[5]).or_default();
                heap.0 += 1;
                heap.1 += bytes as u64;
            }
            votes(&page, &images, &mut voted);
        }
        let shared = shares(bytes as u64, &voted);
        if read == 0 {
            unread += bytes as u64;
        } else if shared.is_empty() {
            data += bytes as u64;
        }
        for &(i, b) in &shared {
            by_module[i] += b;
        }
        let group = groups.entry((*k, size)).or_insert_with(|| (0, 0, vec![0; images.len()], [0; 2]));
        group.3[0] += asked.len() as u64;
        group.3[1] += asked.iter().filter(|a| a[1] & 1 != 0).count() as u64;
        group.0 += 1;
        group.1 += bytes as u64;
        for (all, v) in group.2.iter_mut().zip(&voted) {
            *all += v;
        }
    }
    let names: Vec<String> = images.iter().map(|i| module_name(i.0)).collect();
    let mut modules: Vec<(u64, &str)> = by_module.iter().zip(&names).filter(|(b, _)| **b >= 1 << 20).map(|(b, n)| (*b, n.as_str())).collect();
    modules.sort_unstable_by(|a, b| b.cmp(a));
    let modules: Vec<String> = modules.iter().take(12).map(|(b, n)| format!("{n} {}", b >> 20)).collect();
    let mut heaps: Vec<(usize, (u64, u64))> = heaps.into_iter().collect();
    heaps.sort_unstable_by_key(|h| std::cmp::Reverse(h.1.1));
    let heaps: Vec<String> = heaps
        .iter()
        .take(8)
        .map(|(heap, (n, b))| {
            let name = if *heap == process_heap { "the process heap (ours, the C runtime's, the driver's malloc)".to_owned() } else { format!("a heap at {heap:#x}") };
            format!("{name} {} in {n} segments", b >> 20)
        })
        .collect();
    let mut groups: Vec<((usize, usize), (u64, u64, Vec<u32>, [u64; 2]))> = groups.into_iter().collect();
    groups.sort_unstable_by_key(|g| std::cmp::Reverse(g.1.1));
    let groups: Vec<String> = groups
        .iter()
        .take(20)
        .map(|((k, size), (n, bytes, voted, [asked, present]))| {
            let all: u64 = voted.iter().map(|&v| u64::from(v)).sum();
            let mut top: Vec<(u32, &str)> = voted.iter().zip(&names).filter(|(v, _)| **v > 0).map(|(v, n)| (*v, n.as_str())).collect();
            top.sort_unstable_by(|a, b| b.cmp(a));
            let top: Vec<String> = top.iter().take(3).map(|(v, n)| format!("{n} {} %", u64::from(*v) * 100 / all.max(1))).collect();
            format!(
                "{n} of {:.2} MB{}: {} MB, {} % of it in memory, {}",
                *size as f64 / (1 << 20) as f64,
                if *k == 3 { " (heap segments)" } else { "" },
                bytes >> 20,
                present * 100 / (*asked).max(1),
                if all < LEAST { "no pointers into code (plain data)".to_owned() } else { format!("pointing into {}", top.join(", ")) }
            )
        })
        .collect();
    format!(
        "memory breakdown (DILIH_MEMORY_BREAKDOWN, {} allocations, {} ms): private memory at host addresses outside write-combined, by \
         the module its pages point into (bytes shared out by pointers counted in up to {PAGES} pages of each allocation that are in \
         memory; an estimate), MB: {}; plain data (no pointers into code) {}; not in memory, not read {}; by heap: {}; the biggest \
         groups by size: {}",
        allocations.len(),
        started.elapsed().as_millis(),
        if modules.is_empty() { "none".to_owned() } else { modules.join(", ") },
        data >> 20,
        unread >> 20,
        if heaps.is_empty() { "no segments read".to_owned() } else { heaps.join(", ") },
        groups.join("; "),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_in_the_set_in_ram_in_a_file_or_nowhere() {
        assert_eq!(page_state(1), 0);
        assert_eq!(page_state(1 | 2 << 22), 0);
        assert_eq!(page_state(1 << 22), 1);
        assert_eq!(page_state(2 << 22), IN_FILE);
        assert_eq!(page_state(0), 3);
        assert_eq!(page_state(1 << 15), 3);
    }

    /// Windows' own answers: fresh memory is nowhere, touched it is in the working set, and
    /// let go of the working set it is still in RAM.
    #[test]
    fn windows_says_where_a_page_of_ours_is() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualUnlock};
        use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: memory of our own, freed below.
        unsafe {
            let at = VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast::<u8>();
            assert!(!at.is_null());
            let state = || {
                let mut asked = [at as usize, 0];
                assert_ne!(K32QueryWorkingSetEx(GetCurrentProcess(), asked.as_mut_ptr().cast(), 16), 0);
                page_state(asked[1])
            };
            assert_eq!(state(), 3, "never touched");
            at.write_volatile(7);
            assert_eq!(state(), 0, "touched");
            // Unlocking a page that is not locked takes it out of the working set.
            VirtualUnlock(at.cast(), 4096);
            assert_eq!(state(), 1, "trimmed: on the modified list, in RAM");
            assert_eq!(at.read_volatile(), 7);
            VirtualFree(at.cast(), 0, MEM_RELEASE);
        }
    }

    #[test]
    fn pieces_join_and_stop_at_the_most() {
        let paged = [(0x1000, 0x1000), (0x2000, 0x1000), (0x8000, 0x2000), (0x10000, 0x1000)];
        assert_eq!(ranges(&paged, usize::MAX), vec![(0x1000, 0x2000), (0x8000, 0x2000), (0x10000, 0x1000)]);
        assert_eq!(ranges(&paged, 0x3000), vec![(0x1000, 0x2000), (0x8000, 0x1000)]);
        assert!(ranges(&paged, 0).is_empty());
    }

    #[test]
    fn words_vote_for_the_image_they_point_into() {
        let images = [(0x1000, 0x2000), (0x5000, 0x9000)];
        let mut into = [0u32; 2];
        votes(&[0, 0xfff, 0x1000, 0x1fff, 0x2000, 0x5000, 0x8fff, 0x9000, usize::MAX], &images, &mut into);
        assert_eq!(into, [2, 2]);
        assert_eq!(shares(100, &into), vec![(0, 50), (1, 50)]);
        assert_eq!(shares(100, &[3, 0]), vec![], "too few to say");
        assert_eq!(shares(90, &[6, 0, 3]), vec![(0, 60), (2, 30)]);
    }

    /// The whole walk on this process: it ends, the heap's segments are found by their
    /// signature, and memory holding pointers into this program is counted as its.
    #[test]
    fn the_walk_names_heaps_and_modules_of_this_process() {
        // An allocation of 64 MB (its own allocation in the system heap) full of pointers to code.
        let pointers: Vec<usize> = vec![a_page_is_in_the_set_in_ram_in_a_file_or_nowhere as fn() as usize; 8 << 20];
        BREAKDOWN.get();
        crate::live::set_for_test("DILIH_MEMORY_BREAKDOWN", Some("1"));
        let line = super::super::walk().expect("the switch is on");
        crate::live::set_for_test("DILIH_MEMORY_BREAKDOWN", None);
        assert!(line.starts_with("memory breakdown (DILIH_MEMORY_BREAKDOWN, "), "{line}");
        assert!(line.contains("the process heap (ours, the C runtime's, the driver's malloc)"), "{line}");
        let exe = std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy().to_ascii_lowercase();
        assert!(line.contains(&format!("pointing into {exe} 100 %")), "{exe}: {line}");
        assert!(line.contains(&format!("64 MB, 100 % of it in memory, pointing into {exe} 100 %")), "{line}");
        assert_eq!(pointers.len(), 8 << 20);
    }

    #[test]
    fn the_lines_say_what_lies_where() {
        let mut states = [[0u64; 10]; STATES];
        states[0][0] = 1157 << 20;
        states[IN_FILE][0] = 900 << 20;
        states[1][3] = 300 << 20;
        states[IN_FILE][6] = 100 << 20;
        states[IN_FILE][4] = 20 << 20;
        states[3][5] = 9000 << 20;
        let line = states_text(&states, Some((300, 150)), Some([8000 << 20, 6236 << 20]), [256, 512, 2, 340]);
        assert!(line.contains("never touched: the title's heaps 1157/0/900/0; process heaps 0/300/0/0; the driver's and other private memory 0/0/120/0; write-combined (shared with the card, and card memory the CPU maps) 0/0/0/9000; in a page file 1020 MB in all, trimmed but in RAM 300 MB; hard faults of the whole PC since the walk before: 300 in 150 frames (2.0 a frame); private working set 8000 MB"), "{line}");
        assert!(line.ends_with("pages read back from the page file (DILIH_PAGE_BACK=256): 512 MB in 2 batches, 340 ms, since the start"), "{line}");
        assert!(states_text(&states, None, None, [0; 4]).contains("since the walk before: not counted yet; private working set not told by this Windows;"));
    }
}
