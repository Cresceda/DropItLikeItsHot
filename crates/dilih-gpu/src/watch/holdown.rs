//! (`DILIH_ASK_HOLD_OWN=1|verify`, live; off unless set) A submission's asking holds, in
//! [`super::ASKING`], only the pages it asks the kernel about, in both of its parts.
//!
//! **Why.** An asking forgets what it answers, so no two threads may ask about the same pages
//! before the first one's answer is in the journal. The submission's asking held *everything*
//! for as long as it lasted (some 6 ms a frame over 19 submissions on the deck): the graphics
//! heap mirror's passes, texture refreshes, landings and the refresh helpers' own askings all
//! stood behind it, and it stood behind theirs. AO162 counted 24 such waits a frame, 4.2 ms of
//! all threads' time. `DILIH_ASK_HOLD_RUNS=1` (not live, off) does this for the first part
//! ([`super::ask_ahead`]); the second ([`super::ask_rest`], the ranges that lie alone, a
//! kernel call each) still held everything.
//!
//! **What changes.** First part: as `DILIH_ASK_HOLD_RUNS` (the runs asked about, taken
//! together). Second part: the ranges it may ask about are listed first (those not known by
//! their bits, in the order given), the ones the first part does not hold are held together
//! ([`super::Asking::hold_many`]) until what was found is in the journal, and only the listed
//! ranges are asked.
//!
//! **Why that is right.**
//! 1. The rule itself is kept: every page the asking asks the kernel about is held from before
//!    its call until its answer is noted, so no other thread's asking of those pages falls in
//!    between. That is all the hold was for.
//! 2. Another thread's asking of *other* pages meanwhile is noted in the journal as any asking
//!    is, under its own number. The submission's asking gets its number when it notes, after
//!    its calls: higher than those. A copy takes a page noted above the number it took the
//!    page at, whoever noted it.
//! 3. During the second part the journal's standing ranges are taken out (as before), so a
//!    refresh on another thread asks the kernel itself for a range of the first part: found
//!    written, noted, and so in the journal before the asking stands again. Before, that
//!    refresh waited for the whole asking; the pages and their notes are the same.
//! 4. A range the second part asks about is one it listed and holds: the list is made once (a
//!    block published between listing and asking is asked all the same, which is always
//!    allowed; one that stopped being published is not in the list and is left to `writes`,
//!    as a range the asking does not hold always is).
//!
//! **`=verify`.** Everything is held, as before. Counted: the waits of other threads behind
//! the submission's asking, split by whether their pages meet what it asks about (those would
//! wait with the switch on too) or not (those would go on): the size of the gain. With `=1`,
//! before each kernel call of the asking: whether another thread holds pages of it (**must be
//! 0**: the hold was granted with none, and later ones wait).
//!
//! Live: read once at each part of an asking; a part begun under one value ends under it.

use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

pub(super) const OFF: u64 = 0;
pub(super) const ON: u64 = 1;
pub(super) const VERIFY: u64 = 2;

// On by default since run AO175 (2026-12-04, 1440p live A/B, 6 rounds, with ASK_HOLD_OWN/LOOK_GEN together):
// submit thread busy -3.05 ms (5 of 5 decided rounds), preparing -2.75 ms, fps +0.3, p99 -2.4 ms; AO170 verify
// clean; picture clean. `=0` turns it off.
fn read(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        None | Some("1") => ON,
        Some("verify") => VERIFY,
        _ => OFF,
    }
}

static S: crate::live::Switch = crate::live::Switch::new("DILIH_ASK_HOLD_OWN", read);

/// The mode now.
#[inline]
pub(super) fn mode() -> u64 {
    S.get()
}

