//! (`DILIH_JOURNAL_FLAT`, live; unset or `0` off, `1` on, `verify`) The journal's "page →
//! the asking that last found it written" in a flat table beside its map, for the looks.
//!
//! **Why.** Every look ([`super::nothing_new`]: some 15,000 a frame, 9 in 10 finding nothing)
//! and every refresh's answer ([`super::writes`]) walks the journal's ordered map over the
//! range's pages. The map holds every page ever found written (tens of thousands), so each
//! walk is a descent through its levels, cache misses on the way, for a range of a few pages:
//! the CPU sampler (AO73) has the descent and the look around it at 1.6 ms a frame of the
//! submitting thread, more on the kept threads the big batches of looks run on.
//!
//! **What.** One 8-byte stamp per 64 KiB page, in pieces of 1 GiB of title memory made when
//! first written to, found by the page's number alone. [`note`] stores a page's stamp where
//! the journal inserts it in the map (the only place the map changes; nothing is ever
//! removed), under the journal's lock held alone; readers read under the same lock shared,
//! as they read the map. So table and map say the same thing at every look, and a look over
//! `n` pages is `n` loads of memory that lies together.
//!
//! **The switch.** The table is kept in every mode (a store per page noted), so the switch
//! can change while the title runs. Off: nothing reads it. `1`: the looks and the refreshes'
//! answers (ranges up to [`MOST`] pages; longer ones go by the map, which skips what was
//! never written) read the table. `verify`: both are read, the map's answer is used, and
//! answers that differ are counted: **must be 0**. Line every 5 s while on or verifying.

use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

/// Pages to a piece (1 GiB) and pieces (128 TiB).
const IN_PIECE: usize = 1 << 14;
const PIECES: usize = 1 << 17;

type Piece = [AtomicU64; IN_PIECE];

static TABLE: [AtomicPtr<Piece>; PIECES] = [const { AtomicPtr::new(std::ptr::null_mut()) }; PIECES];

/// 0 off, 1 on, 2 verify.
static MODE: crate::live::Switch = crate::live::Switch::new("DILIH_JOURNAL_FLAT", read_mode);

fn read_mode(text: Option<&str>) -> u64 {
    // On by default since run AO163 (2026-12-03, live A/B 5 rounds: submit thread busy -2.4 ms, preparing
    // -2.5 ms, copies -1.6 ms; AO162 verify clean); `=0` turns it off.
    match text.map(str::trim) {
        None | Some("1") => 1,
        Some("verify") => 2,
        _ => 0,
    }
}

#[inline]
pub(super) fn mode() -> u64 {
    MODE.get()
}

/// The longest range (in pages) whose answer for a refresh is read from the table: 256 MiB.
pub(super) const MOST: usize = 4096;

/// Whether the table has a place for every page of `[first, last)` (all of user memory has;
/// what has none is answered by the map).
#[inline]
pub(super) fn holds(first: usize, last: usize) -> bool {
    first <= last && last <= PIECES * IN_PIECE
}

fn piece(page: usize) -> Option<&'static Piece> {
    let p = TABLE.get(page / IN_PIECE)?.load(Ordering::Acquire);
    // SAFETY: null, or a piece made by `note`, never freed.
    unsafe { p.as_ref() }
}

/// `page` was found written by asking `now` (the journal's lock is held alone).
pub(super) fn note(page: usize, now: u64) {
    let Some(slot) = TABLE.get(page / IN_PIECE) else {
        return;
    };
    let mut p = slot.load(Ordering::Acquire);
    if p.is_null() {
        // (Stamp 0: never written. Made on the heap: a piece is 128 KiB.)
        let all: Box<[AtomicU64]> = (0..IN_PIECE).map(|_| AtomicU64::new(0)).collect();
        let Ok(made) = Box::<Piece>::try_from(all) else {
            return;
        };
        let made = Box::into_raw(made);
        match slot.compare_exchange(std::ptr::null_mut(), made, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => p = made,
            Err(other) => {
                // SAFETY: ours, not shared.
                drop(unsafe { Box::from_raw(made) });
                p = other;
            }
        }
    }
    // SAFETY: a piece, never freed.
    let piece = unsafe { &*p };
    piece[page % IN_PIECE].store(now, Ordering::Release);
}

