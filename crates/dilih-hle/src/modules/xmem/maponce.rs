//! (`DILIH_MAP_ONCE=1`, off unless given; a live switch) The GPU view's page-mapping copies of
//! many ranges (`CopyPageMappingsBatchX`, `map_aliases`) with their locks taken once a call.
//!
//! One page after the other (`DILIH_MAP_THREADS=1`, soft copies, `DILIH_MAP_RUNS`), each range
//! took the page table ([`super::PHYSICAL`]) and the change of mapping
//! (`dilih_gpu::title_memory_remapping_in`, which waits for every read of title memory in place
//! to end) again, and each of its notes for the texture pass took that list's lock again, against
//! the DirectStorage workers that take it for every request. While the title streams (6,000 and
//! more mapping calls a second when the camera turns) its render thread stood in those takes:
//! the frame log's "remapping: N calls X ms (Y waiting for readers ...)", 10-37 ms in long
//! frames. With the switch:
//! * one page after the other ([`copies`]): the pending unmappings of every range applied first,
//!   then the page table and the change once for the call, each range done as `map_alias` did it
//!   alone, in order (the first that fails ends the call, as before), and the notes for the
//!   texture pass into their list at the end, under one taking of its lock, before the change is
//!   let go (`dilih_gpu::title_memory_notes_gathered`);
//! * side by side (the groups of 64 pages, which take the locks once a group already,
//!   [`groups_gathered`]): each group's notes for the texture pass gathered the same way.
//!
//! What it costs: readers of title memory in place wait for the whole call, not a range. What
//! does not change: every page ends as the call left it, in the same views (the same calls on the
//! page table in the same order), and the texture pass's list holds every changed range whenever
//! the change of mapping is let go.
//!
//! After readmet3xt-lab/foxhound 9d16e4d (`VICTORY_MAP_ONCE`), itself after
//! trustno1-coder/VIctory-NVIDIA 59605c93 (there the worst frame while the world streams went
//! from 300-555 ms to 170-210 ms).
//!
//! A line every 10 s while anything was counted (target `dilih_hle::modules::xmem::maponce`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{Busy, DEFER, affected, alias_held, joined_spans, notejoin, physical, remapping_in};

/// Whether a copy of many ranges takes its locks once (`DILIH_MAP_ONCE=1`).
///
/// A live switch (`DILIH_LIVE_FILE`). `map_aliases` reads it once per call, as the call begins,
/// so a call is done wholly one way or the other: both leave the same pages mapped in the same
/// views and the same notes, and the gathered notes are in the texture pass's list before the
/// call lets go of the change of mapping. A change between two calls is no harm.
pub(super) fn on() -> bool {
    #[cfg(test)]
    if let Some(forced) = FORCED.with(std::cell::Cell::get) {
        return forced;
    }
    static SWITCH: dilih_gpu::live::Switch = dilih_gpu::live::Switch::new("DILIH_MAP_ONCE", dilih_gpu::live::one);
    SWITCH.on()
}