/// Parts of askings that held their own pages (on) or would have (verify); the page ranges
/// they held; kernel calls checked; calls with another thread's hold on their pages.
const C_PARTS: usize = 0;
const C_RANGES: usize = 1;
const C_CHECKED: usize = 2;
const C_MET: usize = 3;
/// (Verify) Waits of other threads behind an asking that held everything, and their
/// nanoseconds: for pages it asks about, for other memory.
const C_WAIT_SAME: usize = 4;
const C_WAIT_SAME_NS: usize = 5;
const C_WAIT_OTHER: usize = 6;
const C_WAIT_OTHER_NS: usize = 7;
const COUNTS_N: usize = 8;
static COUNTS: [AtomicU64; COUNTS_N] = [const { AtomicU64::new(0) }; COUNTS_N];
/// Calls met since the start.
static MET: AtomicU64 = AtomicU64::new(0);

fn count(i: usize, n: u64) {
    COUNTS[i].fetch_add(n, Relaxed);
}

/// (Verify) What the asking that holds everything now would hold with the switch on.
static WOULD: Mutex<Option<Vec<(usize, usize)>>> = Mutex::new(None);

/// (Verify) The asking that holds everything asks about `ranges`; until dropped.
pub(super) struct Would;

pub(super) fn would(ranges: Vec<(usize, usize)>) -> Would {
    count(C_PARTS, 1);
    count(C_RANGES, ranges.len() as u64);
    *WOULD.lock().unwrap_or_else(|e| e.into_inner()) = Some(ranges);
    Would
}

impl Drop for Would {
    fn drop(&mut self) {
        *WOULD.lock().unwrap_or_else(|e| e.into_inner()) = None;
        line_if_due();
    }
}

/// (Verify) A thread is about to wait for pages `[first, last)`: `Some(whether they meet what
/// the asking that holds everything asks about)`, `None` if no such asking is under way.
pub(super) fn waits_behind(first: usize, last: usize) -> Option<bool> {
    if mode() != VERIFY {
        return None;
    }
    WOULD.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|r| r.iter().any(|&(a, b)| a < last && first < b))
}

/// (Verify) That wait, begun at `at`, is over.
pub(super) fn waited_behind(same: bool, at: Instant) {
    let ns = at.elapsed().as_nanos() as u64;
    count(if same { C_WAIT_SAME } else { C_WAIT_OTHER }, 1);
    count(if same { C_WAIT_SAME_NS } else { C_WAIT_OTHER_NS }, ns);
}

/// (On) A part of an asking holds `ranges` of its own.
pub(super) fn held(ranges: usize) {
    count(C_PARTS, 1);
    count(C_RANGES, ranges as u64);
    line_if_due();
}

/// How many of `ranges` meet pages `[first, last)`.
fn meeting(ranges: &[(usize, usize)], first: usize, last: usize) -> usize {
    ranges.iter().filter(|&&(a, b)| a < last && first < b).count()
}

/// (On) Before a kernel call about `[first, last)` by an asking that holds `ours`: of all the
/// ranges `held` now, none but its own may meet those pages. Whether that is so.
pub(super) fn alone(held: &[(usize, usize)], ours: &[(usize, usize)], first: usize, last: usize) -> bool {
    count(C_CHECKED, 1);
    let alone = meeting(held, first, last) <= meeting(ours, first, last);
    if !alone {
        count(C_MET, 1);
        if MET.fetch_add(1, Relaxed) < 16 {
            tracing::warn!(
                first = format_args!("{:#x}", first * super::PAGE),
                last = format_args!("{:#x}", last * super::PAGE),
                "asking holds (DILIH_ASK_HOLD_OWN=1): another thread holds pages this asking is about to ask the kernel about (MUST NOT HAPPEN)"
            );
        }
    }
    alone
}

/// The line, when 5 s have gone by since the last.
fn line_if_due() {
    static DUE: AtomicU64 = AtomicU64::new(0);
    static START: OnceLock<Instant> = OnceLock::new();
    static FRAME: AtomicU64 = AtomicU64::new(0);
    let ms = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let due = DUE.load(Relaxed);
    if ms < due || DUE.compare_exchange(due, ms + 5000, Relaxed, Relaxed).is_err() {
        return;
    }
    let frame = crate::frame::current();
    let frames = frame.saturating_sub(FRAME.swap(frame, Relaxed));
    let counts: [u64; COUNTS_N] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    if due == 0 || frames == 0 {
        return;
    }
    tracing::info!("{}", text(mode(), &counts, frames as f64, MET.load(Relaxed)));
}

