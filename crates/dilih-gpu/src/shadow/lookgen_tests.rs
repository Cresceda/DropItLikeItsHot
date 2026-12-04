//! (`DILIH_LOOK_GEN`) A copy's stamps against its looks, on real write-watched memory.

use super::{PAGE, Shadow};
use crate::lookgen::{Compared, compare, differences};
use std::sync::Arc;
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

const PAGES: usize = 4;
const LEN: usize = PAGES * PAGE;
const MEM_WRITE_WATCH: u32 = 0x20_0000;

/// The switch for one test; off again after.
struct Mode;
impl Mode {
    fn set(text: Option<&str>) -> Mode {
        crate::live::set_for_test("DILIH_LOOK_GEN", text);
        Mode
    }
}
impl Drop for Mode {
    fn drop(&mut self) {
        crate::live::set_for_test("DILIH_LOOK_GEN", None);
    }
}

/// Fresh write-watched title memory, all 1, and a copy of it never taken (neither is given back).
fn copy() -> (Arc<Shadow>, usize) {
    // SAFETY: plain allocations.
    let (region, data) = unsafe {
        (
            VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) as usize,
            VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast::<u8>(),
        )
    };
    assert!(region != 0 && !data.is_null());
    // SAFETY: the test's own memory.
    unsafe { std::ptr::write_bytes(region as *mut u8, 1, LEN) };
    (Shadow::unbacked(region as u64, data, LEN as u64, false), region)
}

fn update(copy: &Shadow, (from, to): (usize, usize)) -> usize {
    copy.update(from, to - from)
}

/// Under a standing asking of the whole region (the submission's), as the submit thread looks.
fn asked<T>(region: usize, f: impl FnOnce() -> T) -> T {
    crate::watch::ask_once(&[(region, region + LEN)]);
    let got = f();
    crate::watch::ask_once_end();
    got
}

fn clean(copy: &Shadow, region: usize, (from, to): (usize, usize)) -> bool {
    asked(region, || copy.nothing_new(from, to - from))
}

fn stamped(copy: &Shadow, region: usize, (from, to): (usize, usize)) -> bool {
    asked(region, || copy.stamp_clean(from, to).is_some())
}

fn write(at: usize, value: u8) {
    // SAFETY: the test's own memory.
    unsafe { (at as *mut u8).write_volatile(value) };
}

/// Off: no stamp is written or asked.
#[test]
fn off_nothing_is_stamped() {
    let _mode = Mode::set(Some("0"));
    let (copy, region) = copy();
    let all = (region, region + LEN);
    update(&copy, all);
    assert!(clean(&copy, region, all));
    assert!(clean(&copy, region, all));
    assert!(!stamped(&copy, region, all));
}

/// A look that found the range clean stamps it; the stamp answers until a write is found in
/// one of its blocks, and again once a look has found it clean after the refresh.
#[test]
fn a_clean_copy_is_answered_by_its_stamp_until_a_write() {
    let _mode = Mode::set(Some("1"));
    let (copy, region) = copy();
    let all = (region, region + LEN);
    update(&copy, all);
    assert!(!stamped(&copy, region, all), "no look yet");
    assert!(clean(&copy, region, all));
    assert!(stamped(&copy, region, all));
    assert!(clean(&copy, region, all));
    // A part of it too.
    let part = (region + 100, region + PAGE + 7);
    assert!(stamped(&copy, region, part));
    assert!(clean(&copy, region, part));
    // The title writes a byte: the next asking notes its block.
    write(region + PAGE + 3, 9);
    assert!(!stamped(&copy, region, all));
    assert!(!clean(&copy, region, all));
    assert!(!clean(&copy, region, part), "the write is in the part's second block");
    // Another part, in blocks nothing was written in: its stamp (the wide one) still answers.
    let quiet = (region + 2 * PAGE + 5, region + LEN);
    assert!(stamped(&copy, region, quiet));
    assert!(clean(&copy, region, quiet));
    // Refreshed and found clean by a look: stamped again.
    assert!(asked(region, || update(&copy, all)) > 0);
    assert!(clean(&copy, region, all));
    assert!(stamped(&copy, region, all));
}

/// With no asking standing (and no bits) nothing is known: the stamp does not answer, as the look.
#[test]
fn a_stamp_answers_only_under_an_asking() {
    let _mode = Mode::set(Some("1"));
    let (copy, region) = copy();
    let all = (region, region + LEN);
    update(&copy, all);
    assert!(clean(&copy, region, all));
    assert!(copy.stamp_clean(all.0, all.1).is_none());
    assert!(!copy.nothing_new(all.0, LEN));
    // An asking of other pages only does not cover it either.
    crate::watch::ask_once(&[(region, region + PAGE)]);
    assert!(copy.stamp_clean(all.0, all.1).is_none());
    assert!(copy.stamp_clean(region, region + PAGE).is_some());
    crate::watch::ask_once_end();
}

