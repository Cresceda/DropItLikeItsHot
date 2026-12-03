//! (`DILIH_MAP_JOIN=1`, off unless given) The notes of a change of mapping made once over the
//! pages it changes together, and the GPU view's page-mapping copies of pages that follow each
//! other changed together.
//!
//! Why: every page a mapping call takes away or maps is told to the GPU side
//! (`dilih_gpu::title_memory_unmapping`, `title_memory_remapped`), and each telling takes the
//! guards' lock (which our submit thread holds while it makes title memory read-only, a
//! `VirtualProtect` at a time), the descriptor heaps' list of remapped ranges, the in-place
//! views, and with native RT six locks of the ray-tracing manager. In the pan benches the
//! title's mapping calls were a fifth of the slow frames' lost time (AO107: 1.4 s of the 10 s
//! of long pan frames, a third of it in these notes; up to 74 ms of notes in one frame). The
//! title's `CopyPageMappingsBatchX` comes as ranges of one constant page repeated, unmapped
//! ranges and runs of pool pages, and was done range by range and page by page: a page, a
//! mapping lock, a change and its notes each.
//!
//! With the switch:
//! * an unmapping of several views ([`unmap`]) tells the GPU side once per run of views that
//!   follow each other, before any of them is unmapped, instead of once per view;
//! * the views a change maps are told once per run as well ([`Scope`]: at the change's end,
//!   still under the mapping lock and the page table), each before its own view note
//!   (`title_memory_view`, which stays per view);
//! * the copies' ranges whose destinations follow each other ([`groups`], up to [`GROUP_PAGES`]
//!   pages, no source page among the destinations) go as one change: the page table and the
//!   mapping lock once, one unmapping of the whole run, then each page mapped as before.
//!
//! Why nothing the title or the GPU side sees changes: the notes are of ranges, and what they do
//! to a range (guards opened or forgotten, views forgotten, ranges marked for the descriptor
//! pass, RT structures over them dropped) is what they do to its parts, one after the other:
//! the pages of one change are distinct, and notes of distinct pages commute. What stays in
//! order is what each page needs: its unmapping told before its view goes, its view told
//! before the change is let go (`dilih_gpu::Remapping`), "remapped" before "view". Every page
//! ends as the call left it before: unmapped, or showing the page asked for, in the same views
//! (a destination is mapped from what its source shows, and no source lies in the run being
//! changed, so taking the whole run away first reads the same sources). A source page that is
//! not mapped, as the call by range would find, sends the group back to the range-by-range way
//! before anything changed, so a failure stops where it stopped.
//!
//! A line every 5 s (target `dilih_hle::modules::xmem::notejoin`), with the switch on or off:
//! the title's mapping calls by kind (count, pages, ms, the longest), the copies' ranges and how
//! many groups they went in, and the GPU side's notes asked for and made, with their ms (what
//! the switch makes faster).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{PAGE, Physical, Slice};

/// Whether the notes and the copies are joined (`DILIH_MAP_JOIN=1`).
pub(super) fn on() -> bool {
    #[cfg(test)]
    if let Some(forced) = FORCED.with(Cell::get) {
        return forced;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("DILIH_MAP_JOIN").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("the notes of a mapping change are made once per run of pages, and the GPU view's copies of pages that follow each other change together (DILIH_MAP_JOIN=1)");
        }
        on
    })
}

#[cfg(test)]
thread_local! {
    /// (Tests) The switch on this thread alone.
    pub(super) static FORCED: Cell<Option<bool>> = const { Cell::new(None) };
    /// (Tests) Notes made on this thread: unmapping, remapped.
    pub(super) static MADE_HERE: Cell<[u64; 2]> = const { Cell::new([0; 2]) };
}

/// The most pages of the copies changed together.
pub(super) const GROUP_PAGES: usize = 64;

/// `ranges` (start, bytes) joined where they touch or overlap, in address order; empty ones out.
pub(super) fn join(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.retain(|r| r.1 > 0);
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (at, len) in ranges {
        let end = at.saturating_add(len);
        match out.last_mut() {
            Some(last) if at <= last.0.saturating_add(last.1) => {
                let to = last.0.saturating_add(last.1).max(end);
                last.1 = to - last.0;
            }
            _ => out.push((at, len)),
        }
    }
    out
}

