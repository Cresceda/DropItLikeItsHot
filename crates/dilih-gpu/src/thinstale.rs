//! A pass upload's own copy, after the upload gate's copy of it
//! (`crate::thinorder`, with thin lists): counted, and with
//! `DILIH_THIN_UPLOAD_EXACT` (off; `1`, `2`) made to carry what the memory
//! holds when its own list is submitted.
//!
//! The texture pass records an upload in its own list and hands it to the
//! gate; the next submission fills the staging buffer and copies it ahead of
//! its lists (`HostList::claim_uploads`). The pass's own list is submitted
//! later, by up to a frame of submissions (run AO30: 29 to 39 in the line of
//! about 42 a frame), and its copy still runs: 133,686 of 148,638 uploads in
//! that run were copied a second time in a later submission.
//!
//! That second copy is of the bytes the gate read. A staging buffer made for
//! one upload of a texture picked by index is read once
//! (`crate::texture::Staging::refresh_timed`, `DILIH_TEXTURE_ONCE`), so the
//! check at the own list's submission reads nothing. Before the gate the
//! buffer was read at that submission: reading and copying were one moment.
//! Now whatever uploads the same texture between the two copies is undone by
//! the second:
//!
//! - a bake's flush uploads at once every slot whose upload sits in a list
//!   not yet run (`State::flush_for_bake`), outside the line's order; the
//!   own copy then puts the gate's older bytes back, ahead of the bake's
//!   draw if its list comes first;
//! - a draw that reads the texture through a table uploads from a buffer of
//!   its own, which then says "uploaded, clean", and the pass leaves the
//!   texture to it: the older bytes stay until the memory is written again.
//!
//! And the gate reads earlier than the own list did: what the title (or a
//! step of ours) writes into the texture's memory between the two moments
//! was in the upload before the gate and is in neither copy now.
//!
//! Inferred from the code, not seen in a log: the line had no count that
//! could show it. Here are the counts ([`decide`]; with the gate on,
//! whatever the switch says), on `crate::thinorder`'s five-second line:
//!
//! - own copies that ran after the gate's copy of an earlier submission;
//! - of those looked at (with the switch off one in [`ONE_IN`]: a reading of
//!   the memory each), the ones that found other bytes in the memory than
//!   the gate had copied: read too early by the gate;
//! - those that came after a newer upload of their texture: one read later
//!   than the gate's copy had landed in the host copy
//!   (`HostTexture::newest`, [`next_read`]); and of them the ones that
//!   carried older bytes than the memory held by then (each looked at,
//!   [`LOOKS`] a line at most): with the switch off each of these put older
//!   bytes over a newer upload;
//! - copies, of any list, of a staging buffer that was never filled (every
//!   reading of its texture found nothing but zeros, or nothing): they put
//!   in the host copy what the buffer's memory held before.
//!
//! `DILIH_THIN_UPLOAD_EXACT=1`: each buffer the gate claims is marked
//! (`Staging::read_again`), and the check at its own list's submission reads
//! the memory again: the own copy carries what the memory holds then, as it
//! did before the gate. The line counts those read again and those that held
//! other bytes than the gate copied. One more reading and digest of every
//! claimed upload.
//!
//! `DILIH_THIN_UPLOAD_EXACT=2`: as 1, and an own copy whose buffer was read
//! again and holds the bytes the gate copied is left out (its predicate slot
//! is set, as `crate::thinonce` does within one submission): nothing lands
//! late that the card does not hold already. Only where no other copy landed
//! in the host copy since the gate's (`HostTexture::landed`: an earlier
//! upload's own copy in between would stay otherwise), and not one behind an
//! aliasing barrier (a host copy's first upload out of a block of the pool),
//! which stays as `crate::thinonce` leaves it.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// `DILIH_THIN_UPLOAD_EXACT`: 0 (unset or anything else) off, 1 own copies
/// read again, 2 and left out when the gate's copy holds the bytes.
fn parse_mode(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("1") => 1,
        Some("2") => 2,
        _ => 0,
    }
}

