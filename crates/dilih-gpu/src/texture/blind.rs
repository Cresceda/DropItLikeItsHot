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

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static S: crate::live::Switch = crate::live::Switch::new("DILIH_TEXTURE_BLIND_SKIP", crate::live::one);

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

/// Per class, since the last line: hashes, bytes, those that found the texture changed, their
/// bytes; then hashes left out and their bytes.
const FIELDS: usize = 6;
static N: [AtomicU64; CLASSES * FIELDS] = [const { AtomicU64::new(0) }; CLASSES * FIELDS];
/// Since the start: hashes of textures alone in their pages that found a change.
static ALONE_FOUND: AtomicU64 = AtomicU64::new(0);
/// Refreshes of textures a write was noted in (guarded or write-watched), and their bytes.
static WRITTEN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn add(c: Class, field: usize, bytes: usize) {
    N[c as usize * FIELDS + field].fetch_add(1, Relaxed);
    N[c as usize * FIELDS + field + 1].fetch_add(bytes as u64, Relaxed);
}

/// A texture of class `c` with no write noted is read and hashed.
pub(crate) fn hashed(c: Class, bytes: usize) {
    add(c, 0, bytes);
}

/// That hash found it changed.
pub(crate) fn found(c: Class, bytes: usize) {
    add(c, 2, bytes);
    if c == Class::Alone {
        ALONE_FOUND.fetch_add(1, Relaxed);
    }
}

/// Its hash was left out.
pub(crate) fn skipped(c: Class, bytes: usize) {
    add(c, 4, bytes);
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
    if let Some(text) = line_text(frames, &n, written, ALONE_FOUND.load(Relaxed), S.on()) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