/// How many of the copies' `ranges` (destination, source or 0 to unmap, bytes) from the first on
/// go as one change: their destinations follow each other, all of whole pages, at most
/// [`GROUP_PAGES`] pages, and no source page lies among the destinations. At least one.
pub(super) fn group_len(ranges: &[(u64, u64, u64)]) -> usize {
    let whole = |&(to, from, len): &(u64, u64, u64)| {
        let p = PAGE as u64;
        len > 0 && to.is_multiple_of(p) && from.is_multiple_of(p) && len.is_multiple_of(p) && to.checked_add(len).is_some() && from.checked_add(len).is_some()
    };
    let Some(first) = ranges.first() else { return 0 };
    if !whole(first) {
        return 1;
    }
    let (start, mut end) = (first.0, first.0 + first.2);
    let clear = |sources: &[(u64, u64, u64)], start: u64, end: u64| {
        sources.iter().all(|&(_, from, len)| from == 0 || from + len <= start || from >= end)
    };
    if !clear(&ranges[..1], start, end) {
        return 1;
    }
    let mut n = 1;
    for r in &ranges[1..] {
        let to_end = end + r.2;
        if !whole(r) || r.0 != end || (to_end - start) / PAGE as u64 > GROUP_PAGES as u64 || !clear(&ranges[..=n], start, to_end) {
            break;
        }
        end = to_end;
        n += 1;
    }
    n
}

