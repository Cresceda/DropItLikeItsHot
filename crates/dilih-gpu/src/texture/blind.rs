//! (`DILIH_TEXTURE_BLIND_SKIP=1`, live; off unless `1`) The hashes of textures the guards saw no
//! write to, counted by what could have written them unseen, and left out where nothing could.
//!
//! A texture in view memory is guarded (`crate::watch`): a write of the title's faults once and
//! is noted, a mapping is announced by the runtime. One with no write noted since its staging
//! buffer was filled is still read whole and hashed every eighth frame, and at every check in
//! its first 64 frames ([`super::HOT_FRAMES`]): the hash is there for what the guard cannot see,
//! a write to the same pages through another view. The frame line's "textures" were 4.6-5.5 ms
//! and 30-37 MB a frame of the submitting thread's turn (AO185), "the rest is reading, hashing
//! and detiling", with 38 uploads: most of those bytes are read and hashed to find nothing.
//!
//! Classes ([`Class`], found when a texture with no write noted is about to be read):
//! - **alone**: all of it mapped, no page of it in a view the runtime keeps in its books alone
//!   (`crate::watch::soft_any`), no page of it shown at another address
//!   (`crate::inplace::shown_once`), and no hash of it ever found a change the guard had not
//!   seen. Nothing but the title's CPU through this view, or a writer of ours that notes what
//!   it writes, can change these bytes, and both are noted;
//! - **found before**: as alone, but a hash did find such a change once (kept hashed);
//! - **other views**: a page of it is shown at another address too;
//! - **in the books**: a page of it lies in a view kept in the books alone (read through the
//!   copy: the dearest);
//! - **partly mapped**: pages may arrive with nothing to tell of it.
//!
//! The line every 5 s (always, where a texture was hashed so): per class and frame the hashes,
//! their MB and how many found the texture changed. **With the switch off the line is the
//! proof for it**: "alone ... found changed" must stay 0, since those are the hashes `=1`
//! leaves out. With `=1` the texture is not read: the staging buffer keeps what it holds, as
//! in the seven frames of eight today, and the line counts what was left out.
//!
//! Live: read once per texture refresh, on the thread that makes it. A frame half under each
//! value hashes some of its textures and not others, which either value alone may do.
//!
//! # `DILIH_TEXTURE_GUARD_SKIP=1` (live; off unless `1`): the classes the guards hold together
//!
//! In the game the hashed textures are not alone: every one of them has pages in the books
//! (34-47 MB and 45-68 hashes a frame in AO186-AO199, none "alone"), so the switch above left
//! nothing out, and the stage stayed 4.6-6 ms of the submitting thread's turn and about 8.5 ms
//! over all threads, to find nothing: 0 changes in those fourteen runs.
//!
//! That is what `crate::watch` says must happen. Since the guards hold every view of a page
//! together (`DILIH_VIEW_GUARD`, on: `watch::cover`), a block is clean only while every address
//! its page is shown at is read-only by our hand: a write through any of them faults, opens them
//! all and is told at all; where a view cannot be made read-only the block is told as written
//! at every asking; what we write ourselves is told at every view. A view in the books alone
//! is written by nothing before it is made real, read-only then where it is held. So "no write
//! noted" is "no write" for the classes **other views** and **in the books** too, with two
//! exceptions that stay hashed ([`together`]): a page shown at more than
//! `crate::watch::MANY_VIEWS` addresses (those are not held together), and a texture a hash
//! found changed unseen before. Nor is a texture left out whose pages the journal alone answers
//! for (`DILIH_GPU_ONLY`: no guard was asked).
//!
//! With `=1` those hashes are left out as the alone ones are above. The line ends with what the
//! switch covers, whatever it says: the hashes of textures held together, how many found a
//! change, and that count since the start, which **must be 0 for `=1`** (off, the line is the
//! verify mode: every one of them is still hashed and compared).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static S: crate::live::Switch = crate::live::Switch::new("DILIH_TEXTURE_BLIND_SKIP", crate::live::one);
/// On by default since run AO206 (2026-12-04, live 4-way): with HW_RT_IB_MEMO busy 47.6 -> 44.4 ms, preparing 41.9 -> 37.8,
/// frames over 50 ms 325 -> 249, fps 18.0 -> 19.1; hashes that found a change 0 in 996 lines; picture clean. `=0` off.
static G: crate::live::Switch = crate::live::Switch::new("DILIH_TEXTURE_GUARD_SKIP", crate::live::unless_zero);

/// What could have written a texture the guards saw no write to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    Alone = 0,
    FoundBefore = 1,
    OtherViews = 2,
    Books = 3,
    Partly = 4,
}
const CLASSES: usize = 5;
const NAMES: [&str; CLASSES] =
    ["alone in its pages", "alone, a hash found an unseen change before", "pages shown in other views", "pages in the books alone", "partly mapped"];