fn text(mode: u64, c: &[u64; COUNTS_N], frames: f64, met: u64) -> String {
    let n = |v: u64| v as f64 / frames;
    let ms = |ns: u64| ns as f64 / 1e6 / frames;
    if mode == VERIFY {
        format!(
            "asking holds (DILIH_ASK_HOLD_OWN=verify), per frame over 5 s: {:.1} parts of submissions' askings held everything and asked about {:.0} \
             page ranges; other threads waited behind them {:.1} times {:.2} ms for pages they asked about (would wait with the switch on too) and \
             {:.1} times {:.2} ms for other memory (would go on)",
            n(c[C_PARTS]),
            n(c[C_RANGES]),
            n(c[C_WAIT_SAME]),
            ms(c[C_WAIT_SAME_NS]),
            n(c[C_WAIT_OTHER]),
            ms(c[C_WAIT_OTHER_NS]),
        )
    } else {
        format!(
            "asking holds (DILIH_ASK_HOLD_OWN=1), per frame over 5 s: {:.1} parts of submissions' askings held their own {:.0} page ranges, not \
             everything; {:.0} kernel calls checked, {:.0} with another thread's hold on their pages ({} since the start; MUST BE 0)",
            n(c[C_PARTS]),
            n(c[C_RANGES]),
            n(c[C_CHECKED]),
            n(c[C_MET]),
            met,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_reads_0_1_and_verify() {
        assert_eq!(read(None), ON);
        assert_eq!(read(Some("0")), OFF);
        assert_eq!(read(Some("1")), ON);
        assert_eq!(read(Some(" verify ")), VERIFY);
    }

    #[test]
    fn a_call_is_alone_when_only_its_own_holds_meet_it() {
        let ours = [(10, 20), (40, 50)];
        // Ours and a hold of other memory.
        assert!(alone(&[(10, 20), (40, 50), (100, 110)], &ours, 10, 20));
        // Another thread's hold over pages of the call.
        let before = MET.load(Relaxed);
        assert!(!alone(&[(10, 20), (40, 50), (15, 16)], &ours, 10, 20));
        assert!(!alone(&[(10, 20), (40, 50), (0, usize::MAX)], &ours, 40, 50));
        assert_eq!(MET.load(Relaxed), before + 2);
        MET.fetch_sub(2, Relaxed);
    }

    #[test]
    fn the_lines_say_what_was_held_and_who_waited() {
        let mut c = [0u64; COUNTS_N];
        c[C_PARTS] = 380;
        c[C_RANGES] = 4_000;
        c[C_WAIT_SAME] = 20;
        c[C_WAIT_SAME_NS] = 3_000_000;
        c[C_WAIT_OTHER] = 220;
        c[C_WAIT_OTHER_NS] = 39_000_000;
        let line = text(VERIFY, &c, 10.0, 0);
        assert!(line.contains("38.0 parts of submissions' askings held everything and asked about 400 page ranges"), "{line}");
        assert!(line.contains("2.0 times 0.30 ms for pages they asked about (would wait with the switch on too) and 22.0 times 3.90 ms for other memory (would go on)"), "{line}");
        c[C_CHECKED] = 3_770;
        let line = text(ON, &c, 10.0, 0);
        assert!(line.contains("held their own 400 page ranges, not everything; 377 kernel calls checked, 0 with another thread's hold on their pages (0 since the start; MUST BE 0)"), "{line}");
    }
}

/// The asking itself, on real write-watched memory.
#[cfg(test)]
mod asking_tests {
    use super::super::{Asking, PAGE, ask_once, ask_once_end, asked};
    use std::sync::mpsc;
    use std::time::Duration;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

    const MEM_WRITE_WATCH: u32 = 0x20_0000;
    const PAGES: usize = 8;

    fn region() -> usize {
        // SAFETY: a plain allocation, never given back.
        let at = unsafe { VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) as usize };
        assert!(at != 0);
        at
    }

    fn write(at: usize) {
        // SAFETY: the test's own memory.
        unsafe { (at as *mut u8).write_volatile(7) };
    }

    /// The pages of `[from, to)` the journal has as written at or after asking `since`.
    fn noted(from: usize, to: usize, since: u64) -> Vec<usize> {
        let (_, pages) = asked(from, to).expect("the asking holds the range");
        pages.into_iter().filter(|p| p.1 >= since).map(|p| p.0 - from / PAGE).collect()
    }

    /// Both parts of the asking, each mode: the same pages are found written and the asking
    /// stands for the same ranges; with the switch on no call met another thread's hold.
    #[test]
    fn the_asking_finds_the_same_pages_in_every_mode() {
        for mode in [None, Some("verify"), Some("1")] {
            crate::live::set_for_test("DILIH_ASK_HOLD_OWN", mode);
            let r = region();
            let met = super::MET.load(super::Relaxed);
            let since = crate::watch::asking_now() + 1;
            write(r + PAGE + 5);
            write(r + 5 * PAGE);
            write(r + 7 * PAGE + 9);
            // Two ranges close together (the first part: one run) and one that lies alone
            // among them for the second part: far enough only if asked on its own.
            ask_once(&[(r, r + 2 * PAGE), (r + 4 * PAGE, r + 6 * PAGE)]);
            assert_eq!(noted(r, r + 2 * PAGE, since), [1], "{mode:?}");
            assert_eq!(noted(r + 4 * PAGE, r + 6 * PAGE, since), [1], "{mode:?}");
            ask_once(&[(r + 6 * PAGE, r + 8 * PAGE)]);
            assert_eq!(noted(r + 6 * PAGE, r + 8 * PAGE, since), [1], "{mode:?}");
            assert!(asked(r, r + 2 * PAGE).is_none(), "the asking before stands no longer");
            ask_once_end();
            assert_eq!(super::MET.load(super::Relaxed), met, "{mode:?}");
        }
        crate::live::set_for_test("DILIH_ASK_HOLD_OWN", None);
    }

    /// Another thread holds other memory for an asking of its own: with the switch on the
    /// submission's asking goes on beside it; off (and verifying) it waits, as before. A hold
    /// on pages the asking asks about is waited for either way.
    #[test]
    fn the_asking_goes_on_beside_a_hold_of_other_memory() {
        let r = region();
        let alone = (r + 6 * PAGE, r + 8 * PAGE);
        let ask = move |ranges: Vec<(usize, usize)>| {
            let (tx, rx) = mpsc::channel();
            let t = std::thread::spawn(move || {
                ask_once(&ranges);
                tx.send(()).ok();
            });
            (rx, t)
        };
        for (mode, far_waits) in [(Some("0"), true), (Some("verify"), true), (Some("1"), false)] {
            crate::live::set_for_test("DILIH_ASK_HOLD_OWN", mode);
            for ranges in [vec![(r, r + 2 * PAGE), (r + 4 * PAGE, r + 6 * PAGE)], vec![alone]] {
                // Other memory held.
                let other = Asking::hold(1 << 40, (1 << 40) + 1);
                let (rx, t) = ask(ranges.clone());
                let went = rx.recv_timeout(Duration::from_millis(if far_waits { 150 } else { 10_000 })).is_ok();
                assert_eq!(went, !far_waits, "{mode:?} {ranges:?}");
                drop(other);
                if far_waits {
                    assert!(rx.recv_timeout(Duration::from_secs(10)).is_ok(), "{mode:?}: the asking never went on");
                }
                t.join().ok();
                // Pages of its own held: waited for in every mode.
                let (first, last) = (ranges[0].0 / PAGE, ranges[0].1 / PAGE);
                let ours = Asking::hold(first, last);
                let (rx, t) = ask(ranges.clone());
                assert!(rx.recv_timeout(Duration::from_millis(150)).is_err(), "{mode:?}: asked about pages another thread held");
                drop(ours);
                assert!(rx.recv_timeout(Duration::from_secs(10)).is_ok(), "{mode:?}: the asking never went on");
                t.join().ok();
                ask_once_end();
            }
        }
        crate::live::set_for_test("DILIH_ASK_HOLD_OWN", None);
    }
}
