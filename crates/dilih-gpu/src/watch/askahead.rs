//! (`DILIH_ASK_AHEAD`, the journal's side) A submission's write-watch asking made while the
//! submission before it is still being prepared, kept aside, and taken up as that submission's
//! one asking when it begins (`crate::host::askahead` finds the submission and runs the asking
//! on a thread of its own).
//!
//! **What the asking is.** As [`super::ask_ahead`] and [`super::ask_rest`] together: the
//! kernel is asked about the ranges (runs of close ones in one call, a range alone on its own),
//! with them held in [`super::ASKING`] until what it found is in the journal under one number.
//! Unlike them it does not touch the standing asking ([`super::Journal::kept`], `ahead`): that
//! one is the submission's being prepared now, and stays its own. The ranges asked and the
//! number are kept here, in an [`Early`].
//!
//! **What is kept beside it.** From the asking's start until it is taken up or let go, every
//! range of title memory we write ourselves (copy-backs and landings, [`super::writing`]; our
//! copies into title memory, [`super::wrote`]) is noted here: at the taking up, those pages are
//! noted in the journal as written then, so every copy takes them again. And a write of ours
//! whose place is not known (a step of ours run on the CPU, [`forget`]) makes the kept asking
//! worthless: it is let go, and the submission asks as before.
//!
//! **Taking it up ([`adopt`]).** The journal's standing asking becomes this one: its ranges,
//! under its number (the asking's, earlier than now). Then what of the submission's ranges it
//! does not hold is asked, as [`super::ask_more`] does after `DILIH_ASK_FIRST`'s asking.
//!
//! **Why that is right** (also `crate::host::askahead`):
//! 1. Every page the asking found written is in the journal under its number before anything
//!    is answered from it, as with any asking; pages other threads found written since are in
//!    the journal under higher numbers. An answer from the journal names both: a copy takes
//!    every page noted above the number it took the page at.
//! 2. The submission's lists were in the line, given by the title, before the asking began
//!    (the host takes up an asking only for lists it was made for). What they read the title
//!    wrote before it gave them: before the asking. A title write after that is not ordered
//!    before the console's GPU reading them either (it may run them as soon as they are given);
//!    it is found by the next submission's asking, as a write during a submission's preparing
//!    is today (`DILIH_ASK_ONCE`).
//! 3. Writes of ours meanwhile are noted when it is taken up (above), or, unknown, let it go.
//!    Flights waited for or settled by the submission before its asking let it go (the host),
//!    as `DILIH_ASK_FIRST` asks again whole then.
//! 4. The submission's ranges it does not hold are asked now, as before.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use super::{AHEAD_MAX, Asking, PAGE, WHOLE};

/// An asking made ahead: its number and the page ranges it holds. Let go when dropped, unless
/// taken up.
pub(crate) struct Early {
    number: u64,
    held: Vec<(usize, usize)>,
    /// The runs of ranges it asked about (a kernel asking each, or more where one could not
    /// hold a run), and the pages they found written (for the counts).
    pub(crate) calls: u64,
    pub(crate) found: u64,
    live: bool,
}

impl Early {
    /// The 64 KiB pages it holds.
    pub(crate) fn pages(&self) -> u64 {
        self.held.iter().map(|&(a, b)| (b - a) as u64).sum()
    }
}

impl Drop for Early {
    fn drop(&mut self) {
        if self.live {
            stop();
        }
    }
}

/// Whether askings may be made ahead: with the submission's one asking (`DILIH_ASK_ONCE`, on)
/// and without `DILIH_ASK_QUIET`, whose askings are made otherwise.
pub(crate) fn usable() -> bool {
    super::once() && super::quiet_frames() == 0
}

/// Our writes into title memory since an asking ahead began (`None`: none is kept).
static OURS: Mutex<Option<Vec<(usize, usize)>>> = Mutex::new(None);
/// Whether one is kept (read without the lock on every write of ours).
static KEEPING: AtomicBool = AtomicBool::new(false);
/// A write of ours of unknown place since it began.
static FORGOT: AtomicBool = AtomicBool::new(false);

fn begin() {
    *OURS.lock().unwrap_or_else(|e| e.into_inner()) = Some(Vec::new());
    FORGOT.store(false, Relaxed);
    KEEPING.store(true, Relaxed);
}

/// Stops keeping: what was noted, and whether a write of unknown place came.
fn stop() -> (Vec<(usize, usize)>, bool) {
    let mut ours = OURS.lock().unwrap_or_else(|e| e.into_inner());
    KEEPING.store(false, Relaxed);
    let noted = ours.take().unwrap_or_default();
    (noted, FORGOT.swap(false, Relaxed))
}

/// We write (or wrote) title memory `[at, at + len)`.
pub(super) fn ours(at: usize, len: usize) {
    if !KEEPING.load(Relaxed) || len == 0 {
        return;
    }
    if let Some(v) = OURS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        // Bounded: past this many, everything is let go (a load's burst of landings).
        if v.len() < 1 << 16 {
            v.push((at, len));
        } else {
            FORGOT.store(true, Relaxed);
        }
    }
}