impl Class {
    /// From what is known of a texture all of which is mapped: a page in a view in the books
    /// alone, every page shown at this address only, a hash found an unseen change before.
    pub(crate) fn of(books: bool, shown_once: bool, found_before: bool) -> Class {
        if books {
            Class::Books
        } else if !shown_once {
            Class::OtherViews
        } else if found_before {
            Class::FoundBefore
        } else {
            Class::Alone
        }
    }
}

/// The class of the mapped texture at `[start, start + size)`.
pub(crate) fn class(start: usize, size: usize, found_before: bool) -> Class {
    let books = crate::watch::soft_any(start, size);
    Class::of(books, books || crate::inplace::shown_once(start, start + size), found_before)
}

/// Whether the hash of a texture of class `c` with no write noted is left out now.
pub(crate) fn skip(c: Class) -> bool {
    c == Class::Alone && S.on()
}

/// (`DILIH_TEXTURE_GUARD_SKIP`) Whether the guards see a write to a texture of class `c` through
/// whichever view of its pages: its other views are held with it (`view_guard`), none of its
/// pages is shown at more addresses than are held together (`many`), and no hash found it
/// changed unseen before.
fn held_together(c: Class, found_before: bool, view_guard: bool, many: bool) -> bool {
    matches!(c, Class::OtherViews | Class::Books) && !found_before && view_guard && !many
}

/// [`held_together`] of the mapped texture at `[start, start + size)`.
pub(crate) fn together(c: Class, start: usize, size: usize, found_before: bool) -> bool {
    // (The walk of the views only where the rest holds.)
    held_together(c, found_before, crate::watch::view_guard(), false) && !crate::inplace::shown_many(start, start + size)
}

/// Whether the hash of a texture held [`together`] with no write noted is left out now.
pub(crate) fn skip_together() -> bool {
    G.on()
}

/// Per class, since the last line: hashes, bytes, those that found the texture changed, their
/// bytes; then hashes left out and their bytes.
const FIELDS: usize = 6;
static N: [AtomicU64; CLASSES * FIELDS] = [const { AtomicU64::new(0) }; CLASSES * FIELDS];
/// Since the start: hashes of textures alone in their pages that found a change.
static ALONE_FOUND: AtomicU64 = AtomicU64::new(0);
/// Refreshes of textures a write was noted in (guarded or write-watched), and their bytes.
static WRITTEN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// (`DILIH_TEXTURE_GUARD_SKIP`) Of [`N`], the textures held [`together`], all classes in one.
static T: [AtomicU64; FIELDS] = [const { AtomicU64::new(0) }; FIELDS];
/// Since the start: hashes of textures held together that found a change.
static TOGETHER_FOUND: AtomicU64 = AtomicU64::new(0);

fn add(c: Class, field: usize, bytes: usize, together: bool) {
    N[c as usize * FIELDS + field].fetch_add(1, Relaxed);
    N[c as usize * FIELDS + field + 1].fetch_add(bytes as u64, Relaxed);
    if together {
        T[field].fetch_add(1, Relaxed);
        T[field + 1].fetch_add(bytes as u64, Relaxed);
    }
}

/// A texture of class `c` with no write noted is read and hashed (`together`: [`together`]).
pub(crate) fn hashed(c: Class, bytes: usize, together: bool) {
    add(c, 0, bytes, together);
}

/// That hash found it changed.
pub(crate) fn found(c: Class, bytes: usize, together: bool) {
    add(c, 2, bytes, together);
    if c == Class::Alone {
        ALONE_FOUND.fetch_add(1, Relaxed);
    }
    if together {
        TOGETHER_FOUND.fetch_add(1, Relaxed);
    }
}

/// Its hash was left out.
pub(crate) fn skipped(c: Class, bytes: usize, together: bool) {
    add(c, 4, bytes, together);
}

/// A texture a write was noted in is read.
pub(crate) fn written(bytes: usize) {
    WRITTEN[0].fetch_add(1, Relaxed);
    WRITTEN[1].fetch_add(bytes as u64, Relaxed);
}

/// The line every 5 s, over `frames` frames; nothing if no texture was read.
pub(crate) fn line(frames: f64) {
    let n: Vec<u64> = N.iter().map(|a| a.swap(0, Relaxed)).collect();
    let written = [WRITTEN[0].swap(0, Relaxed), WRITTEN[1].swap(0, Relaxed)];
    let t: [u64; FIELDS] = std::array::from_fn(|i| T[i].swap(0, Relaxed));
    if let Some(mut text) = line_text(frames, &n, written, ALONE_FOUND.load(Relaxed), S.on()) {
        text.push_str(&together_text(frames, t, TOGETHER_FOUND.load(Relaxed), G.on()));
        tracing::info!("{text}");
    }
}

