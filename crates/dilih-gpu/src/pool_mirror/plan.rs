//! The pool mirror's pure parts (`crate::pool_mirror`): where a title address lies in a
//! region's 1 GiB windows, ranges joined and clipped, the upload's runs joined and cut, the
//! upload ring's room, and the card's budget. Nothing here touches the card or title memory.

use std::collections::BTreeMap;

/// The card's tile, the unit of mapping.
pub(crate) const TILE: usize = 0x1_0000;
/// One reserved buffer per this many bytes of a region. One buffer over a whole 16 GiB arena
/// lost the device with about 1 GB of tiles mapped in VIctory-SandBar (2026-12-01, twice, the
/// debug layer finding nothing); 1 GiB windows did not.
pub(crate) const WINDOW: usize = 1 << 30;

/// The window holding all of `[start, end)` of the region at `base`, and the offset of `start`
/// in it: `None` if the range crosses a window's edge (or lies before `base`, or is empty).
pub(crate) fn window_of(base: usize, start: usize, end: usize) -> Option<(usize, u64)> {
    if start < base || end <= start {
        return None;
    }
    let (first, last) = ((start - base) / WINDOW, (end - 1 - base) / WINDOW);
    (first == last).then_some((first, ((start - base) % WINDOW) as u64))
}

/// The tile at title address `t` (a multiple of [`TILE`]) of the region at `base`: its window,
/// and its tile number in that window.
pub(crate) fn tile_place(base: usize, t: usize) -> (usize, u32) {
    ((t - base) / WINDOW, (((t - base) % WINDOW) / TILE) as u32)
}

/// The bytes of window `i` of a region of `len` bytes (the last may be shorter).
pub(crate) fn window_bytes(len: usize, i: usize) -> usize {
    WINDOW.min(len.saturating_sub(i * WINDOW))
}

/// `[from, to)` added to the set of ranges `set` (start -> end, apart and not touching):
/// joined with every range it meets or touches.
pub(crate) fn insert(set: &mut BTreeMap<usize, usize>, mut from: usize, mut to: usize) {
    if from >= to {
        return;
    }
    if let Some((&a, &b)) = set.range(..=from).next_back()
        && b >= from
    {
        from = a;
        to = to.max(b);
        set.remove(&a);
    }
    let inside: Vec<(usize, usize)> = set.range(from..=to).map(|(&a, &b)| (a, b)).collect();
    for (a, b) in inside {
        to = to.max(b);
        set.remove(&a);
    }
    set.insert(from, to);
}

/// Whether `[from, to)` meets a range of `set`.
pub(crate) fn meets(set: &BTreeMap<usize, usize>, from: usize, to: usize) -> bool {
    from < to && set.range(..to).next_back().is_some_and(|(_, &end)| end > from)
}

/// The parts of `uses` (start, end) that lie in the regions `regions` (base -> bytes), as
/// (region base, start, end), in address order, joined where they overlap or touch.
pub(crate) fn clip_to_regions(uses: &[(usize, usize)], regions: &BTreeMap<usize, usize>) -> Vec<(usize, usize, usize)> {
    let mut parts: Vec<(usize, usize, usize)> = Vec::new();
    for &(a, e) in uses {
        if a >= e {
            continue;
        }
        // Every region the use meets.
        let from = regions.range(..=a).next_back().map_or(a, |(&b, _)| b);
        for (&b, &n) in regions.range(from..e) {
            let (s, t) = (a.max(b), e.min(b + n));
            if s < t {
                parts.push((b, s, t));
            }
        }
    }
    parts.sort_unstable_by_key(|p| (p.1, p.2));
    let mut out: Vec<(usize, usize, usize)> = Vec::with_capacity(parts.len());
    for p in parts {
        match out.last_mut() {
            Some(last) if last.0 == p.0 && p.1 <= last.2 => last.2 = last.2.max(p.2),
            _ => out.push(p),
        }
    }
    out
}