#[cfg(test)]
thread_local! {
    /// (Tests) The switch on this thread alone.
    pub(super) static FORCED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Since the last line: calls done once, their ranges, groups gathered, their pages.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const CALLS: usize = 0;
const RANGES: usize = 1;
const GROUPS: usize = 2;
const GROUP_PAGES: usize = 3;

/// The copies' `ranges` (destination, source or 0 to unmap, bytes), one after the other, as
/// `map_alias_in` does each (`alone`: as `map_alias`, which counts `DILIH_MAP_RUNS`' touches),
/// under [`super::PHYSICAL`] and the change of mapping taken once. False at the first range that
/// fails.
pub(super) fn copies(ranges: &[(u64, u64, u64)], alone: bool) -> bool {
    if ranges.is_empty() {
        return true;
    }
    let ranges: Vec<(usize, usize, usize)> = ranges.iter().map(|&(to, from, len)| (to as usize, from as usize, len as usize)).collect();
    // What `map_alias_in` does before its locks, for every range: the pending unmappings
    // (`DILIH_MAP_DEFER`) are older than the call, so applying them all first leaves what applying
    // each before its range left. (An unmapping is not deferred here: as with the switch off.)
    for &(to, from, len) in &ranges {
        if from != 0 {
            dilih_gpu::loadmeter::gpu_view(to, len);
            super::super::pagekinds::gpu_view(to, len);
        }
        DEFER.before(to, len);
        if from != 0 {
            DEFER.before(from, len);
        }
    }
    let ok = {
        let _busy = Busy::begin();
        let mut physical = physical();
        // Every address any range takes away or maps, even for a moment: a range's views are in
        // its own, and what a later range cuts of an earlier one's lies in that earlier's.
        let spans = joined_spans(ranges.iter().map(|&(to, _, len)| affected(&physical, to, len)).collect());
        let _changing = remapping_in(&spans);
        dilih_gpu::title_memory_notes_gathered(|| {
            let _joined = notejoin::scope();
            ranges.iter().all(|&(to, from, len)| alias_held(&mut physical, to, from, len, alone))
        })
    };
    COUNTS[CALLS].fetch_add(1, Relaxed);
    COUNTS[RANGES].fetch_add(ranges.len() as u64, Relaxed);
    line();
    ok
}

/// `f`, a group of `pages` pages changed side by side under its locks, with its notes for the
/// texture pass into their list at its end, under one taking of its lock.
pub(super) fn groups_gathered<R>(pages: usize, f: impl FnOnce() -> R) -> R {
    let r = dilih_gpu::title_memory_notes_gathered(f);
    COUNTS[GROUPS].fetch_add(1, Relaxed);
    COUNTS[GROUP_PAGES].fetch_add(pages as u64, Relaxed);
    line();
    r
}

/// The line, every 10 s while anything was counted.
fn line() {
    if cfg!(test) {
        return;
    }
    static LAST_MS: AtomicU64 = AtomicU64::new(0);
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    let now = EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64;
    let last = LAST_MS.load(Relaxed);
    if now < last + 10_000 || LAST_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let counts: [u64; 4] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    let queue = dilih_gpu::title_memory_notes_gathered_counts();
    tracing::info!("{}", text(on(), (now - last) as f64 / 1e3, &counts, &queue));
}

/// The line's text: `counts` as [`COUNTS`], `queue` the texture pass's list: ranges recorded at
/// a gathering's end, and takes of its lock.
fn text(on: bool, secs: f64, counts: &[u64; 4], queue: &[u64; 2]) -> String {
    let [calls, ranges, groups, pages] = *counts;
    // A range at a time took the page table and the change of mapping each.
    let saved = 2 * ranges.saturating_sub(calls);
    format!(
        "page-mapping copies the once-per-call way, last {secs:.1} s (DILIH_MAP_ONCE={}): {calls} calls of {ranges} ranges \
         under the page table and the change of mapping taken once each ({saved} lock takes saved); {groups} groups of \
         {pages} pages side by side with their notes gathered; texture-pass notes: {} ranges in {} takes of its list's lock \
         ({} takes saved)",
        u8::from(on),
        queue[0],
        queue[1],
        queue[0].saturating_sub(queue[1]),
    )
}

#[cfg(test)]
mod tests {
    use super::super::{
        MEM_RESERVE, ONE_AT_A_TIME, PAGE, PAGE_READWRITE, PAGES_64K, XMemAllocatePhysicalPages, XMemFreePhysicalPages,
        XMemMapPhysicalPages, XMemVirtualAlloc, map_aliases,
    };
    use super::*;

    const P: usize = PAGE;
    const Q: u64 = PAGE as u64;

    #[test]
    fn the_line_says_what_was_saved() {
        let t = text(true, 10.0, &[120, 3400, 50, 3200], &[6600, 170]);
        assert!(t.contains("(DILIH_MAP_ONCE=1): 120 calls of 3400 ranges"), "{t}");
        assert!(t.contains("(6560 lock takes saved)"), "{t}");
        assert!(t.contains("50 groups of 3200 pages"), "{t}");
        assert!(t.contains("6600 ranges in 170 takes of its list's lock (6430 takes saved)"), "{t}");
        let idle = text(false, 10.0, &[0; 4], &[0; 2]);
        assert!(idle.contains("=0): 0 calls of 0 ranges") && idle.contains("(0 lock takes saved)"), "{idle}");
    }

    fn shown(base: usize, n: usize) -> Vec<Option<u64>> {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        (0..n)
            .map(|k| {
                let at = base + k * P;
                // SAFETY: plain data filled in by the query.
                let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
                // SAFETY: a valid out pointer of the right size.
                assert_ne!(unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) }, 0);
                // SAFETY: read only when committed (a view of ours).
                (info.State != MEM_RESERVE).then(|| unsafe { (at as *const u64).read_volatile() })
            })
            .collect()
    }

    /// The same copies, a range at a time and once per call, leave the same pages showing the
    /// same bytes, the same pages unmapped and the same views in our books.
    #[test]
    fn once_leaves_what_a_range_at_a_time_leaves() {
        ONE_AT_A_TIME.with(|o| o.set(true));
        const N: usize = 16;
        let (mut pages, mut given) = (vec![0usize; N], N);
        assert_eq!(XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()), 1);
        let reserve = || XMemVirtualAlloc(std::ptr::null_mut(), N * P, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        let (pool, a, b) = (reserve(), reserve(), reserve());
        assert!(pool != 0 && a != 0 && b != 0);
        assert_eq!(XMemMapPhysicalPages(pool as *mut _, N, pages.as_ptr()) as usize, pool);
        // SAFETY: mapped read-write.
        unsafe {
            for k in 0..N {
                ((pool + k * P) as *mut u64).write(7000 + k as u64);
            }
        }
        let before = COUNTS[CALLS].load(Relaxed);
        for (i, heap) in [a, b].into_iter().enumerate() {
            FORCED.with(|f| f.set(Some(i == 1)));
            let fill: Vec<(u64, u64, u64)> = (0..N as u64).map(|k| (heap as u64 + k * Q, pool as u64 + k * Q, Q)).collect();
            assert!(map_aliases(&fill));
            // Unmapped runs, a constant page repeated, pool pages out of order, a page mapped twice
            // in one call (the later wins).
            let mut batch: Vec<(u64, u64, u64)> = vec![(heap as u64 + 2 * Q, 0, 3 * Q)];
            batch.extend((5..9).map(|k| (heap as u64 + k * Q, pool as u64 + 15 * Q, Q)));
            batch.push((heap as u64 + 9 * Q, pool as u64 + 3 * Q, 2 * Q));
            batch.push((heap as u64 + 12 * Q, 0, Q));
            batch.push((heap as u64 + 13 * Q, pool as u64, Q));
            batch.push((heap as u64 + 13 * Q, pool as u64 + Q, Q));
            assert!(map_aliases(&batch));
            FORCED.with(|f| f.set(None));
        }
        assert_eq!(COUNTS[CALLS].load(Relaxed) - before, 2, "the once way took both of b's calls");
        let expect: Vec<Option<u64>> = (0..N)
            .map(|k| match k {
                2..=4 | 12 => None,
                5..=8 => Some(7015),
                9 | 10 => Some(7003 + (k - 9) as u64),
                13 => Some(7001),
                _ => Some(7000 + k as u64),
            })
            .collect();
        assert_eq!(shown(a, N), expect, "a range at a time");
        assert_eq!(shown(b, N), expect, "once per call");
        let views = |base: usize| -> Vec<(usize, usize, usize)> {
            let physical = physical();
            physical.views.range(base..base + N * P).map(|(at, (len, s))| (at - base, *len, s.index)).collect()
        };
        assert_eq!(views(a), views(b), "the same views in the books");
        // A source page not mapped ends the call there, either way.
        for (i, heap) in [a, b].into_iter().enumerate() {
            FORCED.with(|f| f.set(Some(i == 1)));
            let bad = [(heap as u64, pool as u64 + 15 * Q, Q), (heap as u64 + Q, heap as u64 + 2 * Q, Q), (heap as u64 + 14 * Q, 0, Q)];
            assert!(!map_aliases(&bad));
            FORCED.with(|f| f.set(None));
        }
        assert_eq!(shown(a, N), shown(b, N));
        assert_eq!(views(a), views(b));
        for base in [a, b, pool] {
            assert_eq!(XMemMapPhysicalPages(base as *mut _, N, std::ptr::null()) as usize, base);
        }
        assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
        ONE_AT_A_TIME.with(|o| o.set(false));
    }
}
