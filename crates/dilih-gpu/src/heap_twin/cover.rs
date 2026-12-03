//! (DILIH #36) When a host submission's pass over the graphics heap's mirror
//! can be left out ([`super::sync`]). Runs of the lit world showed 20 passes a
//! frame before submissions, 4-5 ms of the submitting thread's turn, and not
//! one left out ("0.0 covered") although the thread ahead made 10 passes a
//! frame. Two switches, both on by default (`=0` turns each off):
//!
//! - `DILIH_TWIN_STAMP_PARTS`: the title's submission count is stamped on
//!   every host list of a title list, the parts it was cut into at its waits
//!   for memory values (`crate::list::cut`) as well as the last one. Before,
//!   only the last part was stamped: a submission of earlier parts alone
//!   (`crate::queue` runs a cut list part by part) had no stamp and always
//!   made its pass, or, with a host list taken from the pool, an old stamp
//!   from its last use, which could leave out a pass the title's writes still
//!   needed. A host list's stamp is cleared when it is reset.
//! - `DILIH_TWIN_EARLY`: at the start of a submission's preparing, the thread
//!   ahead is asked for a pass unless one is known to cover it. A whole pass
//!   that began after that moment holds every write the title made before it
//!   submitted these lists, so the submission's own pass at the end of its
//!   preparing is left out ([`covered_by`]) even when the stamps say nothing.
//!   Every whole pass also takes back "a step of ours wrote" (`OURS`): it
//!   began after that write, so the write is in the mirror.
//!
//! The frame line says why passes were still made: a step of ours wrote,
//! the stamp was not known, or no pass since the title's submission.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// Off only for `0`.
fn switch(raw: Option<&str>) -> bool {
    raw.map(str::trim) != Some("0")
}

/// `DILIH_TWIN_STAMP_PARTS` (on by default), read once.
pub(crate) fn stamp_parts() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch(std::env::var("DILIH_TWIN_STAMP_PARTS").ok().as_deref()))
}

/// `DILIH_TWIN_EARLY` (on by default), read once.
pub(crate) fn early() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch(std::env::var("DILIH_TWIN_EARLY").ok().as_deref()))
}

/// A submission that asked for no pass: only the stamps can cover it.
pub(crate) const NO_TICKET: u64 = u64::MAX;

/// Passes begun, numbered from 1 (taken under the pass lock).
pub(super) static BEGUN: AtomicU64 = AtomicU64::new(0);
/// The number of the newest pass that came out whole.
pub(super) static WHOLE: AtomicU64 = AtomicU64::new(0);
/// A submission asked the thread ahead for a pass ([`super::early_pass`]).
pub(super) static ASKED: AtomicBool = AtomicBool::new(false);

/// Whether a pass can be left out: no step of ours wrote since the last
/// whole pass, and either the stamp is known and a whole pass began after
/// the title's submission of it, or a whole pass began after `ticket` (the
/// count of passes begun when the submission's preparing started).
pub(super) fn covered_by(ours: bool, needed: u64, done_upto: u64, ticket: u64, whole: u64) -> bool {
    !ours && (needed != 0 && done_upto >= needed || ticket != NO_TICKET && whole > ticket)
}

/// Why a pass was made: [`OURS`] a step of ours wrote, [`UNSTAMPED`] the
/// stamp was not known, [`BEHIND`] no whole pass since the title's
/// submission (or since the ticket).
pub(super) const OURS: usize = 0;
pub(super) const UNSTAMPED: usize = 1;
pub(super) const BEHIND: usize = 2;

pub(super) fn why_not(ours: bool, needed: u64) -> usize {
    if ours {
        OURS
    } else if needed == 0 {
        UNSTAMPED
    } else {
        BEHIND
    }
}

/// Since the last frame line: passes made by why ([`why_not`]), passes the
/// thread ahead was asked for, and submissions covered only by such a pass.
static COUNT: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const ASKS: usize = 3;
const BY_TICKET: usize = 4;

pub(super) fn made(why: usize) {
    COUNT[why.min(BEHIND)].fetch_add(1, Relaxed);
}

pub(super) fn asked() {
    COUNT[ASKS].fetch_add(1, Relaxed);
}

pub(super) fn by_ticket() {
    COUNT[BY_TICKET].fetch_add(1, Relaxed);
}

/// For the mirror's frame line, per frame.
pub(super) fn line(frames: f64) -> String {
    let c: [f64; 5] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed) as f64 / frames);
    format!(
        "; passes made because a step of ours wrote {:.1}, the stamp was not known {:.1}, no pass since the title's submission {:.1} \
         (DILIH_TWIN_STAMP_PARTS={}); the thread ahead asked early {:.1}, covered by that alone {:.1} (DILIH_TWIN_EARLY={})",
        c[OURS],
        c[UNSTAMPED],
        c[BEHIND],
        u8::from(stamp_parts()),
        c[ASKS],
        c[BY_TICKET],
        u8::from(early()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_are_off_only_for_zero() {
        assert!(switch(None));
        assert!(switch(Some("1")));
        assert!(switch(Some("")));
        assert!(!switch(Some("0")));
        assert!(!switch(Some(" 0 ")));
    }

    #[test]
    fn stamps_cover_as_before() {
        // Without a ticket: exactly the old rule.
        for (ours, needed, done) in [(false, 5, 5), (false, 5, 7), (false, 5, 4), (true, 5, 9), (false, 0, 9)] {
            assert_eq!(covered_by(ours, needed, done, NO_TICKET, u64::MAX - 1), super::super::covered(ours, needed, done));
        }
    }

    #[test]
    fn a_pass_begun_after_the_ticket_covers() {
        // Stamp not known; pass 4 began after ticket 3 and came out whole.
        assert!(covered_by(false, 0, 0, 3, 4));
        // The pass running when the ticket was taken does not count.
        assert!(!covered_by(false, 0, 0, 3, 3));
        assert!(!covered_by(false, 0, 0, 3, 2));
        // A step of ours wrote after it: a pass all the same.
        assert!(!covered_by(true, 0, 0, 3, 9));
        // Stamps behind, the ticket covers.
        assert!(covered_by(false, 9, 2, 3, 4));
    }

    #[test]
    fn why_a_pass_was_made() {
        assert_eq!(why_not(true, 0), OURS);
        assert_eq!(why_not(true, 7), OURS);
        assert_eq!(why_not(false, 0), UNSTAMPED);
        assert_eq!(why_not(false, 7), BEHIND);
    }
}