/// The spans asked about at once: clipped uses ([`clip_to_regions`]) of one region less than
/// `gap` bytes apart joined (the kernel's asking costs by the bytes it covers, and a few MiB
/// between two uses cost less than a second call).
pub(crate) fn spans(clipped: &[(usize, usize, usize)], gap: usize) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize, usize)> = Vec::new();
    for &(b, s, t) in clipped {
        match out.last_mut() {
            Some(last) if last.0 == b && s <= last.2.saturating_add(gap) => last.2 = last.2.max(t),
            _ => out.push((b, s, t)),
        }
    }
    out.into_iter().map(|(_, s, t)| (s, t)).collect()
}

/// The runs to send (address, bytes; in order, apart) with gaps of at most `max_gap` bytes
/// joined, unless the gap meets memory shaders may have written in the mirror (`keep_out`):
/// the gap's bytes are title memory's as last sent, and would go over what shaders wrote.
pub(crate) fn coalesce(runs: &[(usize, usize)], max_gap: usize, keep_out: impl Fn(usize, usize) -> bool) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(runs.len());
    for &(a, n) in runs {
        if n == 0 {
            continue;
        }
        if let Some((la, ln)) = out.last_mut() {
            let end = *la + *ln;
            if a <= end {
                *ln = (*ln).max(a + n - *la);
                continue;
            }
            if a - end <= max_gap && !keep_out(end, a) {
                *ln = a + n - *la;
                continue;
            }
        }
        out.push((a, n));
    }
    out
}

/// A run `[addr, addr + len)` of the region at `base` cut at its windows' edges: (window,
/// offset in the window, address, bytes) of each piece.
pub(crate) fn cut_at_windows(base: usize, addr: usize, len: usize) -> Vec<(usize, u64, usize, usize)> {
    let mut out = Vec::new();
    let (mut at, end) = (addr, addr + len);
    while at < end {
        let w = (at - base) / WINDOW;
        let to = end.min(base + (w + 1) * WINDOW);
        out.push((w, ((at - base) % WINDOW) as u64, at, to - at));
        at = to;
    }
    out
}

/// Where `total` bytes of one submission go in the upload ring of `cap` bytes, whose write
/// position (counting up for ever) is `write` and whose bytes below `free` the card is done
/// with: the position, `RING_ALIGN`-aligned, never wrapping (a piece that would cross the
/// ring's end starts at the next lap). `None`: they do not fit now (or are more than half the
/// ring), and go in a buffer of their own rather than wait for the card.
pub(crate) fn ring_fit(write: u64, free: u64, total: usize, cap: usize) -> Option<u64> {
    const RING_ALIGN: u64 = 256;
    if total == 0 || total > cap / 2 {
        return None;
    }
    let cap = cap as u64;
    let mut at = write.next_multiple_of(RING_ALIGN);
    if at % cap + total as u64 > cap {
        at = at.next_multiple_of(cap);
    }
    (at + total as u64 <= free + cap).then_some(at)
}

