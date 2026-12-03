//! (`DILIH_UNMAP_RUNS=1`, off unless given) The title's CPU-view unmappings
//! of pages that follow each other, in one `XMemMapPhysicalPagesScatter`
//! call (or one deferred run of `DILIH_MAP_DEFER`), done as one unmapping of
//! the range instead of one call per page.
//!
//! Why: a view here can hold many pages (`XMemMapPhysicalPages` maps a run of
//! consecutive pages of a section as one view). Taking one page out of it
//! unmaps the whole view and maps what stays of it again ([`super::unmap`]),
//! with the notes of both (guards, views, the GPU side). A scatter that
//! clears k pages of an S-page view page by page therefore makes about 2k
//! system calls on views of up to S pages and k sets of notes over up to S
//! pages, on the title's frame thread; one unmapping of the k pages makes
//! one cut. AO82 had frames with 229 mapping calls taking 65-80 ms
//! (0.3 ms a call) while the calls of a usual second took 13 us each.
//!
//! What stays the same: each page ends as the page-by-page path leaves it
//! (unmapped, or showing what it showed); the pages around the run are mapped
//! again once, as the first page-by-page step does. Only unmappings join: a
//! page asked for (page number not 0) stays where it is in the order, and
//! no run reaches over one. An address in the private graphics heap
//! (`DILIH_HEAP_TWIN`) never joins (the call leaves those alone page by page).
//! What differs is only how the placeholders under the run are cut, which no
//! later call depends on (a later map splits what it needs).
//!
//! Counted with the switch on or off (a line every 5 s, target
//! `dilih_hle::modules::xmem::unmapruns`): the scatter calls and their time,
//! their entries and unmappings, the runs of two or more unmappings that
//! follow each other (what the switch would join), the runs joined, and of
//! every unmapping (any path) the views it cut and the pages it mapped again
//! because of the cuts.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::PAGE;

/// Whether runs of unmappings are joined (`DILIH_UNMAP_RUNS=1`).
pub(super) fn on() -> bool {
    #[cfg(test)]
    if let Some(forced) = FORCED.with(std::cell::Cell::get) {
        return forced;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("DILIH_UNMAP_RUNS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("the title's unmappings of pages that follow each other in one call are done as one (DILIH_UNMAP_RUNS=1)");
        }
        on
    })
}

#[cfg(test)]
thread_local! {
    /// (Tests) The switch on this thread alone.
    pub(super) static FORCED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// A piece of a scatter call, in the call's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Segment {
    /// `pages` unmappings from `at` on, one page after the other: one call.
    Run { at: usize, pages: usize },
    /// The entries `[from, to)`: as the call does them.
    Each { from: usize, to: usize },
}

/// The call's `entries` (address, page number; 0 unmaps) cut into runs of
/// two or more unmappings of pages that follow each other, and what lies
/// between them. `alone`: an address that never joins.
pub(super) fn segments(entries: &[(usize, usize)], alone: impl Fn(usize) -> bool) -> Vec<Segment> {
    let joins = |&(at, page): &(usize, usize)| page == 0 && at.is_multiple_of(PAGE) && !alone(at);
    let mut out: Vec<Segment> = Vec::new();
    let each = |out: &mut Vec<Segment>, i: usize| match out.last_mut() {
        Some(Segment::Each { to, .. }) if *to == i => *to = i + 1,
        _ => out.push(Segment::Each { from: i, to: i + 1 }),
    };
    let mut i = 0;
    while i < entries.len() {
        if joins(&entries[i]) {
            let mut j = i + 1;
            while j < entries.len() && joins(&entries[j]) && entries[j - 1].0.checked_add(PAGE) == Some(entries[j].0) {
                j += 1;
            }
            if j - i >= 2 {
                out.push(Segment::Run { at: entries[i].0, pages: j - i });
                i = j;
                continue;
            }
        }
        each(&mut out, i);
        i += 1;
    }
    out
}

const CALLS: usize = 0;
const CALL_NS: usize = 1;
const CALL_MAX_NS: usize = 2;
const ENTRIES: usize = 3;
const UNMAPS: usize = 4;
const RUNS: usize = 5;
const RUN_PAGES: usize = 6;
const JOINED: usize = 7;
const JOINED_PAGES: usize = 8;
const CUTS: usize = 9;
const AGAIN_PAGES: usize = 10;
static N: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

/// A scatter call's entries looked at: its unmappings and the runs among
/// them (what the switch joins, whether it is on or not).
pub(super) fn looked(entries: &[(usize, usize)], segments: &[Segment]) {
    N[ENTRIES].fetch_add(entries.len() as u64, Relaxed);
    N[UNMAPS].fetch_add(entries.iter().filter(|e| e.1 == 0).count() as u64, Relaxed);
    for s in segments {
        if let Segment::Run { pages, .. } = *s {
            N[RUNS].fetch_add(1, Relaxed);
            N[RUN_PAGES].fetch_add(pages as u64, Relaxed);
        }
    }
}

