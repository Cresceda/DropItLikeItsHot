//! (`DILIH_LOOK_GEN=1|verify`, live; off unless set) A copy found clean stays clean until a
//! block of its range changes: most looks are answered from two numbers, with no lock of the
//! journal and no walk of its notes.
//!
//! **Why.** A frame makes some 16,000 looks (`Shadow::nothing_new`: "would a refresh of this
//! range copy anything?"), nine in ten of which find nothing (AO162: 16,225 looks, 13.5 ms of
//! all threads' time). Each takes three locks of the copy and the journal's shared lock, walks
//! every range of the submission's asking and descends the journal's map. The same copies are
//! looked at frame after frame, and several times a frame, with nothing written between.
//!
//! **What is kept.** When a full look finds `[from, to)` of a copy clean, the copy keeps a
//! stamp ([`Stamps`], two a copy): the range, the watch's block number read *before* the look
//! began (`watch::block_seq_now`), and the note the look used (the asking after which a range
//! holding it was taken whole, 0 if every page had its own).
//!
//! **What a later look does.** For a range inside a stamp's, in this order:
//! 1. no range shaders may be writing meets it (the copy's `pending`, under its lock, as the
//!    look);
//! 2. it is known by its bits, or the asking that stands holds it, as the look asks
//!    (`watch::clean_since`: the heap hooks' writes told first, the asking's ranges as this
//!    thread last read them and read again under the journal's lock whenever they changed);
//! 3. no block of the range has a number above the stamp's.
//!
//! All three: "nothing new", and the full look is not made.
//!
//! **Why that is the look's answer.** The full look says clean when (a) no shaders' range
//! meets it, (b) bits or asking cover it, (c) the copy's notes say every page was taken at or
//! after its last write in the journal. (a) and (b) are asked again, now. For (c): every
//! journal note raises its block's number before the note is in the map, under the journal's
//! write lock, so with no block above the stamp's number the journal's notes of the range are
//! the ones the stamping look read under its read lock (a note made while it looked has a
//! number above the stamp's: the number was read first). A bit cleared and a write beside a
//! guard raise the number too. The copy's own notes only rise (`copied`), so (c) holds as it
//! did, with one difference: the two `ranged` slots may since hold other ranges, and the full
//! look would then say "ask" for want of that note, though the copy's bytes are as current as
//! when it was stamped. The stamp keeps the note, so it answers clean there. That case is
//! counted apart ("the look lacked a note the stamp kept") and is not a difference: the full
//! look made again with the kept note agrees.
//!
//! A stamp is never trusted for more than the look: a range the asking does not cover is not
//! answered (writes since are not in the journal yet), and a copy made again starts with none.
//!
//! **`=verify`.** The stamps are kept and asked, their answers not used: the full look is made
//! every time and compared. Where the stamp said clean and the look did not: the look again
//! with the stamp's note (agrees: the kept-note case), else the stamp asked again (no longer
//! clean: something changed between the two, a note by another thread), else **a difference:
//! must be 0**. With `=1` every 64th stamped answer of a thread is checked the same way, so a
//! live run keeps counting.
//!
//! **Cost.** Off: one atomic load a look. On: a stamp's four words, the copy's `pending` lock,
//! the bits or a search by halving in this thread's copy of the asking's ranges, and one
//! number a block. The asking's ranges are also kept sorted for the threads to read (a copy
//! and a sort of a few hundred ranges at each asking).

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};
use std::time::Instant;

/// `DILIH_LOOK_GEN`: 0 off, 1 on, 2 verify.
pub(crate) const OFF: u64 = 0;
pub(crate) const ON: u64 = 1;
pub(crate) const VERIFY: u64 = 2;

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

static S: crate::live::Switch = crate::live::Switch::new("DILIH_LOOK_GEN", read);

/// The mode now. Read at each look: a look begun under one value ends under it.
#[inline]
pub(crate) fn mode() -> u64 {
    S.get()
}

/// Stamps a copy keeps.
const SLOTS: usize = 2;

/// One stamp: `[from, to)` found clean with the block number at `n`, by a look that used the
/// note `note`; under a sequence count that is odd while a writer is in it (`to == 0`: empty).
#[derive(Default)]
struct Slot {
    seq: AtomicU64,
    from: AtomicUsize,
    to: AtomicUsize,
    n: AtomicU64,
    note: AtomicU64,
}