fn mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| parse_mode(std::env::var("DILIH_THIN_UPLOAD_EXACT").ok().as_deref()))
}

/// Whether the own copies are counted: with the upload gate on.
pub(crate) fn counts() -> bool {
    crate::thinorder::uploads_on()
}

/// Whether a buffer the gate claims is read again at its own list's
/// submission (`DILIH_THIN_UPLOAD_EXACT` 1 or 2, with the gate on).
pub(crate) fn rereads() -> bool {
    mode() != 0 && counts()
}

/// A number for a reading of a texture's memory into a staging buffer (or
/// against it), in the order of the readings; never 0.
pub(crate) fn next_read() -> u64 {
    static READS: AtomicU64 = AtomicU64::new(0);
    READS.fetch_add(1, Relaxed) + 1
}

/// What the gate's copy of a staging buffer took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ahead {
    /// The submission whose prelude copied it.
    pub submission: u64,
    /// The buffer then: its last reading ([`next_read`]) and its fills.
    pub read: u64,
    pub fills: u64,
    /// The host copy's count of copies landed, this one among them
    /// (`HostTexture::landed`).
    pub landed: u64,
}

/// An own copy at its list's submission, once the submission's refreshes
/// are done.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OwnCopy {
    /// The gate's copy of the same buffer, by an earlier submission.
    pub ahead: Ahead,
    /// The buffer now: its last reading and its fills.
    pub read: u64,
    pub fills: u64,
    /// The newest reading landed in the host copy before this copy.
    pub newest: u64,
    /// Left out already: the host wrote the texture.
    pub left_out: bool,
    /// An aliasing barrier goes before it.
    pub aliased: bool,
    /// Nothing landed in the host copy since the gate's copy of this buffer.
    pub quiet: bool,
}

/// What [`decide`] found of an own copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Found {
    /// It runs (it was not left out before).
    pub runs: bool,
    /// An upload read later than the gate's copy landed in the host copy
    /// before it.
    pub after_newer: bool,
    /// Whether the memory holds other bytes now than the gate copied
    /// (`None`: not looked at): the gate read them too early, and with the
    /// switch off this copy carries the older ones too.
    pub moved: Option<bool>,
    /// Its buffer was read again since the gate's copy; it holds other bytes
    /// than the gate copied.
    pub reread: bool,
    pub changed: bool,
    /// It is to be left out: the gate's copy holds its bytes.
    pub leave_out: bool,
}

/// What an own copy is against the gate's copy of its buffer, and with
/// `mode` 2 whether it is left out: read again since, the same bytes, nothing
/// landed in the host copy between the two (the gate's copy is what it holds),
/// and no aliasing barrier before it. `memory_differs`: whether the memory holds
/// other bytes now than the buffer does (a reading of the memory; `None`:
/// not looked at), asked of one that was not read again, and told whether it
/// came after a newer upload.
pub(crate) fn decide(own: &OwnCopy, mode: u8, memory_differs: impl FnOnce(bool) -> Option<bool>) -> Found {
    if own.left_out {
        return Found::default();
    }
    let after_newer = own.newest > own.ahead.read;
    let reread = own.read > own.ahead.read;
    let changed = own.fills != own.ahead.fills;
    // Read again: the memory had moved if that reading found other bytes.
    let moved = if reread { Some(changed) } else { memory_differs(after_newer) };
    let leave_out = mode == 2 && reread && !changed && own.quiet && !own.aliased;
    Found { runs: true, after_newer, moved, reread, changed, leave_out }
}

/// Readings of the memory a line's time at most for own copies that came
/// after a newer upload ([`decide`]'s `memory_differs`); the rest of those
/// are counted as not looked at.
const LOOKS: u64 = 64;

/// Of the other own copies not read again, one in this many is looked at.
const ONE_IN: u64 = 16;