/// The copies' ranges cut into groups ([`group_len`]): (first, count) each, in order.
pub(super) fn groups(ranges: &[(u64, u64, u64)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < ranges.len() {
        let n = group_len(&ranges[at..]).max(1);
        out.push((at, n));
        at += n;
    }
    out
}

/// Notes a change put off to its end ([`Scope`]).
#[derive(Default)]
struct Pending {
    /// `title_memory_remapped` ranges, in order.
    remapped: Vec<(usize, usize)>,
    /// `title_memory_view` (address, bytes, section, offset), in order.
    views: Vec<(usize, usize, usize, u64)>,
    /// `title_memory_unmapping` ranges not told yet ([`unmapping_done`] tells them).
    unmapping: Vec<(usize, usize)>,
}

thread_local! {
    static SCOPE: RefCell<Option<Pending>> = const { RefCell::new(None) };
    /// How deep this thread is in the title's mapping calls ([`Entry`]).
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// While it lives (with the switch), the notes of views mapped on this thread are put off and
/// made, joined, when it is dropped. Taken after the change's `Remapping` (so that it is dropped
/// first) and while the page table is held; inside another, it does nothing.
pub(super) struct Scope(bool);

pub(super) fn scope() -> Scope {
    if !on() {
        return Scope(false);
    }
    SCOPE.with(|s| {
        let mut s = s.borrow_mut();
        if s.is_some() {
            return Scope(false);
        }
        *s = Some(Pending::default());
        Scope(true)
    })
}

impl Drop for Scope {
    fn drop(&mut self) {
        if !self.0 {
            return;
        }
        let Some(p) = SCOPE.with(|s| s.borrow_mut().take()) else { return };
        tell_unmapping(p.unmapping);
        for (at, len) in join(p.remapped) {
            made(1, || dilih_gpu::title_memory_remapped(at, len));
        }
        for (at, len, section, offset) in p.views {
            dilih_gpu::title_memory_view(at, len, section, offset);
        }
    }
}

/// Counts and times one note made ([`NOTES`]): `kind` 0 unmapping, 1 remapped.
fn made(kind: usize, f: impl FnOnce()) {
    let started = std::time::Instant::now();
    f();
    NOTES[2 + kind].fetch_add(1, Relaxed);
    NOTES[4].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    #[cfg(test)]
    MADE_HERE.with(|m| {
        let mut v = m.get();
        v[kind] += 1;
        m.set(v);
    });
}

/// Notes asked for (unmapping, remapped), made (the same), and the ns in those made.
static NOTES: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Tells the unmapping of each of `ranges`, joined.
fn tell_unmapping(ranges: Vec<(usize, usize)>) {
    for (at, len) in join(ranges) {
        made(0, || dilih_gpu::title_memory_unmapping(at, len));
    }
}

/// `[at, at + len)` is about to be unmapped: told now, or, in a scope, at [`unmapping_done`].
pub(super) fn unmapping(at: usize, len: usize) {
    NOTES[0].fetch_add(1, Relaxed);
    let now = SCOPE.with(|s| match s.borrow_mut().as_mut() {
        Some(p) => {
            p.unmapping.push((at, len));
            false
        }
        None => true,
    });
    if now {
        made(0, || dilih_gpu::title_memory_unmapping(at, len));
    }
}

/// The unmappings put off in this thread's scope are told: before any of them is done.
pub(super) fn unmapping_done() {
    let pending = SCOPE.with(|s| s.borrow_mut().as_mut().map(|p| std::mem::take(&mut p.unmapping)));
    if let Some(ranges) = pending {
        tell_unmapping(ranges);
    }
}

/// `[at, at + len)` shows new pages: told now, or at the scope's end.
pub(super) fn remapped(at: usize, len: usize) {
    NOTES[1].fetch_add(1, Relaxed);
    let now = SCOPE.with(|s| match s.borrow_mut().as_mut() {
        Some(p) => {
            p.remapped.push((at, len));
            false
        }
        None => true,
    });
    if now {
        made(1, || dilih_gpu::title_memory_remapped(at, len));
    }
}

/// `[at, at + len)` is a view of `section` from `offset` on (after [`remapped`] of it): told
/// now, or at the scope's end after the joined "remapped".
pub(super) fn view(at: usize, len: usize, section: usize, offset: u64) {
    let now = SCOPE.with(|s| match s.borrow_mut().as_mut() {
        Some(p) => {
            p.views.push((at, len, section, offset));
            false
        }
        None => true,
    });
    if now {
        dilih_gpu::title_memory_view(at, len, section, offset);
    }
}

/// [`super::unmap`] with the notes of the views it takes away made once per run of them, before
/// any is unmapped: first every view's records go and the notes are made, then the system calls
/// and the remapping of what stays of views cut at the ends, view by view as before.
pub(super) fn unmap(physical: &mut Physical, base: usize, len: usize) {
    use super::{GetCurrentProcess, MEM_PRESERVE_PLACEHOLDER, MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile2};
    if len == 0 {
        return;
    }
    let end = base + len;
    let first = physical.views.range(..=base).next_back().filter(|(at, (size, _))| *at + size > base).map(|(at, _)| *at);
    let hit: Vec<usize> = first.into_iter().chain(physical.views.range(base + 1..end).map(|(at, _)| *at)).collect();
    // The records, and the notes, of every view first.
    let mut taken: Vec<(usize, usize, Slice, Option<bool>)> = Vec::with_capacity(hit.len());
    let mut told: Vec<(usize, usize)> = Vec::with_capacity(hit.len());
    for at in hit {
        let Some((size, slice)) = physical.views.remove(&at) else {
            continue;
        };
        super::shown_mut().forget(at, size, &slice);
        let soft = super::soft::take(at);
        if at < base || at + size > end {
            dilih_gpu::title_memory_splitting(at, size);
            super::unmapruns::cut((base.saturating_sub(at) + (at + size).saturating_sub(end)) / PAGE);
        }
        NOTES[0].fetch_add(1, Relaxed);
        told.push((at, size));
        taken.push((at, size, slice, soft));
    }
    tell_unmapping(told);
    let mut lost: Vec<Slice> = Vec::new();
    for (at, size, slice, soft) in taken {
        let gone = if soft == Some(false) {
            1
        } else {
            // SAFETY: a view we mapped; it becomes a placeholder again.
            super::counted(super::Call::Unmap, || unsafe {
                UnmapViewOfFile2(GetCurrentProcess(), MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut c_void }, MEM_PRESERVE_PLACEHOLDER)
            })
        };
        if gone != 0 && at >= base && at + size <= end {
            physical.holes.insert(at, size);
        }
        if at < base {
            super::map(physical, at, base - at, slice.clone());
        }
        if at + size > end {
            let index = slice.index + (end - at) / PAGE;
            super::map(physical, end, at + size - end, Slice { index, section: slice.section.clone() });
        }
        if gone != 0 {
            let (lo, hi) = (at.max(base), (at + size).min(end));
            if lo < hi {
                dilih_gpu::hlehooks::title_memory_unmapped(lo, hi - lo);
                if super::pool_discard::on() {
                    lost.extend((lo..hi).step_by(PAGE).map(|a| Slice { index: slice.index + (a - at) / PAGE, section: slice.section.clone() }));
                }
            }
        }
    }
    for page in &lost {
        super::pool_discard::unshown(physical, page);
    }
}

/// The copies' `ranges` (`map_aliases`, one page after the other) in [`groups`]: a group of one
/// range as before (`map_alias`), a larger one as one change ([`group`]). False at the first
/// range that fails, as before.
pub(super) fn copies(ranges: &[(u64, u64, u64)]) -> bool {
    for (first, n) in groups(ranges) {
        let rs = &ranges[first..first + n];
        let done = if n > 1 { group(rs) } else { None };
        COPIES[1].fetch_add(1, Relaxed);
        let ok = match done {
            Some(ok) => {
                COPIES[2].fetch_add(1, Relaxed);
                COPIES[3].fetch_add(n as u64, Relaxed);
                ok
            }
            None => rs.iter().all(|&(to, from, len)| super::map_alias(to, from, len)),
        };
        if !ok {
            return false;
        }
    }
    true
}

/// Since the last line: the copies' ranges, the pieces they went in, groups of more than one
/// range done as one change, and their ranges.
static COPIES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The ranges `rs` (destinations that follow each other, no source among them: [`group_len`])
/// as one change: as `map_alias` does each, the whole run unmapped first. `None`: a source page
/// is not mapped, nothing was done (each by itself, then, finds where it fails).
fn group(rs: &[(u64, u64, u64)]) -> Option<bool> {
    use super::{DEFER, affected, map_runs, physical, remapping_in, soft};
    for &(to, from, len) in rs {
        DEFER.before(to as usize, len as usize);
        if from != 0 {
            DEFER.before(from as usize, len as usize);
        }
    }
    let start = rs[0].0 as usize;
    let end = rs.iter().map(|r| (r.0 + r.2) as usize).max().unwrap_or(start);
    let _timed = soft::Timed::copies();
    let mut _costed = super::Costed::begin(None, "page mapping copies joined (DILIH_MAP_JOIN)", start, end - start);
    if let Some(c) = &mut _costed {
        c.meter_pages = (end - start).div_ceil(PAGE);
    }
    let _busy = super::Busy::begin();
    let mut physical = physical();
    // Every source page there before anything changes (none lies in the run).
    let there = rs.iter().all(|&(_, from, len)| from == 0 || (0..len as usize).step_by(PAGE).all(|k| physical.slice_at(from as usize + k).is_some()));
    if !there {
        return None;
    }
    // (As `map_alias` does for each; under the page table, as `Shown::note` takes them.)
    for &(to, from, len) in rs {
        if from != 0 {
            dilih_gpu::loadmeter::gpu_view(to as usize, len as usize);
            super::super::pagekinds::gpu_view(to as usize, len as usize);
        }
    }
    let _changing = remapping_in(&[affected(&physical, start, end - start)]);
    let _scope = scope();
    for &(to, _, len) in rs {
        map_runs::touch(to as usize, len as usize);
    }
    super::unmap(&mut physical, start, end - start);
    for &(to, from, len) in rs {
        if from == 0 {
            continue;
        }
        let (to, from, len) = (to as usize, from as usize, len as usize);
        for k in (0..len).step_by(PAGE) {
            let Some(slice) = physical.slice_at(from + k) else {
                return Some(false);
            };
            if soft::keep(&mut physical, to + k, &slice) {
                continue;
            }
            let would = (soft::mode() == soft::VERIFY).then(|| slice.clone());
            if !super::map(&mut physical, to + k, PAGE, slice) {
                return Some(false);
            }
            if let Some(slice) = would {
                soft::would(to + k, &slice);
            }
        }
    }
    Some(true)
}

/// The title's mapping calls by kind, as [`Entry`] counts them.
#[derive(Clone, Copy)]
pub(super) enum Kind {
    /// `XMemMapPhysicalPages`.
    Pages = 0,
    /// `XMemMapPhysicalPagesScatter`.
    Scatter = 1,
    /// The GPU view's page-mapping copies (`map_alias`, `map_aliases`).
    Copies = 2,
}

/// Per kind: calls, pages, ns, the longest ns.
static CALLS: [[AtomicU64; 4]; 3] = [const { [const { AtomicU64::new(0) }; 4] }; 3];

/// One of the title's mapping calls, counted when dropped (the outermost on its thread only).
pub(super) struct Entry(Option<(std::time::Instant, Kind, usize)>);

impl Entry {
    pub(super) fn begin(kind: Kind, pages: usize) -> Entry {
        let outer = DEPTH.with(|d| {
            d.set(d.get() + 1);
            d.get() == 1
        });
        Entry(outer.then(|| (std::time::Instant::now(), kind, pages)))
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        let Some((started, kind, pages)) = self.0 else { return };
        let ns = started.elapsed().as_nanos() as u64;
        let c = &CALLS[kind as usize];
        c[0].fetch_add(1, Relaxed);
        c[1].fetch_add(pages as u64, Relaxed);
        c[2].fetch_add(ns, Relaxed);
        c[3].fetch_max(ns, Relaxed);
        line();
    }
}

/// The copies' ranges asked for (`map_aliases` counts them here).
pub(super) fn copy_ranges(n: usize) {
    COPIES[0].fetch_add(n as u64, Relaxed);
}

/// The line, every 5 s while anything was counted.
fn line() {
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
    let calls: [[u64; 4]; 3] = std::array::from_fn(|k| std::array::from_fn(|i| CALLS[k][i].swap(0, Relaxed)));
    let copies: [u64; 4] = std::array::from_fn(|i| COPIES[i].swap(0, Relaxed));
    let notes: [u64; 5] = std::array::from_fn(|i| NOTES[i].swap(0, Relaxed));
    tracing::info!("{}", text(on(), (now - last) as f64 / 1e3, &calls, &copies, &notes));
}

/// The line's text.
fn text(on: bool, secs: f64, calls: &[[u64; 4]; 3], copies: &[u64; 4], notes: &[u64; 5]) -> String {
    let ms = |ns: u64| ns as f64 / 1e6;
    let kind = |k: usize, name: &str| {
        let c = calls[k];
        format!("{name} {} calls, {} pages, {:.1} ms (the longest {:.1} ms)", c[0], c[1], ms(c[2]), ms(c[3]))
    };
    format!(
        "title mapping calls, last {secs:.1} s (DILIH_MAP_JOIN={}): {}; {}; {}; the copies' {} ranges went in {} pieces, {} of them \
         groups done as one change ({} ranges); notes to the GPU side asked for: {} unmappings, {} remapped; made: {} and {}, \
         {:.1} ms",
        u8::from(on),
        kind(Kind::Pages as usize, "XMemMapPhysicalPages"),
        kind(Kind::Scatter as usize, "scatter"),
        kind(Kind::Copies as usize, "GPU-view copies"),
        copies[0],
        copies[1],
        copies[2],
        copies[3],
        notes[0],
        notes[1],
        notes[2],
        notes[3],
        ms(notes[4]),
    )
}

#[cfg(test)]
mod tests {
    use super::super::{
        MEM_RESERVE, PAGE_READWRITE, PAGES_64K, XMemAllocatePhysicalPages, XMemFreePhysicalPages, XMemMapPhysicalPages,
        XMemMapPhysicalPagesScatter, XMemVirtualAlloc, map_aliases,
    };
    use super::*;

    const P: usize = PAGE;
    const Q: u64 = PAGE as u64;

    #[test]
    fn ranges_join_where_they_touch() {
        assert_eq!(join(vec![(3 * P, P), (P, P), (2 * P, P), (6 * P, 2 * P), (7 * P, P), (9 * P, 0)]), vec![(P, 3 * P), (6 * P, 2 * P)]);
        assert_eq!(join(vec![]), vec![]);
        assert_eq!(join(vec![(0, P), (2 * P, P)]), vec![(0, P), (2 * P, P)], "a gap stays");
    }

    /// Destinations that follow each other group, up to the cap; a source among the
    /// destinations, a gap, or a range not of whole pages ends a group.
    #[test]
    fn the_copies_group_where_destinations_follow() {
        let pool = 0x1000_0000u64;
        let heap = 0x2000_0000u64;
        // A constant page repeated over 5 pages, an unmapped run of 3, 2 pool pages.
        let mut rs: Vec<(u64, u64, u64)> = (0..5).map(|k| (heap + k * Q, pool, Q)).collect();
        rs.push((heap + 5 * Q, 0, 3 * Q));
        rs.push((heap + 8 * Q, pool + Q, 2 * Q));
        assert_eq!(groups(&rs), vec![(0, 7)]);
        // A gap.
        rs.push((heap + 11 * Q, 0, Q));
        assert_eq!(groups(&rs), vec![(0, 7), (7, 1)]);
        // A source among the destinations (even an earlier one's): the group ends before it.
        let rs2 = vec![(heap, pool, Q), (heap + Q, heap, Q), (heap + 2 * Q, 0, Q)];
        assert_eq!(groups(&rs2), vec![(0, 1), (1, 2)], "page 1 reads page 0, unmapped by the group");
        let rs3 = vec![(heap, heap + 2 * Q, Q), (heap + Q, 0, Q), (heap + 2 * Q, 0, Q)];
        assert_eq!(groups(&rs3), vec![(0, 2), (2, 1)], "page 0 reads page 2, which a later range of the group would unmap");
        // The cap.
        let many: Vec<(u64, u64, u64)> = (0..(GROUP_PAGES as u64 + 3)).map(|k| (heap + k * Q, 0, Q)).collect();
        assert_eq!(groups(&many), vec![(0, GROUP_PAGES), (GROUP_PAGES, 3)]);
        // Not whole pages.
        let odd = vec![(heap + 1, 0, Q), (heap + Q + 1, 0, Q)];
        assert_eq!(groups(&odd), vec![(0, 1), (1, 1)]);
        assert!(groups(&[]).is_empty());
    }

    fn state(at: usize) -> u32 {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        assert_ne!(unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) }, 0);
        info.State
    }

    /// What each page of `[base, base + n pages)` shows: its first word if it is mapped.
    fn shown(base: usize, n: usize) -> Vec<Option<u64>> {
        (0..n)
            .map(|k| {
                let at = base + k * P;
                // SAFETY: read only when committed (a view of ours).
                (state(at) != MEM_RESERVE).then(|| unsafe { (at as *const u64).read_volatile() })
            })
            .collect()
    }

    /// The same calls, page by page and joined, leave the same pages showing the same bytes,
    /// the same pages unmapped and the same views in our books; joined, fewer notes are made.
    #[test]
    fn joined_leaves_what_page_by_page_leaves() {
        super::super::ONE_AT_A_TIME.with(|o| o.set(true));
        const N: usize = 16;
        let (mut pages, mut given) = (vec![0usize; N], N);
        assert_eq!(XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()), 1);
        let reserve = || XMemVirtualAlloc(std::ptr::null_mut(), N * P, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        // A pool showing the pages, and two heaps, each as the GPU view: one page a view.
        let (pool, a, b) = (reserve(), reserve(), reserve());
        assert!(pool != 0 && a != 0 && b != 0);
        assert_eq!(XMemMapPhysicalPages(pool as *mut _, N, pages.as_ptr()) as usize, pool);
        // SAFETY: mapped read-write.
        unsafe {
            for k in 0..N {
                ((pool + k * P) as *mut u64).write(5000 + k as u64);
            }
        }
        let mut made = [[0u64; 2]; 2];
        for (i, heap) in [a, b].into_iter().enumerate() {
            let joined = i == 1;
            FORCED.with(|f| f.set(Some(joined)));
            // Every page its own view, from the pool.
            let fill: Vec<(u64, u64, u64)> = (0..N as u64).map(|k| (heap as u64 + k * Q, pool as u64 + k * Q, Q)).collect();
            assert!(map_aliases(&fill));
            // Then: pages 2-4 unmapped, 5-8 a constant page (pool page 15), 9-10 pool pages 0-1,
            // 12 unmapped by itself, and a scatter of the CPU view in between.
            let before = MADE_HERE.with(Cell::get);
            let mut batch: Vec<(u64, u64, u64)> = vec![(heap as u64 + 2 * Q, 0, 3 * Q)];
            batch.extend((5..9).map(|k| (heap as u64 + k * Q, pool as u64 + 15 * Q, Q)));
            batch.push((heap as u64 + 9 * Q, pool as u64, 2 * Q));
            batch.push((heap as u64 + 12 * Q, 0, Q));
            assert!(map_aliases(&batch));
            let after = MADE_HERE.with(Cell::get);
            made[i] = [after[0] - before[0], after[1] - before[1]];
            FORCED.with(|f| f.set(None));
        }
        let expect: Vec<Option<u64>> = (0..N)
            .map(|k| match k {
                2..=4 | 12 => None,
                5..=8 => Some(5015),
                9 | 10 => Some(5000 + (k - 9) as u64),
                _ => Some(5000 + k as u64),
            })
            .collect();
        assert_eq!(shown(a, N), expect, "page by page");
        assert_eq!(shown(b, N), expect, "joined");
        let views = |base: usize| -> Vec<(usize, usize, usize)> {
            let physical = super::super::physical();
            physical.views.range(base..base + N * P).map(|(at, (len, s))| (at - base, *len, s.index)).collect()
        };
        assert_eq!(views(a), views(b), "the same views in the books");
        // Page by page: an unmapping note per view (3 + 4 + 2 + 1), a remapped note per page
        // mapped (4 + 2); joined: the run 2-10 is one group (unmapping notes joined to one run,
        // remapped to one), page 12 apart.
        assert_eq!(made[0], [10, 6], "page by page");
        assert!(made[1][0] < made[0][0] && made[1][1] < made[0][1], "joined: fewer notes {:?} against {:?}", made[1], made[0]);
        // A scatter on the CPU view (pages 0-3 of a, then 1 mapped again), joined or not: the same.
        for (i, heap) in [a, b].into_iter().enumerate() {
            FORCED.with(|f| f.set(Some(i == 1)));
            let at: Vec<*mut c_void> = (0..4).map(|k| (heap + k * P) as *mut c_void).chain([(heap + P) as *mut c_void]).collect();
            let p = [0, 0, 0, 0, pages[3]];
            // (Not of the CPU view: the scatter maps over the GPU view's pages all the same.)
            assert_eq!(XMemMapPhysicalPagesScatter(at.as_ptr(), at.len(), p.as_ptr()), 1);
            FORCED.with(|f| f.set(None));
        }
        assert_eq!(shown(a, N), shown(b, N));
        assert_eq!(shown(a, N)[1], Some(5003));
        assert_eq!(views(a), views(b));
        for base in [a, b, pool] {
            assert_eq!(XMemMapPhysicalPages(base as *mut _, N, std::ptr::null()) as usize, base);
        }
        assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
        super::super::ONE_AT_A_TIME.with(|o| o.set(false));
    }

    #[test]
    fn the_line_says_each_kind() {
        let calls = [[3, 3, 2_000_000, 1_000_000], [1, 64, 5_000_000, 5_000_000], [10, 40, 30_000_000, 9_000_000]];
        let t = text(true, 5.0, &calls, &[40, 12, 3, 31], &[50, 20, 9, 4, 7_500_000]);
        assert!(t.contains("(DILIH_MAP_JOIN=1): XMemMapPhysicalPages 3 calls, 3 pages, 2.0 ms (the longest 1.0 ms)"), "{t}");
        assert!(t.contains("GPU-view copies 10 calls, 40 pages, 30.0 ms (the longest 9.0 ms)"), "{t}");
        assert!(t.contains("the copies' 40 ranges went in 12 pieces, 3 of them groups done as one change (31 ranges)"), "{t}");
        assert!(t.contains("asked for: 50 unmappings, 20 remapped; made: 9 and 4, 7.5 ms"), "{t}");
    }
}