impl Slot {
    /// The stamp, whole (`None`: empty, or a writer is in it).
    #[inline]
    fn get(&self) -> Option<(usize, usize, u64, u64)> {
        let seq = self.seq.load(Ordering::Acquire);
        if seq & 1 != 0 {
            return None;
        }
        let got = (
            self.from.load(Ordering::Relaxed),
            self.to.load(Ordering::Relaxed),
            self.n.load(Ordering::Relaxed),
            self.note.load(Ordering::Relaxed),
        );
        fence(Ordering::Acquire);
        (self.seq.load(Ordering::Relaxed) == seq && got.1 != 0).then_some(got)
    }

    /// Takes the stamp (a writer that finds another in the slot leaves it).
    fn set(&self, from: usize, to: usize, n: u64, note: u64) {
        let seq = self.seq.load(Ordering::Relaxed);
        if seq & 1 != 0 || self.seq.compare_exchange(seq, seq + 1, Ordering::Acquire, Ordering::Relaxed).is_err() {
            return;
        }
        fence(Ordering::Release);
        self.from.store(from, Ordering::Relaxed);
        self.to.store(to, Ordering::Relaxed);
        self.n.store(n, Ordering::Relaxed);
        self.note.store(note, Ordering::Relaxed);
        self.seq.store(seq + 2, Ordering::Release);
    }
}

/// A copy's stamps. Read and written without a lock.
#[derive(Default)]
pub(crate) struct Stamps([Slot; SLOTS]);

impl Stamps {
    /// The stamps whose range holds `[from, to)`: each `(number, note)`.
    #[inline]
    pub(crate) fn over(&self, from: usize, to: usize) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.0.iter().filter_map(move |s| s.get().filter(|&(a, b, ..)| a <= from && to <= b).map(|(_, _, n, note)| (n, note)))
    }

    /// `[from, to)` was found clean by a look that began with the block number at `n` and
    /// used the note `note`. Into the slot that holds this very range, else one whose range
    /// lies inside it, else an empty one, else one picked by the range (a wider stamp is
    /// left: it still answers for its other parts).
    pub(crate) fn remember(&self, from: usize, to: usize, n: u64, note: u64) {
        let held: [Option<(usize, usize)>; SLOTS] = std::array::from_fn(|i| self.0[i].get().map(|(a, b, ..)| (a, b)));
        let slot = held
            .iter()
            .position(|h| *h == Some((from, to)))
            .or_else(|| held.iter().position(|h| h.is_some_and(|(a, b)| from <= a && b <= to)))
            .or_else(|| held.iter().position(Option::is_none))
            .unwrap_or_else(|| {
                let h = (from as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (to as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
                // (Of the two, not the wider one that holds this range, if there is one.)
                let pick = ((h >> 32) as usize) % SLOTS;
                let wider = |i: usize| held[i].is_some_and(|(a, b)| a <= from && to <= b);
                if wider(pick) && !wider((pick + 1) % SLOTS) { (pick + 1) % SLOTS } else { pick }
            });
        self.0[slot].set(from, to, n, note);
        count(C_STAMPED, 1);
    }
}

// Counts since the last line.
/// Looks answered by a stamp (on).
const C_HITS: usize = 0;
/// Full looks made with the switch on or verifying, and those that found nothing new.
const C_LOOKS: usize = 1;
const C_LOOKS_CLEAN: usize = 2;
/// Stamps written.
const C_STAMPED: usize = 3;
/// Stamped answers compared with the full look (verify: all; on: every 64th), and of those
/// where the stamp said clean: the look agreed; the look lacked a note the stamp kept;
/// something changed between the two; a difference.
const C_COMPARED: usize = 4;
const C_AGREED: usize = 5;
const C_KEPT_NOTE: usize = 6;
const C_MEANWHILE: usize = 7;
const C_DIFFER: usize = 8;
/// Nanoseconds of the full looks (for the estimate) and of the stamps' answers that were timed.
const C_LOOK_NS: usize = 9;
const C_HIT_NS: usize = 10;
const C_HITS_TIMED: usize = 11;
const COUNTS_N: usize = 12;

static COUNTS: [AtomicU64; COUNTS_N] = [const { AtomicU64::new(0) }; COUNTS_N];
/// Differences since the start.
static DIFFERED: AtomicU64 = AtomicU64::new(0);

#[inline]
fn count(i: usize, n: u64) {
    COUNTS[i].fetch_add(n, Ordering::Relaxed);
}

thread_local! {
    /// Stamped answers of this thread not yet in [`COUNTS`] (they are added 64 at a time: a
    /// count every thread writes at every look is a cache line they pass around).
    static HITS: Cell<u64> = const { Cell::new(0) };
}

/// Every stamped answer the look is compared with.
const CHECK_EVERY: u64 = 64;

/// A stamp answered a look of this thread. `true` at every 64th: that one is made in full
/// and compared.
#[inline]
pub(crate) fn hit() -> bool {
    HITS.with(|h| {
        let n = h.get() + 1;
        h.set(n);
        if n.is_multiple_of(CHECK_EVERY) {
            count(C_HITS, CHECK_EVERY);
            true
        } else {
            false
        }
    })
}

/// The clock for a stamp's answer, where it is timed: every one with `verify`, with the switch
/// on the one of this thread that is compared.
#[inline]
pub(crate) fn timing(mode: u64) -> Option<Instant> {
    (mode == VERIFY || HITS.with(|h| (h.get() + 1).is_multiple_of(CHECK_EVERY))).then(Instant::now)
}

/// The clock, for a full look made with the switch on or verifying.
#[inline]
pub(crate) fn began() -> Instant {
    Instant::now()
}

/// A full look begun at `at` found nothing new (`clean`) or not.
pub(crate) fn looked(at: Instant, clean: bool) {
    count(C_LOOKS, 1);
    count(C_LOOKS_CLEAN, u64::from(clean));
    count(C_LOOK_NS, at.elapsed().as_nanos() as u64);
    line_if_due();
}

/// A stamp's answer took the time since `at` (the ones compared are timed).
pub(crate) fn hit_took(at: Instant) {
    count(C_HIT_NS, at.elapsed().as_nanos() as u64);
    count(C_HITS_TIMED, 1);
}

/// What a comparison of a stamp that said clean with the full look came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Compared {
    /// The look found nothing new either.
    Agreed,
    /// The look said "ask" for want of a note the stamp kept; with that note it agrees.
    KeptNote,
    /// The stamp, asked again after the look, no longer says clean: something changed
    /// between the two.
    Meanwhile,
    /// Neither: must not happen.
    Differ,
}