/// Whether an own copy that was not read again is looked at: one after a
/// newer upload while the line's `looked` readings are under [`LOOKS`], of
/// the others the `nth` when it is a multiple of [`ONE_IN`].
fn looks(after_newer: bool, looked: u64, nth: u64) -> bool {
    if after_newer { looked < LOOKS } else { nth.is_multiple_of(ONE_IN) }
}

/// Since the last line: own copies that ran after the gate's copy of an
/// earlier submission; those looked at, and of them those that found other
/// bytes in the memory than the gate copied; those after a newer upload, of
/// them those with older bytes than the memory held, those not looked at;
/// read again, not read again though asked; left out; and copies, of any
/// list, of a buffer never filled.
static STATS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
/// Readings made for [`LOOKS`] since the last line, and own copies not read
/// again so far ([`ONE_IN`]).
static LOOKED: AtomicU64 = AtomicU64::new(0);
static SEEN: AtomicU64 = AtomicU64::new(0);

fn count(found: Found, asked: bool) {
    let add = |i: usize, yes: bool| {
        if yes {
            STATS[i].fetch_add(1, Relaxed);
        }
    };
    add(0, found.runs);
    add(1, found.moved.is_some());
    add(2, found.moved == Some(true));
    add(3, found.after_newer);
    add(4, found.after_newer && found.moved == Some(true));
    add(5, found.after_newer && found.moved.is_none());
    add(6, found.reread);
    add(7, found.runs && asked && !found.reread);
    add(8, found.leave_out);
}

/// A copy of a staging buffer that was never filled goes to the card.
fn count_unfilled() {
    STATS[9].fetch_add(1, Relaxed);
}

/// The part of `crate::thinorder`'s line: what the counts say, and the
/// switch.
pub(crate) fn part(stats: [u64; 10], mode: u8) -> String {
    let [own, looked, moved, after_newer, stale, unknown, reread, unread, left_out, unfilled] = stats;
    let mut text = format!(
        "; own copies run after the gate's copy of an earlier submission: {own}; of {looked} looked at {moved} found other bytes in the \
         memory than the gate had copied (read too early); {after_newer} came after a newer upload of their texture ({stale} of them \
         with older bytes than the memory held by then, {unknown} not looked at); copies of a buffer never filled: {unfilled}"
    );
    match mode {
        0 => text.push_str(&format!(
            " (DILIH_THIN_UPLOAD_EXACT=0: an own copy carries the bytes the gate read; one in {ONE_IN} is looked at)"
        )),
        _ => {
            text.push_str(&format!("; read again at their own submission {reread}, {unread} could not be"));
            if mode == 2 {
                text.push_str(&format!("; left out as the gate's copy holds their bytes {left_out}"));
            }
            text.push_str(&format!(" (DILIH_THIN_UPLOAD_EXACT={mode})"));
        }
    }
    text
}

/// [`part`] of the counts since the last line (empty with the gate off).
pub(crate) fn line_part() -> String {
    if !counts() {
        return String::new();
    }
    LOOKED.store(0, Relaxed);
    part(STATS.each_ref().map(|s| s.swap(0, Relaxed)), mode())
}

/// A copy of a staging buffer into a host copy that a list of the submission
/// under way carries.
struct Landing {
    staging: Arc<crate::texture::Staging>,
    copy: Arc<crate::resource::HostTexture>,
    /// The slot its copies are predicated on (none: not predicated).
    slot: Option<usize>,
    aliased: bool,
}

thread_local! {
    /// The submission this thread prepares, and the copies its lists carry,
    /// in their order.
    static BOOKS: RefCell<(u64, Vec<Landing>)> = const { RefCell::new((0, Vec::new())) };
}

/// Before the lists of submission `submission` run their steps.
pub(crate) fn begin(submission: u64) {
    if counts() {
        BOOKS.with_borrow_mut(|books| {
            books.0 = submission;
            books.1.clear();
        });
    }
}

