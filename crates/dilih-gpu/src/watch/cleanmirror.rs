//! (`DILIH_CLEAN_MIRROR=1|verify`, live; off unless set) What an asking made clean is published
//! ([`super::publish`]), and a guarded range found clean ([`super::guard`]'s first look), with no
//! guards' lock: from mirrors of the guards' clean and placeholder sets. Ported from Darner
//! (`CLEAN_BITS`/`HELD_BITS`, commits 2742202 and 0e6fd99).
//!
//! **Why.** Both took the guards' lock alone once per asking: thousands of times a frame on the
//! submitting thread and the translating threads, behind every other taker of the lock, the
//! title's threads in write faults among them (AO207: `guard` 0.39 ms with what it calls on the
//! submitting thread, and the lock's waits on every thread).
//!
//! **The mirrors.** [`super::CLEAN_BITS`] and [`super::HELD_BITS`] are set and cleared with the
//! guards' `clean` and `held` sets, by whoever changes those (in every mode, so the switch can come
//! on at any time), right after the set's own bit. A block taken out of either is unpublished
//! there too when it is in neither now, and then waits for any lock-free publisher at that block's
//! word ([`drain`]).
//!
//! **Why no write is missed.** Everything that makes a block writable (a fault opening it, a
//! change of mapping, `unguard`, a kernel read into it) first takes it out of the clean (or
//! placeholder) set, or sets its `BESIDE` or `LOOSE` bit, then clears its published bit, and only
//! then changes its protection. All these bits are changed and read sequentially consistent.
//! - *Publishing:* a publisher writes the word of blocks it is at into its slot first, then
//!   publishes a block only if its mirror bit is set and it is not loose or beside; after setting
//!   the published bit those are looked at again and the bit cleared if one changed; then it bumps
//!   its slot's count. An opener clears the mirror bit, then the published bit, then waits for
//!   every slot at that word to move on (count bumped or word changed): a publisher that read the
//!   mirror before the clear has then looked again (and seen it cleared), or set its bit before
//!   the opener's clear of it; one whose slot did not show the word read the mirror after the
//!   clear. So no published bit is set on a block once it can be written. (Darner's port has no
//!   wait: a publisher held up between its look and its set could leave the bit on for a moment on
//!   a block already writable.)
//! - *The first look of `guard`:* the mirror is read before `LOOSE` and `BESIDE`. A block whose
//!   clean bit was read set was not writable at that read (it is taken out before it can be
//!   written): a write after it is after the answer. A loose opening sets `LOOSE` before the
//!   block is writable, and keeps `BESIDE` set past its settling (which clears the clean bit and
//!   then `LOOSE`): read after the clean bit, one of them shows it.
//!
//! **`=verify`.** Both as with `1`, and after, under the lock alone: whether the mirrors equal the
//! sets over the range (**must be 0** apart: nothing changes them without the lock alone but the
//! port guard's faults, which hold it shared), and for what was found clean or published,
//! whether the locked rule says so too. A difference there is a change in between (a fault after
//! the answer) or a bug: counted, said at most 16 times.
//!
//! Live: read once per publishing and per guard's first look.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::OnceLock;
use std::time::Instant;

use super::{BESIDE, CLEAN_BITS, HELD_BITS, LOOSE, LOOSE_TOLD, PUBLISHED, guards, in_word};

pub(super) const OFF: u64 = 0;
pub(super) const ON: u64 = 1;
pub(super) const VERIFY: u64 = 2;

fn read(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        Some("1") => ON,
        Some("verify") => VERIFY,
        _ => OFF,
    }
}

static S: crate::live::Switch = crate::live::Switch::new("DILIH_CLEAN_MIRROR", read);

pub(super) fn mode() -> u64 {
    S.get()
}

/// A publishing thread's slot: the word of blocks it is publishing now ([`NONE`]: none), and a
/// count bumped after each block's second look.
#[repr(align(64))]
struct Slot {
    word: AtomicUsize,
    seq: AtomicU64,
}