/// The comparison of a stamp that said clean: the look's answer (`look`), the look's answer
/// with the stamp's note (`with_note`), and the stamp asked again afterwards (`again`, asked
/// only if neither agrees).
pub(crate) fn compare(look: bool, with_note: bool, again: impl FnOnce() -> bool) -> Compared {
    let what = if look {
        Compared::Agreed
    } else if with_note {
        Compared::KeptNote
    } else if !again() {
        Compared::Meanwhile
    } else {
        Compared::Differ
    };
    count(C_COMPARED, 1);
    count(
        match what {
            Compared::Agreed => C_AGREED,
            Compared::KeptNote => C_KEPT_NOTE,
            Compared::Meanwhile => C_MEANWHILE,
            Compared::Differ => C_DIFFER,
        },
        1,
    );
    if what == Compared::Differ {
        DIFFERED.fetch_add(1, Ordering::Relaxed);
    }
    what
}

/// A difference, told (the first sixteen).
pub(crate) fn differed(start: u64, from: usize, to: usize) {
    if DIFFERED.load(Ordering::Relaxed) <= 16 {
        tracing::warn!(
            copy = format_args!("{start:#x}"),
            from = format_args!("{from:#x}"),
            to = format_args!("{to:#x}"),
            "look stamps (DILIH_LOOK_GEN): a stamp said clean where the full look, with the stamp's note, did not, and the stamp still says so (MUST NOT HAPPEN)"
        );
    }
}

/// (Tests) Differences since the start.
#[cfg(test)]
pub(crate) fn differences() -> u64 {
    DIFFERED.load(Ordering::Relaxed)
}