/// The prelude of submission `submission` recorded the gate's copy of all of
/// `staging` into `copy`: noted on the buffer for its own copy, and as
/// landed (it runs ahead of the submission's lists).
pub(crate) fn copied_ahead(staging: &Arc<crate::texture::Staging>, copy: &crate::resource::HostTexture, submission: u64) {
    if !counts() {
        return;
    }
    let landed = copy.landed.fetch_add(1, Relaxed) + 1;
    let ahead = Ahead { submission, read: staging.read_seq(), fills: staging.fills(), landed };
    staging.set_ahead(ahead);
    copy.newest.fetch_max(ahead.read, Relaxed);
}

/// `list` recorded a copy of `staging` into `copy`, predicated on the slot
/// at `slot` if any. When the list is submitted: a buffer the gate copied in
/// an earlier submission is marked to be read again
/// (`DILIH_THIN_UPLOAD_EXACT`; also where the list is submitted once more),
/// and the copy waits for [`settle`].
pub(crate) fn recorded(
    list: &crate::host::HostList,
    staging: Arc<crate::texture::Staging>,
    copy: Arc<crate::resource::HostTexture>,
    slot: Option<usize>,
    aliased: bool,
) {
    if !counts() {
        return;
    }
    list.defer_host(move || {
        BOOKS.with_borrow_mut(|books| {
            if rereads() && staging.ahead().is_some_and(|ahead| ahead.submission != books.0) {
                staging.read_again();
            }
            books.1.push(Landing { staging: staging.clone(), copy: copy.clone(), slot, aliased });
        });
    });
}

