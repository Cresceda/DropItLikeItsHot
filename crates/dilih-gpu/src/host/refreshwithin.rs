//! (`DILIH_REFRESH_WITHIN=1`, live; off by default; Darner's `DARNER_REFRESH_WITHIN`, its PR #198,
//! itself after upstream PR #4877 by Kenzim) A refresh a list records whose range lies inside
//! what earlier refreshes of the same host copy covered since the list last wrote title memory
//! pushes no step.
//!
//! Why that is exact: [`HostList::defer_refresh`](super::HostList::defer_refresh) already leaves
//! out a refresh of the very same range (the `refreshed` set). Steps run in the order they were
//! recorded, and every step that writes title memory (a copy, a run, a placed copy) calls
//! `Deferred::title_written`, which empties these spans with that set. So between the earlier
//! covering refresh and this one no step of the list wrote title memory: refreshing the
//! sub-range would copy the bytes the covering refresh already copied. This extends the set's
//! argument from equal ranges to contained ones; what lies between (fills, shader writes) is
//! what the set already allows between two equal refreshes. A span is only noted with a step
//! pushed for it, so a switch turned on mid-recording only skips less.

use std::sync::atomic::{AtomicU64, Ordering};

use super::ByCopy;

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_REFRESH_WITHIN", crate::live::one);

/// Since the start: refreshes looked at, left out, their bytes; when the line was last said (ms).
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Whether a refresh of `[address, address + len)` of copy `copy` is covered by `spans` (then it
/// pushes no step); else, with the switch on, its range is noted there.
pub(super) fn covered(spans: &mut ByCopy<Vec<(usize, usize)>>, copy: usize, address: usize, len: usize) -> bool {
    if len == 0 || !SWITCH.on() {
        return false;
    }
    COUNTS[0].fetch_add(1, Ordering::Relaxed);
    let hit = covers_or_insert(spans.entry(copy).or_default(), address, address.saturating_add(len));
    if hit {
        COUNTS[1].fetch_add(1, Ordering::Relaxed);
        COUNTS[2].fetch_add(len as u64, Ordering::Relaxed);
    }
    hit
}

/// Whether `[start, end)` lies inside one of `spans` (sorted, apart); if not it is put in,
/// merged with those it touches.
fn covers_or_insert(spans: &mut Vec<(usize, usize)>, start: usize, end: usize) -> bool {
    let idx = spans.partition_point(|&(a, _)| a <= start);
    if idx > 0 && spans[idx - 1].1 >= end {
        return true;
    }
    let (mut lo, mut hi, mut from) = (start, end, idx);
    if idx > 0 && spans[idx - 1].1 >= lo {
        from = idx - 1;
        lo = spans[from].0;
        hi = hi.max(spans[from].1);
    }
    let mut to = idx;
    while to < spans.len() && spans[to].0 <= hi {
        hi = hi.max(spans[to].1);
        to += 1;
    }
    spans.splice(from..to, std::iter::once((lo, hi)));
    false
}

/// The line every 10 s while on (the submitting thread, once a submission).
pub(super) fn say() {
    if !SWITCH.on() {
        return;
    }
    let now = super::now_ms();
    let said = COUNTS[3].load(Ordering::Relaxed);
    if now >= said + 10_000 && COUNTS[3].compare_exchange(said, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        let [asked, left, bytes] = [0, 1, 2].map(|i| COUNTS[i].load(Ordering::Relaxed));
        tracing::info!(
            "refreshes inside earlier ones (DILIH_REFRESH_WITHIN=1): since the start {left} of {asked} new refreshes lay inside what \
             earlier refreshes of their copy covered since the last title write and pushed no step ({} MB not copied again)",
            bytes >> 20
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ported from Darner's `refresh_within_skips_covered_subranges_and_merges`.
    #[test]
    fn covered_subranges_are_found_and_touching_ones_merge() {
        let mut spans = Vec::new();
        assert!(!covers_or_insert(&mut spans, 0x1000, 0x2000));
        assert!(covers_or_insert(&mut spans, 0x1200, 0x1800));
        assert!(covers_or_insert(&mut spans, 0x1000, 0x2000));
        assert!(!covers_or_insert(&mut spans, 0x2000, 0x3000));
        assert_eq!(spans, vec![(0x1000, 0x3000)], "touching ranges merge");
        assert!(covers_or_insert(&mut spans, 0x1800, 0x2800), "inside the merged one");
        assert!(!covers_or_insert(&mut spans, 0x5000, 0x6000));
        assert!(!covers_or_insert(&mut spans, 0x2800, 0x5200), "bridges the two");
        assert_eq!(spans, vec![(0x1000, 0x6000)]);
        assert!(covers_or_insert(&mut spans, 0x1000, 0x6000));
        assert!(!covers_or_insert(&mut spans, 0x0, 0x1001), "only partly inside: not covered");
        assert_eq!(spans, vec![(0x0, 0x6000)]);
    }

    /// Off: nothing is covered and nothing noted; on, per copy.
    #[test]
    fn the_switch_and_copies_apart() {
        let mut spans = ByCopy::default();
        crate::live::set_for_test("DILIH_REFRESH_WITHIN", None);
        assert!(!covered(&mut spans, 1, 0x1000, 0x1000));
        assert!(!covered(&mut spans, 1, 0x1000, 0x100));
        assert!(spans.is_empty());
        crate::live::set_for_test("DILIH_REFRESH_WITHIN", Some("1"));
        assert!(!covered(&mut spans, 1, 0x1000, 0x1000));
        assert!(covered(&mut spans, 1, 0x1100, 0x100));
        assert!(!covered(&mut spans, 2, 0x1100, 0x100), "another copy");
        assert!(!covered(&mut spans, 1, 0x1100, 0), "empty: always a step, as before");
        crate::live::set_for_test("DILIH_REFRESH_WITHIN", None);
    }

    /// A step that writes title memory forgets what was covered, as it does the equal ranges.
    #[test]
    fn a_title_write_empties_the_spans() {
        let mut d = super::super::Deferred::default();
        d.refreshed_spans.insert(1, vec![(0, 0x1000)]);
        d.title_written();
        assert!(d.refreshed_spans.is_empty());
    }
}