/// The line, when 5 s have gone by since the last.
fn line_if_due() {
    static DUE: AtomicU64 = AtomicU64::new(0);
    static START: OnceLock<Instant> = OnceLock::new();
    static FRAME: AtomicU64 = AtomicU64::new(0);
    let ms = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let due = DUE.load(Ordering::Relaxed);
    if ms < due || DUE.compare_exchange(due, ms + 5000, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let frame = crate::frame::current();
    let frames = frame.saturating_sub(FRAME.swap(frame, Ordering::Relaxed));
    let counts: [u64; COUNTS_N] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    if due == 0 || frames == 0 {
        // (The first window is not a whole one.)
        return;
    }
    tracing::info!("{}", text(mode(), &counts, frames as f64, DIFFERED.load(Ordering::Relaxed)));
}

/// The line's text: per frame.
fn text(mode: u64, c: &[u64; COUNTS_N], frames: f64, differed: u64) -> String {
    let n = |v: u64| v as f64 / frames;
    let each = |ns: u64, of: u64| if of == 0 { 0.0 } else { ns as f64 / of as f64 };
    let look_ns = each(c[C_LOOK_NS], c[C_LOOKS]);
    let hit_ns = each(c[C_HIT_NS], c[C_HITS_TIMED]);
    // What the stamps' answers saved (on), or would have (verify): each at this window's mean
    // full look less a stamp's answer. All threads' time, not the frame's.
    let spared = if mode == VERIFY { c[C_AGREED] + c[C_KEPT_NOTE] } else { c[C_HITS] };
    let saved_ms = spared as f64 * (look_ns - hit_ns).max(0.0) / 1e6 / frames;
    format!(
        "look stamps (DILIH_LOOK_GEN={}), per frame over 5 s: {:.0} looks {} by their stamp, {:.0} made in full ({:.0} of them found nothing new, {:.2} us \
         each; a stamp's answer {:.2} us), {:.0} stamps written; about {:.2} ms of all threads' time {} (estimate: those answers at the full look's mean \
         less a stamp's); compared with the full look {:.0}: agreed {:.0}, the look lacked a note the stamp kept {:.0}, changed between the two {:.0}, \
         differed {:.0} ({} since the start; MUST BE 0)",
        if mode == VERIFY { "verify" } else { "1" },
        n(spared),
        if mode == VERIFY { "would have been answered" } else { "answered" },
        n(c[C_LOOKS]),
        n(c[C_LOOKS_CLEAN]),
        look_ns / 1e3,
        hit_ns / 1e3,
        n(c[C_STAMPED]),
        saved_ms,
        if mode == VERIFY { "would be saved" } else { "saved" },
        n(c[C_COMPARED]),
        n(c[C_AGREED]),
        n(c[C_KEPT_NOTE]),
        n(c[C_MEANWHILE]),
        n(c[C_DIFFER]),
        differed,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_reads_0_1_and_verify() {
        assert_eq!(read(None), ON);
        assert_eq!(read(Some("0")), OFF);
        assert_eq!(read(Some(" 1 ")), ON);
        assert_eq!(read(Some("verify")), VERIFY);
        assert_eq!(read(Some("yes")), OFF);
    }

    #[test]
    fn a_stamp_answers_for_ranges_inside_it() {
        let s = Stamps::default();
        assert_eq!(s.over(0x1000, 0x2000).count(), 0);
        s.remember(0x1000, 0x9000, 7, 3);
        assert_eq!(s.over(0x1000, 0x9000).collect::<Vec<_>>(), [(7, 3)]);
        assert_eq!(s.over(0x2000, 0x3000).collect::<Vec<_>>(), [(7, 3)]);
        assert_eq!(s.over(0x0800, 0x2000).count(), 0);
        assert_eq!(s.over(0x8000, 0x9001).count(), 0);
        // The same range again: its slot, with the new number.
        s.remember(0x1000, 0x9000, 9, 4);
        assert_eq!(s.over(0x2000, 0x3000).collect::<Vec<_>>(), [(9, 4)]);
    }

    #[test]
    fn two_ranges_are_kept_and_a_wider_one_takes_the_place_of_those_inside_it() {
        let s = Stamps::default();
        s.remember(0x1000, 0x2000, 1, 0);
        s.remember(0x8000, 0x9000, 2, 0);
        assert_eq!(s.over(0x1000, 0x2000).collect::<Vec<_>>(), [(1, 0)]);
        assert_eq!(s.over(0x8000, 0x9000).collect::<Vec<_>>(), [(2, 0)]);
        // Wider than the first: in its place; the second stays.
        s.remember(0x0000, 0x4000, 3, 0);
        assert_eq!(s.over(0x1000, 0x2000).collect::<Vec<_>>(), [(3, 0)]);
        assert_eq!(s.over(0x8000, 0x9000).collect::<Vec<_>>(), [(2, 0)]);
        // A part of the wide one, found clean again later (the wide stamp had failed for it):
        // the wide one stays for its other parts, the part goes where the other range was.
        s.remember(0x1000, 0x2000, 5, 0);
        let mut both: Vec<_> = s.over(0x1000, 0x2000).collect();
        both.sort_unstable();
        assert_eq!(both, [(3, 0), (5, 0)]);
        assert_eq!(s.over(0x3000, 0x4000).collect::<Vec<_>>(), [(3, 0)]);
    }

    #[test]
    fn a_writer_in_the_slot_makes_it_say_nothing() {
        let s = Stamps::default();
        s.remember(0x1000, 0x2000, 1, 0);
        // A writer went in and has not come out.
        let slot = &s.0[0];
        let seq = slot.seq.load(Ordering::Relaxed);
        slot.seq.store(seq + 1, Ordering::Relaxed);
        assert_eq!(s.over(0x1000, 0x2000).count(), 0);
        // A second writer leaves it.
        slot.set(0x1000, 0x2000, 9, 0);
        slot.seq.store(seq + 2, Ordering::Relaxed);
        assert_eq!(s.over(0x1000, 0x2000).collect::<Vec<_>>(), [(1, 0)]);
    }

    #[test]
    fn every_64th_answer_of_a_thread_is_compared() {
        std::thread::spawn(|| {
            let checked = (0..640).filter(|_| hit()).count();
            assert_eq!(checked, 10);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_comparison_is_told_by_what_the_look_lacked() {
        assert_eq!(compare(true, true, || unreachable!()), Compared::Agreed);
        assert_eq!(compare(false, true, || unreachable!()), Compared::KeptNote);
        assert_eq!(compare(false, false, || false), Compared::Meanwhile);
        let before = differences();
        assert_eq!(compare(false, false, || true), Compared::Differ);
        assert_eq!(differences(), before + 1);
        DIFFERED.fetch_sub(1, Ordering::Relaxed);
    }

    #[test]
    fn the_line_says_what_was_answered_and_what_differed() {
        let mut c = [0u64; COUNTS_N];
        c[C_HITS] = 128_000;
        c[C_LOOKS] = 32_000;
        c[C_LOOKS_CLEAN] = 12_000;
        c[C_LOOK_NS] = 32_000 * 800;
        c[C_HIT_NS] = 2_000 * 100;
        c[C_HITS_TIMED] = 2_000;
        c[C_STAMPED] = 12_000;
        c[C_COMPARED] = 2_000;
        c[C_AGREED] = 1_990;
        c[C_KEPT_NOTE] = 8;
        c[C_MEANWHILE] = 2;
        let line = text(ON, &c, 10.0, 0);
        assert!(line.contains("(DILIH_LOOK_GEN=1), per frame over 5 s: 12800 looks answered by their stamp, 3200 made in full (1200 of them found nothing new, 0.80 us each; a stamp's answer 0.10 us), 1200 stamps written"), "{line}");
        assert!(line.contains("about 8.96 ms of all threads' time saved"), "{line}");
        assert!(line.contains("compared with the full look 200: agreed 199, the look lacked a note the stamp kept 1, changed between the two 0, differed 0 (0 since the start; MUST BE 0)"), "{line}");
        // Verify: what would have been answered is what the comparisons agreed on.
        c[C_HITS] = 0;
        c[C_COMPARED] = 128_000;
        c[C_AGREED] = 127_000;
        c[C_KEPT_NOTE] = 1_000;
        c[C_MEANWHILE] = 0;
        c[C_DIFFER] = 3;
        let line = text(VERIFY, &c, 10.0, 3);
        assert!(line.contains("(DILIH_LOOK_GEN=verify), per frame over 5 s: 12800 looks would have been answered by their stamp"), "{line}");
        assert!(line.contains("would be saved"), "{line}");
        assert!(line.contains("differed 0 (3 since the start; MUST BE 0)"), "{line}");
    }
}