/// Whether `more` bytes of the card's memory fit beside `used`, under nine tenths of the
/// `budget` the system gives the process: past it the system moves allocations to the PC's
/// memory, and the run settles at half speed (`crate::host::vidbook`).
pub(crate) fn card_room(used: u64, budget: u64, more: u64) -> bool {
    budget == 0 || used.saturating_add(more) <= budget / 10 * 9
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: usize = 0x10_0000_0000;

    #[test]
    fn a_use_lies_in_one_window_or_is_refused() {
        assert_eq!(window_of(B, B, B + 10), Some((0, 0)));
        assert_eq!(window_of(B, B + WINDOW - 16, B + WINDOW), Some((0, (WINDOW - 16) as u64)));
        assert_eq!(window_of(B, B + WINDOW - 16, B + WINDOW + 1), None);
        assert_eq!(window_of(B, B + 3 * WINDOW + 5, B + 3 * WINDOW + 9), Some((3, 5)));
        assert_eq!(window_of(B, B - 1, B + 1), None);
        assert_eq!(window_of(B, B + 4, B + 4), None);
    }

    #[test]
    fn tiles_are_numbered_in_their_window() {
        assert_eq!(tile_place(B, B), (0, 0));
        assert_eq!(tile_place(B, B + WINDOW - TILE), (0, (WINDOW / TILE - 1) as u32));
        assert_eq!(tile_place(B, B + WINDOW), (1, 0));
        assert_eq!(tile_place(B, B + 2 * WINDOW + 3 * TILE), (2, 3));
        assert_eq!(window_bytes(WINDOW * 2 + 5 * TILE, 0), WINDOW);
        assert_eq!(window_bytes(WINDOW * 2 + 5 * TILE, 2), 5 * TILE);
        assert_eq!(window_bytes(WINDOW, 1), 0);
    }

    #[test]
    fn ranges_join_where_they_meet_or_touch() {
        let mut s = BTreeMap::new();
        insert(&mut s, 10, 20);
        insert(&mut s, 30, 40);
        assert!(meets(&s, 15, 16) && meets(&s, 39, 50) && !meets(&s, 20, 30) && !meets(&s, 0, 10));
        insert(&mut s, 20, 30);
        assert_eq!(s.into_iter().collect::<Vec<_>>(), vec![(10, 40)]);
        let mut s = BTreeMap::new();
        insert(&mut s, 50, 60);
        insert(&mut s, 10, 20);
        insert(&mut s, 5, 55);
        insert(&mut s, 70, 70);
        assert_eq!(s.into_iter().collect::<Vec<_>>(), vec![(5, 60)]);
    }

    #[test]
    fn uses_are_clipped_to_regions_and_joined() {
        let regions: BTreeMap<usize, usize> = [(100, 100), (300, 50)].into_iter().collect();
        let uses = [(90, 120), (110, 150), (150, 160), (190, 320), (400, 500), (5, 6)];
        assert_eq!(clip_to_regions(&uses, &regions), vec![(100, 100, 160), (100, 190, 200), (300, 300, 320)]);
        assert_eq!(spans(&clip_to_regions(&uses, &regions), 40), vec![(100, 200), (300, 320)]);
        assert_eq!(spans(&clip_to_regions(&uses, &regions), 10), vec![(100, 160), (190, 200), (300, 320)]);
    }

    #[test]
    fn runs_join_over_small_gaps_but_not_over_shader_writes() {
        let runs = [(0, 64), (64, 64), (256, 64), (2048, 64), (2200, 64)];
        assert_eq!(coalesce(&runs, 256, |_, _| false), vec![(0, 320), (2048, 216)]);
        // The gap 128..256 meets shader writes: kept apart.
        assert_eq!(coalesce(&runs, 256, |a, b| a < 200 && b > 150), vec![(0, 128), (256, 64), (2048, 216)]);
        assert_eq!(coalesce(&runs, 0, |_, _| false), vec![(0, 128), (256, 64), (2048, 64), (2200, 64)]);
    }

    #[test]
    fn runs_are_cut_at_window_edges() {
        assert_eq!(cut_at_windows(B, B + 64, 128), vec![(0, 64, B + 64, 128)]);
        assert_eq!(
            cut_at_windows(B, B + WINDOW - 64, 192),
            vec![(0, (WINDOW - 64) as u64, B + WINDOW - 64, 64), (1, 0, B + WINDOW, 128)]
        );
    }

    #[test]
    fn the_ring_takes_what_fits_and_never_wraps() {
        const CAP: usize = 1 << 20;
        assert_eq!(ring_fit(0, 0, 1000, CAP), Some(0));
        assert_eq!(ring_fit(1000, 0, 1000, CAP), Some(1024));
        // Would cross the end: the next lap, if the card is done with its start.
        assert_eq!(ring_fit(CAP as u64 - 100, 0, 1000, CAP), None);
        assert_eq!(ring_fit(CAP as u64 - 100, 2000, 1000, CAP), Some(CAP as u64));
        // More than half the ring, or nothing: its own buffer.
        assert_eq!(ring_fit(0, 0, CAP / 2 + 1, CAP), None);
        assert_eq!(ring_fit(0, 0, 0, CAP), None);
        // The card still reads what lies ahead.
        assert_eq!(ring_fit(CAP as u64 + 512, 600, CAP / 2, CAP), None);
    }

    #[test]
    fn the_card_keeps_a_tenth_of_its_budget_free() {
        assert!(card_room(800, 1000, 100));
        assert!(!card_room(800, 1000, 101));
        assert!(card_room(5, 0, 1 << 40));
    }
}
