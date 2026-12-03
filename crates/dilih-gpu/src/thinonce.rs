//! Each claimed upload of the texture pass copied once on the card
//! (`DILIH_THIN_UPLOAD_ONCE`, with `DILIH_THIN_UPLOAD_ORDER`).
//!
//! With thin lists, an upload the texture pass records in its own list is
//! also handed to the next submission, which copies it in the prelude of its
//! first title list (`crate::thinorder`). The pass's own list still had its
//! copy: every claimed upload went over the card twice, the second time from
//! the same staging buffer into the same host copy (some 150-350 textures a
//! second while the world streams in, run AO11).
//!
//! The own list's copies are predicated on a slot of the list's
//! (`crate::texture::record_upload`, set when the host wrote the texture).
//! Here that slot is also set, at the end of the submission's preparation,
//! when the same submission's prelude copied the same staging buffer into the
//! same texture ahead of it, and nothing has written the staging buffer since
//! that prelude was recorded ([`crate::texture::Staging::fills`]). Both
//! copies then read the same bytes when the card runs them, the prelude's
//! first, and nothing writes the host copy between them but the host (whose
//! write leaves the own copy out anyway) or another copy of the same bytes.
//!
//! Left as they were:
//! - a claim of another submission (only the same one is matched: the
//!   preparation of one submission runs on one thread, the books here are
//!   that thread's);
//! - an upload that the prelude left out (a twin's copy uses the texture);
//! - a staging buffer written after its prelude copy was recorded;
//! - an own copy behind an aliasing barrier (a host copy's first upload out
//!   of a block of the pool): after that barrier its texels are undefined
//!   until written, so its copy stays. `DILIH_THIN_UPLOAD_ONCE=2` leaves
//!   those out too (the prelude's copy ran before; no driver is known to
//!   touch a texture at such a barrier, but nothing promises it).
//!
//! `DILIH_THIN_UPLOAD_ONCE=0`: both copies, as before.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::OnceLock;

/// 0: off; 1: own copies without an aliasing barrier left out; 2: all.
fn level() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(|| parse_level(std::env::var("DILIH_THIN_UPLOAD_ONCE").ok().as_deref()))
}

fn parse_level(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("0") => 0,
        Some("2") => 2,
        _ => 1,
    }
}

/// Whether claimed uploads are copied once (with the thin upload order on).
pub(crate) fn on() -> bool {
    level() > 0 && crate::thinorder::uploads_on()
}

/// What became of an own copy whose upload was handed over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// Left out: the prelude copied the same bytes ahead of it.
    Skip,
    /// No prelude of this submission copied it.
    NotAhead,
    /// Copied ahead, but into another texture.
    Elsewhere,
    /// The staging buffer was written after the prelude's copy was recorded.
    Changed,
    /// Behind an aliasing barrier (level 1).
    Aliased,
}

/// `ahead`: what the submission's prelude noted of the staging buffer (its
/// fills then, the texture copied into), `now` its fills now.
fn decide(ahead: Option<(u64, usize)>, now: u64, texture: usize, aliased: bool, level: u8) -> Verdict {
    let Some((fills, into)) = ahead else {
        return Verdict::NotAhead;
    };
    if into != texture {
        Verdict::Elsewhere
    } else if fills != now {
        Verdict::Changed
    } else if aliased && level < 2 {
        Verdict::Aliased
    } else {
        Verdict::Skip
    }
}

/// An own copy waiting for the end of the submission's preparation.
struct Own<S> {
    staging: S,
    key: usize,
    texture: usize,
    slot: usize,
    aliased: bool,
}

/// One submission's books: the prelude copies by staging buffer, and the own
/// copies to decide.
struct Books<S> {
    ahead: HashMap<usize, (u64, usize)>,
    own: Vec<Own<S>>,
}

impl<S> Books<S> {
    fn new() -> Self {
        Self { ahead: HashMap::new(), own: Vec::new() }
    }

    fn clear(&mut self) {
        self.ahead.clear();
        self.own.clear();
    }

    /// The decisions, by slot; the books are empty after.
    fn settle(&mut self, fills: impl Fn(&S) -> u64, level: u8) -> Vec<(usize, Verdict)> {
        let ahead = std::mem::take(&mut self.ahead);
        std::mem::take(&mut self.own)
            .into_iter()
            .map(|o| (o.slot, decide(ahead.get(&o.key).copied(), fills(&o.staging), o.texture, o.aliased, level)))
            .collect()
    }
}

thread_local! {
    static BOOKS: RefCell<Books<Arc<crate::texture::Staging>>> = RefCell::new(Books::new());
}

/// Since the last line: own copies left out, then kept because not copied
/// ahead in the same submission, copied into another texture, written
/// since, behind an aliasing barrier.
static STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Before the lists of a submission run their steps: books of an earlier
/// one that did not end in [`settle`] are dropped (their copies stay).
pub(crate) fn begin() {
    if on() {
        BOOKS.with_borrow_mut(Books::clear);
    }
}

/// A submission's prelude recorded the copy of all of `staging` into
/// `texture`.
pub(crate) fn copied_ahead(staging: &Arc<crate::texture::Staging>, texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource) {
    if on() {
        let key = Arc::as_ptr(staging) as usize;
        let into = windows::core::Interface::as_raw(texture) as usize;
        BOOKS.with_borrow_mut(|books| books.ahead.insert(key, (staging.fills(), into)));
    }
}