/// A write of ours whose place is not known: the asking kept ahead is let go.
pub(crate) fn forget() {
    if KEEPING.load(Relaxed) {
        FORGOT.store(true, Relaxed);
    }
}

/// Asks the kernel about `ranges` (byte ranges of title memory) now, for a submission to come.
pub(crate) fn ask(ranges: &[(usize, usize)]) -> Early {
    begin();
    // (Plan step 1, `DILIH_ASK_CUT`) What the rules answer without the kernel is left out.
    let cut = crate::askcut::apply(ranges);
    let ranges = cut.as_deref().unwrap_or(ranges);
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        // Not view memory known by its bits: the kernel would refuse it.
        .filter(|r| r.0 < r.1 && !super::published(r.0, r.1))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect();
    pieces.sort_unstable();
    let groups = super::holdruns::groups(&pieces, super::join_gap(), AHEAD_MAX);
    let (mut held, mut written): (Vec<(usize, usize)>, Vec<(usize, u16)>) = (Vec::new(), Vec::new());
    let calls = groups.len() as u64;
    let number = {
        // Held until the answer is in the journal: no other thread asks about any of it between.
        let _held = Asking::hold_many(super::holdruns::asked_extents(&groups, true));
        for (i, k, first, last) in groups {
            let before = held.len();
            if k > i + 1 {
                super::ask_run(&pieces[i..k], &mut held, &mut written);
            }
            // A range alone, or one a joined asking could not hold (two reservations): on its own.
            let lone = [(first, last)];
            let those: &[(usize, usize)] = if k > i + 1 { &pieces[i..k] } else { &lone };
            for &(f, l) in those {
                if !held[before..].iter().any(|&(a, b)| a <= f && l <= b)
                    && let Some(pages) = super::kernel_written(f, l)
                {
                    written.extend(pages);
                    held.push((f, l));
                }
            }
        }
        super::note_hot(&written);
        let mut j = super::journal_mut();
        let now = super::next_asking();
        for &(page, parts) in &written {
            j.note(page, parts, now);
        }
        now
    };
    Early { number, held, calls, found: written.len() as u64, live: true }
}