const NONE: usize = usize::MAX;
/// (One bit each in [`FREE`].)
const SLOTS: usize = 64;
static SLOT: [Slot; SLOTS] = [const { Slot { word: AtomicUsize::new(NONE), seq: AtomicU64::new(0) } }; SLOTS];
/// Publishings under way: openers look at the slots only when there is one.
static PUBLISHING: AtomicU64 = AtomicU64::new(0);
/// The slots no thread holds, a bit each.
static FREE: AtomicU64 = AtomicU64::new(u64::MAX);

/// A thread's slot, given back when the thread ends.
struct Mine(usize);

impl Mine {
    fn take() -> Mine {
        let mut free = FREE.load(Relaxed);
        while free != 0 {
            let i = free.trailing_zeros() as usize;
            match FREE.compare_exchange_weak(free, free & !(1 << i), SeqCst, Relaxed) {
                Ok(_) => return Mine(i),
                Err(now) => free = now,
            }
        }
        Mine(SLOTS)
    }
}

impl Drop for Mine {
    fn drop(&mut self) {
        if self.0 < SLOTS {
            FREE.fetch_or(1 << self.0, SeqCst);
        }
    }
}

thread_local! {
    /// This thread's slot (taken at its first publishing; [`SLOTS`]: none was free, it publishes
    /// under the lock).
    static MINE: Mine = Mine::take();
}