/// A run of `pages` unmapped as one.
pub(super) fn joined(pages: usize) {
    N[JOINED].fetch_add(1, Relaxed);
    N[JOINED_PAGES].fetch_add(pages as u64, Relaxed);
}

/// An unmapping cut a view: `again` of its pages were mapped again.
pub(super) fn cut(again: usize) {
    N[CUTS].fetch_add(1, Relaxed);
    N[AGAIN_PAGES].fetch_add(again as u64, Relaxed);
}

/// A scatter call, timed while it lives.
pub(super) struct Call(std::time::Instant);

impl Call {
    pub(super) fn begin() -> Call {
        Call(std::time::Instant::now())
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        let ns = self.0.elapsed().as_nanos() as u64;
        N[CALLS].fetch_add(1, Relaxed);
        N[CALL_NS].fetch_add(ns, Relaxed);
        N[CALL_MAX_NS].fetch_max(ns, Relaxed);
        line();
    }
}

/// The counts since the last line, every 5 s while anything was counted.
fn line() {
    // (Tests read the counts as they run.)
    if cfg!(test) {
        return;
    }
    static LAST_MS: AtomicU64 = AtomicU64::new(0);
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    let now = EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64;
    let last = LAST_MS.load(Relaxed);
    if now < last + 5000 || LAST_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let n: [u64; 11] = std::array::from_fn(|i| N[i].swap(0, Relaxed));
    tracing::info!(
        "unmap runs (DILIH_UNMAP_RUNS={}), last {:.1} s: scatter calls {} in {:.1} ms (longest {:.1} ms), {} entries, {} of them \
         unmappings; runs of unmappings that follow each other {} ({} pages), joined {} ({} pages); views cut by an unmapping \
         (any path) {}, their pages mapped again {}",
        u8::from(on()),
        (now - last) as f64 / 1e3,
        n[CALLS],
        n[CALL_NS] as f64 / 1e6,
        n[CALL_MAX_NS] as f64 / 1e6,
        n[ENTRIES],
        n[UNMAPS],
        n[RUNS],
        n[RUN_PAGES],
        n[JOINED],
        n[JOINED_PAGES],
        n[CUTS],
        n[AGAIN_PAGES],
    );
}

#[cfg(test)]
mod tests {
    use super::super::{
        MEM_RESERVE, PAGE_READWRITE, PAGES_64K, XMemAllocatePhysicalPages, XMemFreePhysicalPages, XMemMapPhysicalPages,
        XMemMapPhysicalPagesScatter, XMemVirtualAlloc,
    };
    use super::*;

    const P: usize = PAGE;

    #[test]
    fn runs_are_unmappings_of_pages_that_follow_each_other() {
        let none = |_: usize| false;
        // Two runs around a map; a lone unmapping stays as it is.
        let e = [(10 * P, 0), (11 * P, 0), (12 * P, 0), (20 * P, 7), (30 * P, 0), (31 * P, 0), (40 * P, 0)];
        assert_eq!(
            segments(&e, none),
            vec![
                Segment::Run { at: 10 * P, pages: 3 },
                Segment::Each { from: 3, to: 4 },
                Segment::Run { at: 30 * P, pages: 2 },
                Segment::Each { from: 6, to: 7 },
            ]
        );
        // Not in order, a gap, a map between: nothing joins.
        let e = [(11 * P, 0), (10 * P, 0), (13 * P, 0), (14 * P, 5), (15 * P, 0)];
        assert_eq!(segments(&e, none), vec![Segment::Each { from: 0, to: 5 }]);
        // A map breaks a run; the pages on each side join if two or more.
        let e = [(P, 0), (2 * P, 0), (3 * P, 9), (4 * P, 0), (5 * P, 0)];
        assert_eq!(
            segments(&e, none),
            vec![Segment::Run { at: P, pages: 2 }, Segment::Each { from: 2, to: 3 }, Segment::Run { at: 4 * P, pages: 2 }]
        );
        // An address that may not join breaks the run.
        let e = [(P, 0), (2 * P, 0), (3 * P, 0), (4 * P, 0)];
        assert_eq!(
            segments(&e, |at| at == 3 * P),
            vec![Segment::Run { at: P, pages: 2 }, Segment::Each { from: 2, to: 4 }]
        );
        // Misaligned addresses do not join; the end of the address space does not wrap.
        let e = [(P + 4, 0), (2 * P + 4, 0), (usize::MAX - P + 1, 0), (0, 0)];
        assert_eq!(segments(&e, none), vec![Segment::Each { from: 0, to: 4 }]);
        assert!(segments(&[], none).is_empty());
    }