/// The texture pass recorded in `list` an upload it handed over, whose
/// copies are predicated on the slot at `slot`. When the list's steps run at
/// submission, after the step that sets the slot for a host write: if that
/// left the copy in, it waits for [`settle`].
pub(crate) fn own_copy(
    list: &crate::host::HostList,
    staging: Arc<crate::texture::Staging>,
    texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    slot: usize,
    aliased: bool,
) {
    if !on() {
        return;
    }
    let texture = windows::core::Interface::as_raw(texture) as usize;
    list.defer_host(move || {
        // SAFETY: the list's own predicate slot, in upload memory it holds
        // until it is reset; the card does not read it before submission.
        if unsafe { (slot as *const u64).read_volatile() } != 0 {
            return;
        }
        let key = Arc::as_ptr(&staging) as usize;
        BOOKS.with_borrow_mut(|books| books.own.push(Own { staging: staging.clone(), key, texture, slot, aliased }));
    });
}

/// Once every list of the submission ran its steps and had its prelude
/// recorded, before any goes to the card: the own copies the preludes copied
/// ahead are left out.
pub(crate) fn settle() {
    if !on() {
        return;
    }
    let verdicts = BOOKS.with_borrow_mut(|books| books.settle(|s| s.fills(), level()));
    for (slot, verdict) in verdicts {
        let i = match verdict {
            Verdict::Skip => {
                // SAFETY: as in [`own_copy`]: the lists have not been
                // submitted yet.
                unsafe { (slot as *mut u64).write_volatile(1) };
                0
            }
            Verdict::NotAhead => 1,
            Verdict::Elsewhere => 2,
            Verdict::Changed => 3,
            Verdict::Aliased => 4,
        };
        STATS[i].fetch_add(1, Relaxed);
    }
}

/// The five-second line (with `crate::thinorder::line`).
pub(crate) fn line() {
    if on() {
        let [skipped, not_ahead, elsewhere, changed, aliased] = STATS.each_ref().map(|s| s.swap(0, Relaxed));
        tracing::info!(
            "thin uploads copied once (DILIH_THIN_UPLOAD_ONCE={}): {skipped} own copies left out as their prelude copied \
             the same bytes; kept {not_ahead} not copied ahead in their submission, {elsewhere} copied into another \
             texture, {changed} written since, {aliased} behind an aliasing barrier (=2 leaves those out too)",
            level()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_level_is_one_unless_zero_or_two() {
        assert_eq!(parse_level(None), 1);
        assert_eq!(parse_level(Some("1")), 1);
        assert_eq!(parse_level(Some("yes")), 1);
        assert_eq!(parse_level(Some("0")), 0);
        assert_eq!(parse_level(Some(" 2 ")), 2);
    }

    #[test]
    fn a_copy_ahead_of_the_same_bytes_into_the_same_texture_leaves_the_own_copy_out() {
        assert_eq!(decide(Some((7, 0x100)), 7, 0x100, false, 1), Verdict::Skip);
        assert_eq!(decide(Some((7, 0x100)), 7, 0x100, true, 2), Verdict::Skip);
    }

    #[test]
    fn the_own_copy_stays_otherwise() {
        assert_eq!(decide(None, 7, 0x100, false, 2), Verdict::NotAhead);
        assert_eq!(decide(Some((7, 0x200)), 7, 0x100, false, 2), Verdict::Elsewhere);
        assert_eq!(decide(Some((7, 0x100)), 8, 0x100, false, 2), Verdict::Changed);
        assert_eq!(decide(Some((7, 0x100)), 7, 0x100, true, 1), Verdict::Aliased);
    }

    /// A staging buffer stand-in: its key and its fills.
    type Fake = (usize, std::rc::Rc<std::cell::Cell<u64>>);

    fn own(books: &mut Books<Fake>, staging: &Fake, slot: usize, aliased: bool) {
        books.own.push(Own { staging: staging.clone(), key: staging.0, texture: 0x10 * staging.0, slot, aliased });
    }

    #[test]
    fn a_submission_settles_each_own_copy_by_its_staging_buffer() {
        let mut books = Books::<Fake>::new();
        let (a, b, c) = ((1, Default::default()), (2, Default::default()), (3, Default::default()));
        // `a` is the first title list's own: its steps ran before its
        // prelude noted the copy ahead.
        own(&mut books, &a, 0xa0, false);
        books.ahead.insert(1, (0, 0x10));
        books.ahead.insert(2, (0, 0x20));
        // `b` is written again after its prelude copy was recorded.
        own(&mut books, &b, 0xb0, false);
        b.1.set(1);
        // `c` was not claimed by this submission.
        own(&mut books, &c, 0xc0, false);
        let fills = |s: &Fake| s.1.get();
        let verdicts = books.settle(fills, 1);
        assert_eq!(verdicts, vec![(0xa0, Verdict::Skip), (0xb0, Verdict::Changed), (0xc0, Verdict::NotAhead)]);
        // Nothing carries over to the next submission.
        assert!(books.ahead.is_empty() && books.own.is_empty());
        own(&mut books, &a, 0xa1, false);
        assert_eq!(books.settle(fills, 1), vec![(0xa1, Verdict::NotAhead)]);
    }

    #[test]
    fn books_cleared_at_a_new_submission_keep_every_copy() {
        let mut books = Books::<Fake>::new();
        let a: Fake = (1, Default::default());
        books.ahead.insert(1, (0, 0x10));
        own(&mut books, &a, 0xa0, false);
        books.clear();
        assert!(books.settle(|s: &Fake| s.1.get(), 2).is_empty());
    }
}
