//! (Plan step 0) The per-region table of `DILIH_REFRESH_ACCOUNT=1` (beside
//! the per-copy account in `crate::copystep`): every 5 s, for each region of
//! title memory (`lockmeter::region_of`: arena C, the rest of the graphics
//! heap, the streaming CPU view by page kind, the streaming GPU view, other
//! memory), per frame: refreshes, bytes they covered and took, write-watch
//! askings, bytes walked and 4 KiB pages found written by them, guard faults
//! taken, and CPU reads / writes / locks seen on ranges whose shader writes
//! were left on the card (`crate::coherent`).

use std::collections::HashMap;
use std::sync::Mutex;

/// Columns.
const REFRESHES: usize = 0;
const COVERED: usize = 1;
const TAKEN: usize = 2;
const ASKS: usize = 3;
const WALKED: usize = 4;
const FOUND: usize = 5;
const FAULTS: usize = 6;
const NOBACK_TOUCH: usize = 7;
const COLUMNS: usize = 8;

type Table = HashMap<&'static str, [u64; COLUMNS]>;

static TABLE: Mutex<Option<Table>> = Mutex::new(None);

/// Whether the table is kept (`DILIH_REFRESH_ACCOUNT=1`).
pub(crate) fn on() -> bool {
    crate::copystep::account_on()
}

fn add(region: &'static str, column: usize, n: u64) {
    let mut t = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    t.get_or_insert_with(HashMap::new).entry(region).or_default()[column] += n;
}

fn region(at: usize) -> &'static str {
    crate::lockmeter::region_of(at as u64).1
}

/// (`Shadow::update`) A refresh of `[at, at + len)` took `taken` bytes.
pub(crate) fn refreshed(at: usize, len: usize, taken: usize) {
    if !on() {
        return;
    }
    let r = region(at);
    {
        let mut t = TABLE.lock().unwrap_or_else(|e| e.into_inner());
        let row = t.get_or_insert_with(HashMap::new).entry(r).or_default();
        row[REFRESHES] += 1;
        row[COVERED] += len as u64;
        row[TAKEN] += taken as u64;
    }
    maybe_line();
}

/// (`watch::kernel_written`) A kernel asking walked `[at, at + len)` and
/// found `found` 4 KiB pages written.
pub(crate) fn asked(at: usize, len: usize, found: usize) {
    if !on() {
        return;
    }
    let r = region(at);
    let mut t = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    let row = t.get_or_insert_with(HashMap::new).entry(r).or_default();
    row[ASKS] += 1;
    row[WALKED] += len as u64;
    row[FOUND] += found as u64;
}

/// (The guard handler) A fault at `at` was taken. Inside the handler: no
/// read of title memory, no wait (a fault in a thread holding the table's
/// lock is not counted).
pub(crate) fn fault(at: usize) {
    let ((c0, c1), (h0, h1)) = crate::lockmeter::heap_ranges();
    let a = at as u64;
    let r = if c1 != 0 && a >= c0 && a < c0 + c1 {
        "arena C"
    } else if a >= h0 && a < h1 {
        "rest of graphics heap"
    } else {
        "outside the heap (faults: not split further)"
    };
    if let Ok(mut t) = TABLE.try_lock() {
        t.get_or_insert_with(HashMap::new).entry(r).or_default()[FAULTS] += 1;
    }
}

/// (`crate::coherent`) The CPU was seen on a range left on the card.
pub(crate) fn noback_touched(at: usize) {
    if on() {
        add(region(at), NOBACK_TOUCH, 1);
    }
}

fn maybe_line() {
    static LAST: Mutex<Option<(std::time::Instant, u64)>> = Mutex::new(None);
    let now = std::time::Instant::now();
    let frame = crate::frame::current();
    let frames = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let (at, f) = *last.get_or_insert((now, frame));
        if now.duration_since(at).as_secs() < 5 {
            return;
        }
        *last = Some((now, frame));
        frame.saturating_sub(f).max(1) as f64
    };
    let table = TABLE.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    for line in lines(table, frames) {
        tracing::info!("{line}");
    }
}

/// The table's lines, regions by bytes walked plus bytes covered.
fn lines(table: Table, frames: f64) -> Vec<String> {
    let mut rows: Vec<_> = table.into_iter().collect();
    rows.sort_by_key(|(name, r)| (std::cmp::Reverse(r[WALKED] + r[COVERED]), *name));
    let mb = |v: u64| v as f64 / 1e6 / frames;
    let n = |v: u64| v as f64 / frames;
    let mut out = vec![format!(
        "refresh account by region (DILIH_REFRESH_ACCOUNT=1) per frame over {frames:.0} frames: refreshes, MB covered, MB taken; \
         write-watch askings, MB walked, 4 KiB pages found; guard faults; CPU seen on ranges left on the card (DILIH_COHERENT_SET)"
    )];
    for (name, r) in rows {
        out.push(format!(
            "  region {name}: {:.1} refreshes, {:.1} MB covered, {:.2} MB taken; {:.1} askings, {:.1} MB walked, {:.1} pages found; {:.1} faults; {:.2} no-back touches",
            n(r[REFRESHES]),
            mb(r[COVERED]),
            mb(r[TAKEN]),
            n(r[ASKS]),
            mb(r[WALKED]),
            n(r[FOUND]),
            n(r[FAULTS]),
            n(r[NOBACK_TOUCH]),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rows come out per frame, the busiest region first.
    #[test]
    fn rows_per_frame_busiest_first() {
        let mut t: Table = HashMap::new();
        t.insert("small", [2, 2_000_000, 0, 0, 0, 0, 0, 0]);
        t.insert("big", [10, 0, 0, 4, 40_000_000, 8, 2, 0]);
        let l = lines(t, 2.0);
        assert_eq!(l.len(), 3);
        assert!(l[1].contains("region big: 5.0 refreshes"), "{}", l[1]);
        assert!(l[1].contains("2.0 askings, 20.0 MB walked, 4.0 pages found; 1.0 faults"), "{}", l[1]);
        assert!(l[2].contains("region small: 1.0 refreshes, 1.0 MB covered"), "{}", l[2]);
    }
}