/// Takes up `early` as the submission's one asking, and asks about what of `ranges` it does not
/// hold. `false` (nothing changed) if a write of ours of unknown place came since it began: the
/// caller asks as before.
pub(crate) fn adopt(mut early: Early, ranges: &[(usize, usize)]) -> bool {
    early.live = false;
    let (noted, forgot) = stop();
    if forgot {
        return false;
    }
    {
        // No asking between: what is set here is the journal's as one change.
        let _all = Asking::hold_all();
        let elsewhere: Vec<usize> = noted.iter().flat_map(|&(at, len)| super::elsewhere(at, len)).flat_map(|(_, o)| o).collect();
        let mut j = super::journal_mut();
        // The submission before's asking ended at its end; whatever stands is let go.
        j.kept = false;
        j.ahead.clear();
        if !noted.is_empty() {
            let now = super::next_asking();
            for &(at, len) in &noted {
                for page in at / PAGE..at.saturating_add(len).div_ceil(PAGE) {
                    j.note(page, WHOLE, now);
                }
            }
            for other in elsewhere {
                j.note(other / PAGE, WHOLE, now);
            }
        }
        j.ahead_asked = early.number;
        let held = std::mem::take(&mut early.held);
        j.kept = !held.is_empty();
        j.ahead.set(held);
    }
    // What it does not hold (the list of steps done on the card, refreshes added at the
    // submission, ranges that lay alone and failed), asked now.
    super::ask_more(ranges);
    true
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
    const MEM_WRITE_WATCH: u32 = 0x20_0000;

    /// These tests change the journal's standing asking, which other tests of the module read:
    /// one at a time (the crate's gpu tests run with `--test-threads=1` too).
    static SERIAL: Mutex<()> = Mutex::new(());

    struct Region(usize);

    impl Region {
        fn new(pages: usize) -> Region {
            // SAFETY: a fresh write-watched allocation, freed on drop.
            let p = unsafe { VirtualAlloc(std::ptr::null(), pages * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
            assert_ne!(p, 0);
            Region(p)
        }

        fn write(&self, page: usize) {
            // SAFETY: committed pages of ours.
            unsafe { ((self.0 + page * PAGE + 16) as *mut u8).write_volatile(7) };
        }

        fn at(&self, page: usize) -> usize {
            self.0 + page * PAGE
        }
    }

    impl Drop for Region {
        fn drop(&mut self) {
            // SAFETY: our allocation.
            unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
        }
    }

    /// The pages of `[start, end)` an answer names as written after `taken`.
    fn written_after(start: usize, end: usize, taken: u64) -> Vec<usize> {
        let (_, pages) = writes(start, end, false).expect("watched");
        pages.into_iter().filter(|p| p.1 > taken).map(|p| p.0).collect()
    }

    fn clean_slate() {
        ask_once_end();
        let _ = stop();
    }

    #[test]
    fn an_asking_ahead_leaves_the_standing_one_alone_and_stands_once_taken_up() {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        clean_slate();
        let (a, b) = (Region::new(4), Region::new(4));
        // The submission being prepared asks about A: its asking stands.
        ask_once(&[(a.at(0), a.at(4))]);
        assert!(journal().kept);
        let standing = journal().ahead_asked;
        // Written, then asked ahead for the next submission (B).
        b.write(1);
        let early = ask(&[(b.at(0), b.at(2)), (b.at(3), b.at(4))]);
        assert!(early.calls >= 1);
        assert_eq!(early.found, 1);
        // A's asking still stands, under its number, and still holds A (not B).
        {
            let j = journal();
            assert!(j.kept);
            assert_eq!(j.ahead_asked, standing);
            assert!(j.ahead.holds(a.at(0) / PAGE, a.at(4) / PAGE));
            assert!(!j.ahead.holds(b.at(0) / PAGE, b.at(1) / PAGE));
        }
        // The first submission ends; the next takes the asking up.
        ask_once_end();
        let number = early.number;
        assert!(adopt(early, &[(b.at(0), b.at(2)), (b.at(3), b.at(4))]));
        let j = journal();
        assert!(j.kept);
        assert!(j.ahead.holds(b.at(0) / PAGE, b.at(2) / PAGE));
        assert!(j.ahead.holds(b.at(3) / PAGE, b.at(4) / PAGE));
        drop(j);
        // Answers for B come from the journal: the page written before the asking is named.
        let (n, pages) = asked(b.at(0), b.at(2)).expect("held");
        assert!(n >= number);
        assert!(pages.iter().any(|&(p, w)| p == b.at(1) / PAGE && w == number), "{pages:?}");
        ask_once_end();
    }

    #[test]
    fn our_writes_meanwhile_are_noted_when_it_is_taken_up() {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        clean_slate();
        let b = Region::new(4);
        let early = ask(&[(b.at(0), b.at(4))]);
        let number = early.number;
        // A landing of ours into B after the asking: the kernel would see it, the kept asking does not.
        writing(b.at(2) + 100, 8);
        b.write(2);
        assert!(adopt(early, &[(b.at(0), b.at(4))]));
        // Answered from the journal: page 2 noted above the asking's number, so it is taken again.
        assert_eq!(written_after(b.at(0), b.at(4), number), [b.at(2) / PAGE]);
        ask_once_end();
    }

    #[test]
    fn a_write_of_unknown_place_lets_it_go() {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        clean_slate();
        let b = Region::new(2);
        let early = ask(&[(b.at(0), b.at(2))]);
        forget();
        assert!(!adopt(early, &[(b.at(0), b.at(2))]));
        // Nothing stands: the caller asks as before.
        assert!(!journal().kept);
        // And keeping stopped: a later forget is no one's.
        assert!(!KEEPING.load(Relaxed));
    }

    #[test]
    fn let_go_unused_it_stops_keeping_and_changes_nothing() {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        clean_slate();
        let (a, b) = (Region::new(2), Region::new(2));
        ask_once(&[(a.at(0), a.at(2))]);
        let standing = journal().ahead_asked;
        let early = ask(&[(b.at(0), b.at(2))]);
        assert!(KEEPING.load(Relaxed));
        drop(early);
        assert!(!KEEPING.load(Relaxed));
        let j = journal();
        assert!(j.kept && j.ahead_asked == standing);
        assert!(!j.ahead.holds(b.at(0) / PAGE, b.at(1) / PAGE));
        drop(j);
        ask_once_end();
    }

    #[test]
    fn a_title_write_after_it_is_found_by_the_next_asking() {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        clean_slate();
        let b = Region::new(2);
        let early = ask(&[(b.at(0), b.at(2))]);
        let number = early.number;
        // The title writes after the asking (after it gave the lists: not ordered before them).
        b.write(0);
        assert!(adopt(early, &[(b.at(0), b.at(2))]));
        // The taken-up asking answers as of its number: page 0 not named after it.
        assert!(written_after(b.at(0), b.at(2), number).is_empty());
        ask_once_end();
        // The next submission's own asking finds it.
        ask_once(&[(b.at(0), b.at(2))]);
        assert_eq!(written_after(b.at(0), b.at(2), number), [b.at(0) / PAGE]);
        ask_once_end();
    }

    #[test]
    fn many_ranges_far_apart_are_held_each() {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        clean_slate();
        let regions: Vec<Region> = (0..5).map(|_| Region::new(1)).collect();
        let ranges: Vec<(usize, usize)> = regions.iter().map(|r| (r.at(0), r.at(1))).collect();
        regions[3].write(0);
        let early = ask(&ranges);
        assert_eq!(early.found, 1);
        assert_eq!(early.pages(), 5);
        let number = early.number;
        assert!(adopt(early, &ranges));
        for r in &regions {
            assert!(journal().ahead.holds(r.at(0) / PAGE, r.at(1) / PAGE));
        }
        let (_, pages) = asked(regions[3].at(0), regions[3].at(1)).expect("held");
        assert_eq!(pages.iter().filter(|p| p.1 == number).count(), 1);
        ask_once_end();
    }
}