/// (Tests) The asking that last found `page` written (0: never).
#[cfg(test)]
pub(super) fn last(page: usize) -> u64 {
    piece(page).map_or(0, |p| p[page % IN_PIECE].load(Ordering::Acquire))
}

/// Whether no page of `[first, first + taken.len())` was written after the copy took it:
/// each page's stamp is at most `taken` of it, or `ranged`. As the map says it in
/// [`super::nothing_new`] (a page never written has no entry there and stamp 0 here).
pub(super) fn none_newer(first: usize, taken: &[u64], ranged: u64) -> bool {
    let mut i = 0;
    while i < taken.len() {
        let page = first + i;
        // To the end of this piece.
        let n = (IN_PIECE - page % IN_PIECE).min(taken.len() - i);
        if let Some(p) = piece(page) {
            let stamps = &p[page % IN_PIECE..page % IN_PIECE + n];
            if !stamps.iter().zip(&taken[i..i + n]).all(|(s, &at)| s.load(Ordering::Acquire) <= at.max(ranged)) {
                return false;
            }
        }
        i += n;
    }
    true
}

/// The pages of `[first, last)` ever found written with their stamps, in page order: what
/// the map's range gives.
pub(super) fn written_in(first: usize, last: usize) -> Vec<(usize, u64)> {
    let mut out = Vec::new();
    let mut page = first;
    while page < last {
        let n = (IN_PIECE - page % IN_PIECE).min(last - page);
        if let Some(p) = piece(page) {
            for (k, s) in p[page % IN_PIECE..page % IN_PIECE + n].iter().enumerate() {
                let stamp = s.load(Ordering::Acquire);
                if stamp != 0 {
                    out.push((page + k, stamp));
                }
            }
        }
        page += n;
    }
    out
}

/// Since the last line: looks answered by the table, answers given for refreshes, the pages
/// of both; verified looks and answers, and those that differed; differences since the start.
static N: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const LOOKS: usize = 0;
const ANSWERS: usize = 1;
const PAGES: usize = 2;
const VERIFIED: usize = 3;
const DIFFERED: usize = 4;
const DIFFERED_EVER: usize = 5;
const DUE: usize = 6;

/// (Tests) Answers that differed under `verify`, since the start.
#[cfg(test)]
pub(super) fn differed_ever() -> u64 {
    N[DIFFERED_EVER].load(Ordering::Relaxed)
}

/// A look over `pages` pages was answered (or verified: `differed` says how it came out).
pub(super) fn looked(pages: usize, verified: Option<bool>) {
    counted(LOOKS, pages, verified);
}

/// An answer for a refresh over `pages` pages.
pub(super) fn answered(pages: usize, verified: Option<bool>) {
    counted(ANSWERS, pages, verified);
}

thread_local! {
    /// This thread's looks, answers and pages not yet added to [`N`] (every 256th look or
    /// answer adds them: the looks run on several threads, which would pass one line around).
    static MINE: std::cell::Cell<[u64; 3]> = const { std::cell::Cell::new([0; 3]) };
}

fn counted(what: usize, pages: usize, verified: Option<bool>) {
    use Ordering::Relaxed;
    let mut mine = MINE.get();
    mine[what] += 1;
    mine[PAGES] += pages as u64;
    if mine[LOOKS] + mine[ANSWERS] < 256 && verified != Some(true) {
        MINE.set(mine);
        if verified.is_some() {
            N[VERIFIED].fetch_add(1, Relaxed);
        }
        return;
    }
    MINE.set([0; 3]);
    for (i, n) in mine.into_iter().enumerate() {
        N[i].fetch_add(n, Relaxed);
    }
    if let Some(differed) = verified {
        N[VERIFIED].fetch_add(1, Relaxed);
        if differed {
            N[DIFFERED].fetch_add(1, Relaxed);
            let ever = N[DIFFERED_EVER].fetch_add(1, Relaxed) + 1;
            if ever.is_power_of_two() {
                tracing::warn!(ever, "the journal's flat table and its map answered differently (DILIH_JOURNAL_FLAT=verify): MUST BE 0");
            }
        }
    }
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static FRAME: AtomicU64 = AtomicU64::new(0);
    let ms = START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64;
    let due = N[DUE].load(Relaxed);
    if ms < due || N[DUE].compare_exchange(due, ms + 5000, Relaxed, Relaxed).is_err() {
        return;
    }
    let frame = crate::frame::current();
    let frames = frame.saturating_sub(FRAME.swap(frame, Relaxed)).max(1) as f64;
    let v: [u64; 5] = std::array::from_fn(|i| N[i].swap(0, Relaxed));
    tracing::info!("{}", text(mode(), &v, N[DIFFERED_EVER].load(Relaxed), frames));
}