fn line_text(frames: f64, n: &[u64], written: [u64; 2], alone_found: u64, on: bool) -> Option<String> {
    if n.iter().all(|&v| v == 0) && written[0] == 0 {
        return None;
    }
    let f = frames.max(1.0);
    let per = |v: u64| v as f64 / f;
    let mb = |v: u64| v as f64 / 1e6 / f;
    let classes: Vec<String> = (0..CLASSES)
        .filter(|&c| n[c * FIELDS] + n[c * FIELDS + 4] > 0)
        .map(|c| {
            let at = c * FIELDS;
            let left = if n[at + 4] > 0 { format!(", {:.1} left out ({:.2} MB)", per(n[at + 4]), mb(n[at + 5])) } else { String::new() };
            format!("{} {:.1} hashes {:.2} MB, {:.2} found changed ({:.2} MB){left}", NAMES[c], per(n[at]), mb(n[at + 1]), per(n[at + 2]), mb(n[at + 3]))
        })
        .collect();
    let all: u64 = (0..CLASSES).map(|c| n[c * FIELDS + 1]).sum();
    Some(format!(
        "texture reads per frame by cause (DILIH_TEXTURE_BLIND_SKIP={}): a write noted {:.1} reads {:.2} MB; no write noted (hashed for what \
         the guard cannot see) {:.2} MB: {}; hashes of textures alone in their pages that found a change, since the start: {alone_found} \
         (MUST BE 0 for =1: those are the hashes it leaves out)",
        u8::from(on),
        per(written[0]),
        mb(written[1]),
        mb(all),
        if classes.is_empty() { "none".to_owned() } else { classes.join("; ") },
    ))
}