    /// Of a call's segments, every entry once and in order.
    #[test]
    fn segments_cover_every_entry_in_order() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..2000 {
            let n = (next() % 24) as usize;
            let mut at = (next() % 8) as usize * P;
            let entries: Vec<(usize, usize)> = (0..n)
                .map(|_| {
                    at += [P, P, P, 2 * P, 0][(next() % 5) as usize];
                    (at, if next() % 3 == 0 { 1 + (next() % 9) as usize } else { 0 })
                })
                .collect();
            let mut i = 0;
            for s in segments(&entries, |a| a.is_multiple_of(7 * P)) {
                match s {
                    Segment::Run { at, pages } => {
                        assert!(pages >= 2);
                        for k in 0..pages {
                            assert_eq!(entries[i + k], (at + k * P, 0));
                            assert!(!(at + k * P).is_multiple_of(7 * P));
                        }
                        i += pages;
                    }
                    Segment::Each { from, to } => {
                        assert_eq!(from, i);
                        assert!(to > from);
                        i = to;
                    }
                }
            }
            assert_eq!(i, entries.len());
        }
    }

    /// Whether `at` is mapped (committed) or a reservation.
    fn state(at: usize) -> u32 {
        // SAFETY: a plain query.
        unsafe {
            let mut info: windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            windows_sys::Win32::System::Memory::VirtualQuery(at as *const _, &mut info, size_of_val(&info));
            info.State
        }
    }

    /// The views over `[base, base + len)`, as offsets from `base` and sizes.
    fn views(base: usize, len: usize) -> Vec<(usize, usize)> {
        super::super::physical().views.range(base..base + len).map(|(&at, v)| (at - base, v.0)).collect()
    }

    /// The same pages cleared from a view of many pages, page by page and
    /// joined, on both paths of the call (one page after the other, and side
    /// by side): what stays shows the same bytes, what was cleared is a
    /// reservation, and the views left are the same.
    #[test]
    fn a_joined_run_leaves_what_page_by_page_leaves() {
        for one_at_a_time in [true, false] {
            super::super::ONE_AT_A_TIME.with(|o| o.set(one_at_a_time));
            const N: usize = 16;
            let (mut pages, mut given) = (vec![0usize; N], N);
            assert_eq!(XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()), 1);
            let reserve = || XMemVirtualAlloc(std::ptr::null_mut(), N * P, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
            let (a, b) = (reserve(), reserve());
            assert!(a != 0 && b != 0);
            for base in [a, b] {
                assert_eq!(XMemMapPhysicalPages(base as *mut _, N, pages.as_ptr()) as usize, base);
            }
            // SAFETY: mapped read-write; both show the same pages.
            unsafe {
                for k in 0..N {
                    ((a + k * P) as *mut u64).write(1000 + k as u64);
                }
            }
            let big = views(a, N * P).iter().any(|v| v.1 > P);
            // Pages 3 to 10 cleared, then a lone page 13 and a map of page 14 again.
            let call = |base: usize| -> (Vec<*mut std::ffi::c_void>, Vec<usize>) {
                let mut at: Vec<usize> = (3..11).map(|k| base + k * P).collect();
                at.extend([base + 13 * P, base + 14 * P]);
                let mut p = vec![0usize; 8];
                p.extend([0, pages[14]]);
                (at.into_iter().map(|a| a as *mut _).collect(), p)
            };
            let [cuts0, joined0] = [CUTS, JOINED].map(load);
            FORCED.with(|f| f.set(Some(false)));
            let (at, p) = call(a);
            assert_eq!(XMemMapPhysicalPagesScatter(at.as_ptr(), at.len(), p.as_ptr()), 1);
            let cuts_each = load(CUTS) - cuts0;
            FORCED.with(|f| f.set(Some(true)));
            let cuts1 = load(CUTS);
            let (at, p) = call(b);
            assert_eq!(XMemMapPhysicalPagesScatter(at.as_ptr(), at.len(), p.as_ptr()), 1);
            let cuts_joined = load(CUTS) - cuts1;
            FORCED.with(|f| f.set(None));
            assert!(load(JOINED) > joined0, "the run of 8 was joined");
            for base in [a, b] {
                for k in 0..N {
                    let cleared = (3..11).contains(&k) || k == 13;
                    if cleared {
                        assert_eq!(state(base + k * P), MEM_RESERVE, "page {k} cleared");
                    } else {
                        // SAFETY: mapped read-write.
                        assert_eq!(unsafe { ((base + k * P) as *const u64).read() }, 1000 + k as u64, "page {k} shows its bytes");
                    }
                }
            }
            // The views cover the same pages (how they are cut may differ).
            let pages_of = |base: usize| -> Vec<usize> {
                views(base, N * P).into_iter().flat_map(|(at, len)| (at / P)..(at + len) / P).collect()
            };
            assert_eq!(pages_of(a), pages_of(b));
            if big && one_at_a_time {
                // (Other tests' calls may count too: more than ours, never fewer.)
                assert!(cuts_each >= 8, "page by page, every page cut the view: {cuts_each}");
                eprintln!("views cut: page by page {cuts_each}, joined {cuts_joined}");
            }
            for base in [a, b] {
                assert_eq!(XMemMapPhysicalPages(base as *mut _, N, std::ptr::null()) as usize, base);
            }
            assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
            super::super::ONE_AT_A_TIME.with(|o| o.set(false));
        }
    }

    fn load(i: usize) -> u64 {
        N[i].load(Relaxed)
    }
}