fn text(mode: u64, v: &[u64; 5], ever: u64, frames: f64) -> String {
    let f = |n: u64| n as f64 / frames;
    let head = format!(
        "journal flat table (DILIH_JOURNAL_FLAT={}), per frame over 5 s: {:.0} looks and {:.0} refreshes' answers over {:.0} pages of 64 KiB",
        if mode == 2 { "verify" } else { "1" },
        f(v[LOOKS]),
        f(v[ANSWERS]),
        f(v[PAGES]),
    );
    if mode == 2 {
        format!("{head} read from the table and from the map, the map's used; {} compared in the window, {} differed ({ever} since the start; MUST BE 0)", v[VERIFIED], v[DIFFERED])
    } else {
        format!("{head} read from the table, not the map")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pages no other test's memory lies at (the top piece of the table).
    const BASE: usize = (PIECES - 1) * IN_PIECE;

    #[test]
    fn the_switch_reads_0_1_and_verify() {
        assert_eq!(read_mode(None), 1);
        assert_eq!(read_mode(Some("0")), 0);
        assert_eq!(read_mode(Some("1")), 1);
        assert_eq!(read_mode(Some(" verify ")), 2);
    }

    #[test]
    fn a_page_keeps_its_last_stamp() {
        let page = BASE + 100;
        assert_eq!(last(page), 0);
        note(page, 7);
        note(page, 9);
        assert_eq!(last(page), 9);
        assert_eq!(last(page + 1), 0);
        // Past the table: nothing kept, and the callers are told to go by the map.
        note(PIECES * IN_PIECE + 5, 3);
        assert_eq!(last(PIECES * IN_PIECE + 5), 0);
        assert!(holds(page, page + 1) && holds(0, PIECES * IN_PIECE));
        assert!(!holds(PIECES * IN_PIECE, PIECES * IN_PIECE + 6));
    }

    #[test]
    fn the_table_answers_as_the_map_does() {
        // A map and the table filled alike, over two pieces' border; then every look the
        // journal makes of them, both ways.
        let first = BASE - 40;
        let mut map = std::collections::BTreeMap::new();
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..60 {
            let (page, stamp) = (first + (next() % 80) as usize, 1 + next() % 50);
            map.insert(page, stamp);
            note(page, stamp);
        }
        assert_eq!(written_in(first, first + 80), map.range(first..first + 80).map(|(&p, &w)| (p, w)).collect::<Vec<_>>());
        for _ in 0..2000 {
            let a = first + (next() % 80) as usize;
            let n = 1 + (next() % (first as u64 + 80 - a as u64)) as usize;
            let taken: Vec<u64> = (0..n).map(|_| next() % 55).collect();
            let ranged = if next() % 3 == 0 { next() % 55 } else { 0 };
            let by_map = map.range(a..a + n).all(|(&page, &write)| write <= taken[page - a].max(ranged));
            assert_eq!(none_newer(a, &taken, ranged), by_map, "{a} {n} {ranged}");
            assert_eq!(written_in(a, a + n), map.range(a..a + n).map(|(&p, &w)| (p, w)).collect::<Vec<_>>());
        }
    }

    #[test]
    fn the_line_says_what_was_read_and_what_verify_found() {
        let on = text(1, &[150_000, 10_000, 2_000_000, 0, 0], 0, 10.0);
        assert!(on.contains("DILIH_JOURNAL_FLAT=1"), "{on}");
        assert!(on.contains("15000 looks and 1000 refreshes' answers over 200000 pages"), "{on}");
        let verify = text(2, &[150_000, 10_000, 2_000_000, 160_000, 0], 0, 10.0);
        assert!(verify.contains("160000 compared in the window, 0 differed (0 since the start; MUST BE 0)"), "{verify}");
    }
}