/// The line's end: the hashes `DILIH_TEXTURE_GUARD_SKIP=1` leaves out, and what they found.
fn together_text(frames: f64, t: [u64; FIELDS], found: u64, on: bool) -> String {
    let f = frames.max(1.0);
    let per = |v: u64| v as f64 / f;
    let mb = |v: u64| v as f64 / 1e6 / f;
    format!(
        "; of the hashes, textures the guards hold at every view of their pages (DILIH_TEXTURE_GUARD_SKIP={}; 1 leaves them out): \
         {:.1} hashes {:.2} MB, {:.2} found changed ({:.2} MB), {:.1} left out ({:.2} MB); such hashes that found a change, since \
         the start: {found} (MUST BE 0 for =1)",
        u8::from(on),
        per(t[0]),
        mb(t[1]),
        per(t[2]),
        mb(t[3]),
        per(t[4]),
        mb(t[5]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guards_hold_together_other_views_and_the_books_only() {
        for c in [Class::OtherViews, Class::Books] {
            assert!(held_together(c, false, true, false), "{c:?}");
            assert!(!held_together(c, true, true, false), "{c:?}: a hash found it changed unseen before");
            assert!(!held_together(c, false, false, false), "{c:?}: DILIH_VIEW_GUARD=0, each address for itself");
            assert!(!held_together(c, false, true, true), "{c:?}: a page shown at more addresses than are held together");
        }
        // Alone is the other switch's; found-before and partly mapped stay hashed.
        for c in [Class::Alone, Class::FoundBefore, Class::Partly] {
            assert!(!held_together(c, false, true, false), "{c:?}");
        }
    }

    #[test]
    fn textures_held_together_are_left_out_only_with_their_switch() {
        crate::live::set_for_test("DILIH_TEXTURE_GUARD_SKIP", None);
        assert!(skip_together());
        crate::live::set_for_test("DILIH_TEXTURE_GUARD_SKIP", Some("0"));
        assert!(!skip_together());
        crate::live::set_for_test("DILIH_TEXTURE_GUARD_SKIP", Some("1"));
        assert!(skip_together());
        // The alone class stays the other switch's.
        crate::live::set_for_test("DILIH_TEXTURE_BLIND_SKIP", None);
        assert!(!skip(Class::Alone) && !skip(Class::Books));
        crate::live::set_for_test("DILIH_TEXTURE_GUARD_SKIP", None);
        assert!(skip_together());
    }

    /// Memory that is no view of the title's (nothing shows its pages elsewhere, nothing in the
    /// books): alone, and never "held together", whatever was found before.
    #[test]
    fn memory_that_is_no_view_is_alone_and_not_held_together() {
        let at = 0x7ff6_0000_0000_usize;
        let c = class(at, 1 << 20, false);
        assert_eq!(c, Class::Alone);
        assert!(!together(c, at, 1 << 20, false));
        assert!(!together(Class::Partly, at, 1 << 20, false));
    }

    /// A texture whose page is shown at a second address is held together until the page is
    /// shown at more addresses than the guards hold, or a hash found it changed unseen.
    #[test]
    fn a_texture_shown_twice_is_held_together_until_shown_too_often() {
        const K64: usize = 64 << 10;
        let (a, far) = (0x7ff7_0000_0000_usize, 0x7ff8_0000_0000_usize);
        crate::inplace::title_memory_view(a, K64, 4444, 0);
        crate::inplace::title_memory_view(far, K64, 4444, 0);
        let c = class(a + 256, 4096, false);
        assert_eq!(c, Class::OtherViews);
        assert!(together(c, a + 256, 4096, false));
        assert!(!together(c, a + 256, 4096, true), "found changed unseen before");
        for n in 1..crate::watch::MANY_VIEWS {
            crate::inplace::title_memory_view(far + n * K64, K64, 4444, 0);
        }
        assert!(!together(c, a + 256, 4096, false), "shown at more addresses than are held together");
        crate::inplace::views_gone(a, K64);
        crate::inplace::views_gone(far, crate::watch::MANY_VIEWS * K64);
    }

    #[test]
    fn the_counts_of_textures_held_together_go_to_the_lines_end() {
        let text = together_text(10.0, [400, 300_000_000, 0, 0, 100, 50_000_000], 0, false);
        assert_eq!(
            text,
            "; of the hashes, textures the guards hold at every view of their pages (DILIH_TEXTURE_GUARD_SKIP=0; 1 leaves them out): \
             40.0 hashes 30.00 MB, 0.00 found changed (0.00 MB), 10.0 left out (5.00 MB); such hashes that found a change, since the \
             start: 0 (MUST BE 0 for =1)"
        );
        let text = together_text(10.0, [10, 1_000_000, 10, 1_000_000, 0, 0], 3, true);
        assert!(text.contains("(DILIH_TEXTURE_GUARD_SKIP=1; 1 leaves them out): 1.0 hashes 0.10 MB, 1.00 found changed (0.10 MB)"), "{text}");
        assert!(text.ends_with("since the start: 3 (MUST BE 0 for =1)"), "{text}");
    }

    #[test]
    fn a_texture_is_alone_only_when_nothing_else_shows_its_pages() {
        assert_eq!(Class::of(false, true, false), Class::Alone);
        assert_eq!(Class::of(false, true, true), Class::FoundBefore);
        assert_eq!(Class::of(false, false, false), Class::OtherViews);
        assert_eq!(Class::of(false, false, true), Class::OtherViews);
        assert_eq!(Class::of(true, true, false), Class::Books);
        assert_eq!(Class::of(true, false, true), Class::Books);
    }

    #[test]
    fn only_textures_alone_are_left_out_and_only_with_the_switch() {
        crate::live::set_for_test("DILIH_TEXTURE_BLIND_SKIP", None);
        for c in [Class::Alone, Class::FoundBefore, Class::OtherViews, Class::Books, Class::Partly] {
            assert!(!skip(c), "{c:?} with the switch off");
        }
        crate::live::set_for_test("DILIH_TEXTURE_BLIND_SKIP", Some("1"));
        assert!(skip(Class::Alone));
        for c in [Class::FoundBefore, Class::OtherViews, Class::Books, Class::Partly] {
            assert!(!skip(c), "{c:?} with the switch on");
        }
        crate::live::set_for_test("DILIH_TEXTURE_BLIND_SKIP", Some("0"));
        assert!(!skip(Class::Alone));
        crate::live::set_for_test("DILIH_TEXTURE_BLIND_SKIP", None);
    }

    #[test]
    fn the_line_is_per_frame_and_quiet_when_idle() {
        assert_eq!(line_text(10.0, &[0; CLASSES * FIELDS], [0, 0], 0, false), None);
        let mut n = [0u64; CLASSES * FIELDS];
        n[..FIELDS].copy_from_slice(&[200, 150_000_000, 0, 0, 50, 40_000_000]);
        let books = Class::Books as usize * FIELDS;
        n[books..books + FIELDS].copy_from_slice(&[100, 80_000_000, 10, 5_000_000, 0, 0]);
        let text = line_text(10.0, &n, [30, 20_000_000], 0, true).expect("something to say");
        assert!(text.contains("(DILIH_TEXTURE_BLIND_SKIP=1): a write noted 3.0 reads 2.00 MB; no write noted"), "{text}");
        assert!(text.contains("23.00 MB: alone in its pages 20.0 hashes 15.00 MB, 0.00 found changed (0.00 MB), 5.0 left out (4.00 MB);"), "{text}");
        assert!(text.contains("pages in the books alone 10.0 hashes 8.00 MB, 1.00 found changed (0.50 MB);"), "{text}");
        assert!(text.contains("since the start: 0 (MUST BE 0"), "{text}");
    }
}