/// An opener cleared `block`'s mirror bit and then its published bit: until no lock-free
/// publisher that may have read the mirror before that clear is still at that block's word (so
/// none sets a published bit on it once it is writable). Each publisher is waited for at most
/// one block of its own.
pub(super) fn drain(block: usize) {
    if PUBLISHING.load(SeqCst) == 0 {
        return;
    }
    let word = block / 64;
    for slot in &SLOT {
        if slot.word.load(SeqCst) != word {
            continue;
        }
        let seq = slot.seq.load(SeqCst);
        count(C_DRAINS, 1);
        let mut spins = 0u32;
        while slot.word.load(SeqCst) == word && slot.seq.load(SeqCst) == seq {
            spins += 1;
            if spins < 256 {
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
    }
}

/// Mirror words: whether a block is clean or a known placeholder.
fn clean_or_held(word: usize) -> u64 {
    CLEAN_BITS.word(word) | HELD_BITS.word(word)
}

/// Loose or beside: written whatever the notes say.
fn unsure(word: usize) -> u64 {
    // (`DILIH_GUARDS_FAST`) Blocks an asking is arming or fixing are taken for written too.
    LOOSE.word(word) | LOOSE_TOLD.word(word) | BESIDE.word(word) | super::guardsfast::unsure(word)
}

/// [`super::publish`] with no lock; `false` (nothing done) if this thread has no slot.
pub(super) fn publish(pages: &[usize]) -> bool {
    let mine = MINE.try_with(|m| m.0).unwrap_or(SLOTS);
    let Some(slot) = SLOT.get(mine) else {
        return false;
    };
    PUBLISHING.fetch_add(1, SeqCst);
    let mut set = 0;
    for &page in pages {
        let (word, bit) = (page / 64, 1u64 << (page % 64));
        if slot.word.load(Relaxed) != word {
            slot.word.store(word, SeqCst);
        }
        if clean_or_held(word) & !unsure(word) & bit != 0 {
            PUBLISHED.set(page);
            // (Opened, taken loose or put beside since the look: its bit goes again.)
            if clean_or_held(word) & !unsure(word) & bit == 0 {
                PUBLISHED.clear(page);
            } else {
                set += 1;
            }
        }
        slot.seq.fetch_add(1, SeqCst);
    }
    slot.word.store(NONE, SeqCst);
    PUBLISHING.fetch_sub(1, SeqCst);
    count(C_PUBLISHED, set);
    if mode() == VERIFY {
        verify_published(pages);
    }
    line_if_due();
    true
}

/// [`super::guard`]'s first look with no lock: whether every block of `[first, last)` is clean
/// and none loose or beside (nothing written, mapped or new since the range was last taken).
pub(super) fn clean(first: usize, last: usize) -> bool {
    let words = first / 64..last.div_ceil(64);
    // The clean bits first, then the others (the order the argument above needs).
    let all = words.clone().all(|word| {
        let mask = in_word(word * 64, first, last);
        CLEAN_BITS.word(word) & mask == mask
    });
    let clean = all && words.clone().all(|word| unsure(word) & in_word(word * 64, first, last) == 0);
    count(if clean { C_CLEAN } else { C_NOT_CLEAN }, 1);
    if clean && mode() == VERIFY {
        verify_clean(first, last);
    }
    clean
}

/// Calls that published, blocks published, first looks clean, not clean, openers that waited
/// for publishing; verify: mirror words apart from the sets (must be 0), published or clean
/// blocks the locked rule did not agree with (a fault since, or a bug).
const C_PUBLISHES: usize = 0;
const C_PUBLISHED: usize = 1;
const C_CLEAN: usize = 2;
const C_NOT_CLEAN: usize = 3;
const C_DRAINS: usize = 4;
const C_V_MIRROR: usize = 5;
const C_V_DISAGREE: usize = 6;
const COUNTS_N: usize = 7;
static COUNTS: [AtomicU64; COUNTS_N] = [const { AtomicU64::new(0) }; COUNTS_N];
static MIRROR_EVER: AtomicU64 = AtomicU64::new(0);
static DISAGREE_EVER: AtomicU64 = AtomicU64::new(0);

fn count(i: usize, n: u64) {
    COUNTS[i].fetch_add(n, Relaxed);
}

/// (Verify) Under the lock alone: the mirrors against the sets over `[first, last)`.
fn mirror_apart(g: &super::Guards, first: usize, last: usize) -> u64 {
    (first / 64..last.div_ceil(64))
        .filter(|&word| {
            let mask = in_word(word * 64, first, last);
            (CLEAN_BITS.word(word) ^ g.clean.word(word)) & mask != 0 || (HELD_BITS.word(word) ^ g.held.word(word)) & mask != 0
        })
        .count() as u64
}

fn said(what: &str, n: u64, ever: &AtomicU64) {
    count(if what == "mirror" { C_V_MIRROR } else { C_V_DISAGREE }, n);
    if n > 0 && ever.fetch_add(n, Relaxed) < 16 {
        tracing::warn!(n, what, "DILIH_CLEAN_MIRROR=verify: the lock-free answer and the locked one differ (mirror: MUST NOT HAPPEN; else a fault since, or a bug)");
    }
}

fn verify_published(pages: &[usize]) {
    count(C_PUBLISHES, 1);
    let Some((&lo, &hi)) = pages.iter().min().zip(pages.iter().max()) else {
        return;
    };
    let g = guards();
    said("mirror", mirror_apart(&g, lo, hi + 1), &MIRROR_EVER);
    let stale = pages.iter().filter(|&&p| PUBLISHED.any(p, p + 1) && !(g.clean.contains(p) || g.held.contains(p))).count();
    said("published", stale as u64, &DISAGREE_EVER);
}

fn verify_clean(first: usize, last: usize) {
    let g = guards();
    said("mirror", mirror_apart(&g, first, last), &MIRROR_EVER);
    let locked =
        g.clean.all(first, last) && !BESIDE.any(first, last) && !super::loose_unsettled(first, last) && !super::guardsfast::any(first, last);
    said("clean", u64::from(!locked), &DISAGREE_EVER);
}

/// Mirror words found apart from the sets, since the start (for tests).
#[cfg(test)]
pub(super) fn mirror_ever() -> u64 {
    MIRROR_EVER.load(Relaxed)
}

/// The blocks of a word set in `bits`: for tests.
#[cfg(test)]
fn blocks(word: usize, bits: u64) -> Vec<usize> {
    super::BitsOf(bits).map(|b| word * 64 + b).collect()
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
    let c: [u64; COUNTS_N] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    if due == 0 || frames == 0 {
        return;
    }
    let n = |v: u64| v as f64 / frames as f64;
    tracing::info!(
        "lock-free publish (DILIH_CLEAN_MIRROR={}), per frame over 5 s: {:.0} blocks published; guard first looks {:.0} clean, {:.0} not; \
         {:.1} openers waited for publishing; verify: {:.1} publishings checked, {:.1} mirror words apart ({} since the start; MUST BE 0), \
         {:.1} answers the locked rule did not agree with ({} since the start)",
        if S.get() == VERIFY { "verify" } else { "1" },
        n(c[C_PUBLISHED]),
        n(c[C_CLEAN]),
        n(c[C_NOT_CLEAN]),
        n(c[C_DRAINS]),
        n(c[C_PUBLISHES]),
        n(c[C_V_MIRROR]),
        MIRROR_EVER.load(Relaxed),
        n(c[C_V_DISAGREE]),
        DISAGREE_EVER.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_read_as_modes() {
        assert_eq!(read(None), OFF);
        assert_eq!(read(Some("1")), ON);
        assert_eq!(read(Some("verify")), VERIFY);
        assert_eq!(read(Some("2")), OFF);
    }

    /// Blocks far from any memory a test maps: only this test's bits there.
    const AT: usize = (1 << 46) / super::super::BLOCK;

    #[test]
    fn only_clean_or_held_blocks_not_loose_or_beside_are_published() {
        let b = AT + 3 * 64;
        CLEAN_BITS.set(b);
        HELD_BITS.set(b + 1);
        CLEAN_BITS.set(b + 2);
        BESIDE.set(b + 2);
        CLEAN_BITS.set(b + 3);
        LOOSE.set(b + 3);
        publish(&[b, b + 1, b + 2, b + 3, b + 4]);
        assert_eq!(blocks(b / 64, PUBLISHED.word(b / 64)), [b, b + 1]);
        assert_eq!(PUBLISHING.load(SeqCst), 0);
        // A first look: clean only where every block is, and none beside or loose.
        assert!(clean(b, b + 1));
        assert!(!clean(b, b + 2), "a placeholder is not clean");
        assert!(!clean(b + 2, b + 3), "beside");
        assert!(!clean(b + 3, b + 4), "loose");
        for x in b..b + 5 {
            for bits in [&CLEAN_BITS, &HELD_BITS, &BESIDE, &LOOSE, &PUBLISHED] {
                bits.clear(x);
            }
        }
    }

    #[test]
    fn a_mirrored_set_unpublishes_what_leaves_both() {
        let b = AT + 7 * 64;
        let clean = super::super::Blocks::mirrored(&CLEAN_BITS);
        let held = super::super::Blocks::mirrored(&HELD_BITS);
        assert!(clean.insert(b) && held.insert(b));
        assert!(CLEAN_BITS.any(b, b + 1) && HELD_BITS.any(b, b + 1));
        PUBLISHED.set(b);
        assert!(clean.remove(b));
        assert!(PUBLISHED.any(b, b + 1), "still a placeholder: stays");
        assert!(held.remove(b));
        assert!(!CLEAN_BITS.any(b, b + 1) && !HELD_BITS.any(b, b + 1));
        assert!(!PUBLISHED.any(b, b + 1), "in neither: unpublished");
    }

    /// Openers and lock-free publishers at once: once an opener's remove returns, the block is
    /// never published (what makes it writable comes after).
    #[test]
    fn no_block_stays_published_after_its_opener_returns() {
        use std::sync::atomic::AtomicBool;
        let b = AT + 11 * 64;
        let clean = super::super::Blocks::mirrored(&CLEAN_BITS);
        let stop = AtomicBool::new(false);
        let bad = AtomicU64::new(0);
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| {
                    while !stop.load(Relaxed) {
                        publish(&[b, b + 1]);
                    }
                });
            }
            for _ in 0..20_000 {
                clean.insert(b);
                clean.insert(b + 1);
                std::hint::spin_loop();
                clean.remove(b);
                // "Writable" from here: never published.
                if PUBLISHED.any(b, b + 1) {
                    bad.fetch_add(1, Relaxed);
                }
                clean.remove(b + 1);
                if PUBLISHED.any(b, b + 2) {
                    bad.fetch_add(1, Relaxed);
                }
            }
            stop.store(true, Relaxed);
        });
        assert_eq!(bad.load(Relaxed), 0);
        for x in b..b + 2 {
            PUBLISHED.clear(x);
        }
    }
}