/// Once the submission's refreshes are done and before its lists go to the
/// card: each copy its lists carry is judged against the gate's copy of its
/// buffer ([`decide`]), left out where that says so, and noted as landed.
pub(crate) fn settle() {
    if !counts() {
        return;
    }
    let (submission, landings) = BOOKS.with_borrow_mut(|books| (books.0, std::mem::take(&mut books.1)));
    let (mode, asked) = (mode(), rereads());
    for landing in landings {
        let mut left_out = false;
        if let Some(slot) = landing.slot {
            // SAFETY: the list's own predicate slot, in upload memory it
            // holds until it is reset; the card does not read it before
            // submission.
            left_out = unsafe { (slot as *const u64).read_volatile() } != 0;
        }
        let read = landing.staging.read_seq();
        // (The gate's copy of this very submission ran with the same bytes: `crate::thinonce`'s.)
        if let Some(ahead) = landing.staging.ahead().filter(|ahead| ahead.submission != submission) {
            let own = OwnCopy {
                ahead,
                read,
                fills: landing.staging.fills(),
                newest: landing.copy.newest.load(Relaxed),
                left_out,
                aliased: landing.aliased,
                quiet: landing.copy.landed.load(Relaxed) == ahead.landed,
            };
            let found = decide(&own, mode, |after_newer| {
                // (Counted only where it decides: the readings a line's time, or the copies not read again.)
                let look = if after_newer {
                    looks(true, LOOKED.fetch_add(1, Relaxed), 0)
                } else {
                    looks(false, 0, SEEN.fetch_add(1, Relaxed))
                };
                look.then(|| landing.staging.memory_differs()).flatten()
            });
            count(found, asked);
            // (The list noted what its copy puts in the host copy before its
            // buffer was read again.)
            if found.changed {
                landing.staging.held_now();
            }
            if found.leave_out
                && let Some(slot) = landing.slot
            {
                // SAFETY: as above; the lists have not been submitted yet.
                unsafe { (slot as *mut u64).write_volatile(1) };
                left_out = true;
            }
        }
        if !left_out {
            landing.copy.newest.fetch_max(read, Relaxed);
            landing.copy.landed.fetch_add(1, Relaxed);
            // (Whatever list it is in: the card copies what the buffer's memory held before.)
            if landing.staging.fills() == 0 {
                count_unfilled();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ahead() -> Ahead {
        Ahead { submission: 10, read: 100, fills: 1, landed: 3 }
    }

    /// An own copy whose buffer is as the gate left it, with nothing landed since.
    fn own() -> OwnCopy {
        OwnCopy { ahead: ahead(), read: 100, fills: 1, newest: 100, left_out: false, aliased: false, quiet: true }
    }

    /// [`decide`] where the memory must not be looked at.
    fn judged(own: &OwnCopy, mode: u8) -> Found {
        decide(own, mode, |_| unreachable!("the memory is not read for this one"))
    }

    #[test]
    fn the_switch_is_off_unless_one_or_two() {
        assert_eq!(parse_mode(None), 0);
        assert_eq!(parse_mode(Some("0")), 0);
        assert_eq!(parse_mode(Some("yes")), 0);
        assert_eq!(parse_mode(Some("1")), 1);
        assert_eq!(parse_mode(Some(" 2 ")), 2);
    }

    #[test]
    fn readings_are_numbered_in_their_order() {
        let (a, b) = (next_read(), next_read());
        assert!(a != 0 && b > a);
    }

    #[test]
    fn an_own_copy_not_read_again_is_looked_at_or_only_counted() {
        for mode in 0..=2 {
            // Not looked at: counted, and nothing known of the memory.
            assert_eq!(decide(&own(), mode, |_| None), Found { runs: true, ..Found::default() }, "mode {mode}");
            // Looked at: the memory holds what the gate copied, or it has moved since (read too early).
            assert_eq!(decide(&own(), mode, |_| Some(false)).moved, Some(false), "mode {mode}");
            let moved = decide(&own(), mode, |after_newer| (!after_newer).then_some(true));
            assert_eq!(moved, Found { runs: true, moved: Some(true), ..Found::default() }, "mode {mode}");
        }
        // An older reading landed since (another buffer's own copy): no newer upload.
        assert!(!decide(&OwnCopy { newest: 40, ..own() }, 0, |_| None).after_newer);
        // One the host's write left out is none, and its memory is not read.
        assert_eq!(judged(&OwnCopy { left_out: true, newest: 500, ..own() }, 2), Found::default());
    }

    #[test]
    fn an_own_copy_after_a_newer_upload_is_told_and_whether_its_bytes_are_older() {
        // A table's draw, or a bake's flush, read the memory later (reading 150) and landed first.
        let later = OwnCopy { newest: 150, ..own() };
        // With the switch off the memory is read once: other bytes than the gate copied are older ones.
        let found = decide(&later, 0, |after_newer| after_newer.then_some(true));
        assert_eq!(found, Found { runs: true, after_newer: true, moved: Some(true), ..Found::default() });
        assert_eq!(decide(&later, 0, |_| Some(false)).moved, Some(false));
        // Not looked at (too many a line, or no digest kept): counted apart.
        assert_eq!(decide(&later, 0, |_| None).moved, None);
        assert!(decide(&later, 0, |_| None).after_newer);
    }

    #[test]
    fn a_buffer_read_again_is_told_by_its_reading_and_its_fills() {
        // Read again, the same bytes: no new fill.
        let same = OwnCopy { read: 160, ..own() };
        // Read again, other bytes: filled once more.
        let other = OwnCopy { read: 160, fills: 2, ..own() };
        for mode in [1, 2] {
            // (The memory is not read a second time for either.)
            let found = judged(&same, mode);
            assert!(found.reread && !found.changed && found.moved == Some(false), "mode {mode}");
            let found = judged(&other, mode);
            assert!(found.reread && found.changed && found.moved == Some(true) && !found.leave_out, "mode {mode}");
        }
        // Left out only by 2, only with the same bytes, and not behind an aliasing barrier.
        assert!(!judged(&same, 1).leave_out);
        assert!(judged(&same, 2).leave_out);
        assert!(!judged(&OwnCopy { aliased: true, ..same }, 2).leave_out);
        // Nor when another copy landed in the host copy since the gate's: the own copy puts its bytes back.
        assert!(!judged(&OwnCopy { quiet: false, ..same }, 2).leave_out);
        // Asked to read again and not read (the memory was being remapped): it stays.
        let unread = decide(&own(), 2, |_| None);
        assert!(!unread.reread && !unread.leave_out);
        // After a newer upload and read again: what the gate copied was older if the reading found other bytes.
        let found = judged(&OwnCopy { newest: 150, ..other }, 1);
        assert!(found.after_newer && found.moved == Some(true));
        assert_eq!(judged(&OwnCopy { newest: 150, ..same }, 1).moved, Some(false));
    }

    #[test]
    fn one_in_sixteen_is_looked_at_and_those_after_a_newer_upload_up_to_a_lines_share() {
        assert!(looks(false, 0, 0) && looks(false, 0, 16) && looks(false, 0, 160));
        assert!(!looks(false, 0, 1) && !looks(false, 0, 15) && !looks(false, 0, 17));
        // (What a line has read already does not count against the one in sixteen.)
        assert!(looks(false, 1000, 32));
        assert!(looks(true, 0, 5) && looks(true, 63, 5));
        assert!(!looks(true, 64, 0));
    }

    #[test]
    fn the_lines_part_says_the_counts_and_the_switch() {
        assert_eq!(
            part([900, 60, 7, 12, 5, 3, 0, 0, 0, 2], 0),
            "; own copies run after the gate's copy of an earlier submission: 900; of 60 looked at 7 found other bytes in the \
             memory than the gate had copied (read too early); 12 came after a newer upload of their texture (5 of them \
             with older bytes than the memory held by then, 3 not looked at); copies of a buffer never filled: 2 \
             (DILIH_THIN_UPLOAD_EXACT=0: an own copy carries the bytes the gate read; one in 16 is looked at)"
        );
        assert_eq!(
            part([900, 890, 40, 12, 5, 0, 890, 10, 0, 0], 1),
            "; own copies run after the gate's copy of an earlier submission: 900; of 890 looked at 40 found other bytes in the \
             memory than the gate had copied (read too early); 12 came after a newer upload of their texture (5 of them \
             with older bytes than the memory held by then, 0 not looked at); copies of a buffer never filled: 0; \
             read again at their own submission 890, 10 could not be (DILIH_THIN_UPLOAD_EXACT=1)"
        );
        assert!(part([900, 890, 40, 12, 5, 0, 890, 10, 800, 0], 2).ends_with(
            "read again at their own submission 890, 10 could not be; left out as the gate's copy holds their bytes 800 \
             (DILIH_THIN_UPLOAD_EXACT=2)"
        ));
    }

    #[test]
    fn what_is_found_is_counted_once_each() {
        let before = STATS.each_ref().map(|s| s.load(Relaxed));
        count(Found { runs: true, after_newer: true, moved: Some(true), ..Found::default() }, false);
        count(Found { runs: true, after_newer: true, ..Found::default() }, false);
        count(Found { runs: true, moved: Some(false), ..Found::default() }, false);
        count(Found { runs: true, reread: true, changed: true, moved: Some(true), ..Found::default() }, true);
        count(Found { runs: true, ..Found::default() }, true);
        count(Found { runs: true, reread: true, moved: Some(false), leave_out: true, ..Found::default() }, true);
        count(Found::default(), true);
        count_unfilled();
        let now = STATS.each_ref().map(|s| s.load(Relaxed));
        let added: Vec<u64> = now.iter().zip(before).map(|(now, before)| now - before).collect();
        // own, looked at, moved, after newer, older over newer, not looked at, read again, not read, left out, never filled
        assert_eq!(added, vec![6, 4, 2, 2, 1, 1, 2, 1, 1, 1]);
    }
}