/// Shaders given a range of the copy: nothing over it is known clean, stamp or look.
#[test]
fn shaders_writing_end_what_a_stamp_says() {
    let _mode = Mode::set(Some("1"));
    let (copy, region) = copy();
    let all = (region, region + LEN);
    update(&copy, all);
    assert!(clean(&copy, region, all));
    assert!(stamped(&copy, region, all));
    copy.writing(region + PAGE, 64);
    assert!(!stamped(&copy, region, all));
    assert!(!clean(&copy, region, all));
    // Beside what they write: still answered.
    assert!(stamped(&copy, region, (region + 2 * PAGE, region + LEN)));
}

/// The one case where stamp and look part: the copy's two notes of ranges taken whole now hold
/// other ranges. The look says "ask" for want of the note; the stamp kept it and says clean
/// (the bytes are as current as when it was stamped). `verify` counts that apart, not as a
/// difference, and answers as the look.
#[test]
fn a_stamp_keeps_the_note_the_look_lost() {
    for mode in ["1", "verify"] {
        let _mode = Mode::set(Some(mode));
        let (copy, region) = copy();
        // In parts of pages, none holding another, each longer than the one before.
        let a = (region + 100, region + 5000);
        let b = (region + PAGE + 100, region + 2 * PAGE + 200);
        let c = (region + 2 * PAGE + 300, region + 4 * PAGE - 10);
        update(&copy, a);
        assert!(clean(&copy, region, a));
        update(&copy, b);
        update(&copy, c);
        let before = differences();
        let (stamp, look) = asked(region, || (copy.stamp_clean(a.0, a.1), copy.look(a.0, a.1, None).0));
        assert!(stamp.is_some() && !look, "the stamp kept what the look lost");
        // The look with the stamp's note agrees.
        let (same, _, with_note) = asked(region, || copy.look(a.0, a.1, stamp));
        assert!(!same && with_note);
        assert_eq!(clean(&copy, region, a), mode == "1");
        assert_eq!(differences(), before);
    }
}

/// Random writes, refreshes and looks: wherever a stamp says clean, the look says so too, or
/// says so with the stamp's note; never a difference. And `verify` answers as the switch off.
#[test]
fn stamps_never_say_clean_where_the_look_with_their_note_does_not() {
    struct Rng(u64);
    impl Rng {
        fn next(&mut self, below: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % below as u64) as usize
        }
    }
    let _mode = Mode::set(Some("verify"));
    let (copy, region) = copy();
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let before = differences();
    let (mut said, mut kept) = (0, 0);
    update(&copy, (region, region + LEN));
    for _ in 0..3000 {
        let from = region + rng.next(LEN - 1);
        let to = (from + 1 + rng.next(2 * PAGE)).min(region + LEN);
        match rng.next(30) {
            0 => write(from, rng.next(250) as u8),
            1..=5 => {
                asked(region, || update(&copy, (from, to)));
            }
            _ => asked(region, || {
                let stamp = copy.stamp_clean(from, to);
                let (same, _, with_note) = copy.look(from, to, stamp);
                if stamp.is_some() {
                    said += 1;
                    kept += usize::from(!same);
                    assert_ne!(compare(same, with_note, || copy.stamp_clean(from, to).is_some()), Compared::Differ, "[{from:#x}, {to:#x})");
                    assert!(same || with_note);
                }
                // The switch's own path: verify answers as the look.
                assert_eq!(copy.nothing_new(from, to - from), same);
            }),
        }
    }
    assert!(said > 100, "the stamps answered {said} of the looks");
    assert_eq!(differences(), before, "{kept} kept-note cases");
    // What the copy holds is title memory's wherever a stamp says clean now.
    asked(region, || {
        for page in 0..PAGES {
            let (from, to) = (region + page * PAGE, region + (page + 1) * PAGE);
            if copy.stamp_clean(from, to).is_some() {
                // SAFETY: the test's own memory and the copy's.
                let (title, held) = unsafe { (std::slice::from_raw_parts(from as *const u8, PAGE), std::slice::from_raw_parts(copy.data.add(from - region), PAGE)) };
                assert!(title == held, "page {page}");
            }
        }
    });
}
