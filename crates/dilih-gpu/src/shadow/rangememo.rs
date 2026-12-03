//! A host copy's memo of ranges it took whole (`DILIH_RANGE_MEMO`; off by default).
//!
//! Ported from Tidewalk's `TIDEWALK_RANGE_MEMO` (l4zyL0bster/tidewalk, GPL-3.0-or-later),
//! rewritten for DILIH: the idea and its proof are theirs, the code, the verify mode and the
//! counts are ours.
//!
//! **What it is for.** `copied` notes a 64 KiB page only when a refresh held all of it (a page
//! held in part "stays stale for the rest"). A page of one of the title's big buffers whose
//! draws each read a few KB of it is therefore never noted, and is copied again at every
//! refresh of every range in it, written or not, unless the range lies in one of the copy's
//! two `ranged` slots (the last range taken whole and the longest). With hundreds of ranges of
//! a copy in a submission, other ranges take those two slots long before the next submission
//! asks for the same range again, so the look ([`super::Shadow::nothing_new`]) says "ask" for
//! want of a note (`DILIH_CLEAN_STAMP`'s note on `stamp_bytes_check`), and the refresh reads
//! the same partial pages again. In AO97 the submit thread's copies were 11-12 ms and
//! 32-33 MB a frame; the clean looks that found nothing were most of it.
//!
//! The memo is a third place for the slots' note: [`SLOTS`] slots per copy over 4 KiB, each
//! one range taken whole and the asking it was taken after, the slot picked by a hash of the
//! range's ends. A range asked for again finds itself in its own slot whatever other ranges
//! were taken in between. [`answer`] gives the larger of what the two slots say and what the
//! memo says, and everything that reads `ranged` reads that.
//!
//! **Switch.** `DILIH_RANGE_MEMO`: unset or `0` off (no slots are made, nothing is read or
//! counted); `1` on; `verify` fills and reads the memo but never uses its answer: every look
//! and refresh goes as with it off, and the memo's answer is compared with it. A refresh the
//! memo would have spared pages of compares those pages of the copy with title memory before
//! taking them (every 4th such refresh, 256 KiB at most each); bytes that differ with no later
//! title write to explain them are a disagreement (must be 0). The line every 5 s ([`line`])
//! gives what it found clean, what it kept from being read, the ranges it holds and an
//! estimate of the ms saved.
//!
//! **Why a remembered range never hides a later title write.**
//! 1. *What an entry says.* `(from, to, t)` is written only where the slots are
//!    (`Shadow::copy_stale`, `Shadow::take_stale`), after `take_all` returned and under the
//!    copy's `copied` lock, with `t` the asking that refresh worked from. Then every byte of
//!    `[from, to)` in the copy is title memory's as of asking `t` or later: each page was
//!    either taken by this refresh (read after asking `t`), or left because every write the
//!    journal held for it was at or below its note (`copied`, a slot, the memo), which by the
//!    same argument one refresh earlier means its bytes were current as of that note and
//!    nothing was noted since, up to `t`. This is the very claim the two `ranged` slots make;
//!    the memo is a further place to keep it, not a weaker one.
//! 2. *How an answer is used.* [`Memo::said`] gives `t` only if the stored range holds the
//!    whole range asked about, and readers use it only as `taken = max(copied, slots, memo)`
//!    per page: a page is current only if every write the journal holds for it is at or below
//!    `taken` (`watch::nothing_new`; `write > taken` in `copy_stale`). A torn read of a slot
//!    (a writer in it) says 0: not known, copied as before.
//! 3. *Every later change of the title's bytes gets a number above `t`.* Asking numbers only
//!    grow. A title CPU write after asking `t` sets the kernel's dirty bit or faults on a
//!    guard, and the next asking notes it with a number above `t`. Our own writes into title
//!    memory (copy-backs of what shaders wrote, landings) are noted with a new number once
//!    their bytes are in (`watch::landing`, `watch::landed_beside`). A mapping change opens the
//!    guards over it and takes its blocks' clean and published bits (`title_memory_remapped`,
//!    `title_memory_unmapping`, `title_memory_freed`), so the next asking reports them written,
//!    above `t`. Where neither an asking nor the bits cover a range, the look does not answer
//!    at all. So a later write `w` has `w > t`: the memo cannot lift `taken` to `w`, only
//!    `copied` can, and `copied` is raised only by a take after `w` (or `Shadow::landed`,
//!    which proves the same).
//! 4. *What shaders write.* While a submission may write a range (`pending`), the look says
//!    "ask" and the refresh goes around the range, before any note is read; what they wrote
//!    goes into title memory as in 3.
//! 5. *Age does not matter.* Nothing lowers a note (`copied` only rises; a slot is overwritten
//!    only by another refresh's entry, with the same proof, or forgotten), so an old entry is
//!    as good as a new one: the "longest" slot of `ranged` already lives as long. Forgetting
//!    copies as before. The memo goes with its copy: a copy made again at the same addresses
//!    (after an unmap, say) starts with an empty one.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};

use crate::watch::PAGE;

/// `DILIH_RANGE_MEMO` unset or `0`.
pub(super) const OFF: u8 = 0;
/// `DILIH_RANGE_MEMO=1`.
pub(super) const ON: u8 = 1;
/// `DILIH_RANGE_MEMO=verify`.
pub(super) const VERIFY: u8 = 2;

/// Slots of a copy's memo: 64 of 32 bytes, 2 KiB a copy (some 9 MB for 4,500 copies).
const SLOTS: usize = 64;

/// Copies of this many bytes or fewer get no memo: few ranges, which the two slots hold.
const SMALLEST: u64 = 4096;

/// (Tests) A mode set by the test, over the environment's (`u8::MAX`: none).
#[cfg(test)]
static FORCED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(u8::MAX);

/// The mode: [`OFF`], [`ON`] or [`VERIFY`], read once.
pub(super) fn mode() -> u8 {
    #[cfg(test)]
    {
        let forced = FORCED.load(Ordering::Relaxed);
        if forced != u8::MAX {
            return forced;
        }
    }
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let m = parse(std::env::var("DILIH_RANGE_MEMO").ok().as_deref());
        tracing::info!(mode = m, "memo of ranges copies took whole (DILIH_RANGE_MEMO: 0 off, 1 on, 2 verify)");
        m
    })
}

fn parse(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("1") => ON,
        Some("verify") => VERIFY,
        _ => OFF,
    }
}

/// The note a look or refresh uses: what the two `ranged` slots say (`slots`), raised to what
/// the memo says (`memo`) only with the memo on (with `verify` the memo is only compared).
#[inline]
pub(super) fn answer(slots: u64, memo: u64) -> u64 {
    if memo > slots && mode() == ON { memo } else { slots }
}

/// One slot: a range `[from, to)` taken whole after asking `at`, under a sequence count that
/// is odd while a writer is in it (`to == 0`: empty).
#[derive(Default)]
struct Slot {
    seq: AtomicU64,
    from: AtomicUsize,
    to: AtomicUsize,
    at: AtomicU64,
}

/// A copy's memo: [`SLOTS`] slots, or none (mode off, or a small copy). Read without a lock;
/// written where `ranged` is, under the copy's `copied` lock, which also keeps its writers one
/// at a time (a writer that finds another in its slot forgets its range instead).
pub(super) struct Memo(Box<[Slot]>);

impl Memo {
    /// The memo of a copy of `len` bytes.
    pub(super) fn new(len: u64) -> Memo {
        let n = if mode() != OFF && len > SMALLEST { SLOTS } else { 0 };
        if n != 0 {
            COPIES.fetch_add(1, Ordering::Relaxed);
        }
        Memo((0..n).map(|_| Slot::default()).collect())
    }

    /// The slot of `[from, to)`.
    fn slot(&self, from: usize, to: usize) -> Option<&Slot> {
        self.0.get(index(from, to, self.0.len())?)
    }

    /// The asking after which a range holding `[from, to)` was taken whole, as far as the memo
    /// knows (0: not known).
    #[inline]
    pub(super) fn said(&self, from: usize, to: usize) -> u64 {
        let Some(slot) = self.slot(from, to) else {
            return 0;
        };
        let seq = slot.seq.load(Ordering::Acquire);
        if seq & 1 != 0 {
            return 0;
        }
        let (a, b, at) = (slot.from.load(Ordering::Relaxed), slot.to.load(Ordering::Relaxed), slot.at.load(Ordering::Relaxed));
        fence(Ordering::Acquire);
        if slot.seq.load(Ordering::Relaxed) != seq || !(a <= from && to <= b) {
            return 0;
        }
        at
    }

    /// `[from, to)` is in the copy as of asking `now`, all of it (after its bytes are in).
    pub(super) fn remember(&self, from: usize, to: usize, now: u64) {
        let Some(slot) = self.slot(from, to) else {
            return;
        };
        let seq = slot.seq.load(Ordering::Relaxed);
        if seq & 1 != 0 || slot.seq.compare_exchange(seq, seq + 1, Ordering::Acquire, Ordering::Relaxed).is_err() {
            return;
        }
        fence(Ordering::Release);
        let was = slot.to.swap(to, Ordering::Relaxed);
        slot.from.store(from, Ordering::Relaxed);
        slot.at.store(now, Ordering::Relaxed);
        slot.seq.store(seq + 2, Ordering::Release);
        if was == 0 {
            HELD.fetch_add(1, Ordering::Relaxed);
        }
        count(C_REMEMBERED, 1);
    }
}

impl Drop for Memo {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        COPIES.fetch_sub(1, Ordering::Relaxed);
        let held = self.0.iter().filter(|s| s.to.load(Ordering::Relaxed) != 0).count() as u64;
        HELD.fetch_sub(held, Ordering::Relaxed);
    }
}

/// The slot of `[from, to)` among `slots` (a power of two; `None` for none).
fn index(from: usize, to: usize, slots: usize) -> Option<usize> {
    if slots == 0 {
        return None;
    }
    let h = (from as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (to as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    Some(((h ^ (h >> 29)) as usize) & (slots - 1))
}

// Counts since the last line.
/// Looks found clean with the memo's note above the slots' (on), and their bytes.
const C_RAISED: usize = 0;
const C_RAISED_BYTES: usize = 1;
/// Of those, rechecked with the slots alone (every 8th), and found to need the memo.
const C_SAMPLED: usize = 2;
const C_NEEDED: usize = 3;
/// Refreshes the memo spared pages of (on), or would have (verify), and those bytes.
const C_KEPT_REFRESHES: usize = 4;
const C_KEPT_BYTES: usize = 5;
/// Ranges written into the memo.
const C_REMEMBERED: usize = 6;
/// Every take of `copy_stale` (time, bytes) and every refresh that went there (time from its
/// asking): the rates the estimate uses.
const C_TAKE_NS: usize = 7;
const C_TAKE_BYTES: usize = 8;
const C_REFRESH_NS: usize = 9;
const C_REFRESHES: usize = 10;
/// (Verify) Pages compared and their bytes; disagreements, of them on copies shaders write;
/// differing pages a later title write explains; pages title memory could not be read of.
const C_V_PAGES: usize = 11;
const C_V_BYTES: usize = 12;
const C_V_DISAGREE: usize = 13;
const C_V_DISAGREE_WRITTEN: usize = 14;
const C_V_EXPLAINED: usize = 15;
const C_V_UNREAD: usize = 16;
/// (Verify) Looks the memo would have found clean, and their bytes.
const C_V_WOULD: usize = 17;
const C_V_WOULD_BYTES: usize = 18;
const COUNTS_N: usize = 19;

static COUNTS: [AtomicU64; COUNTS_N] = [const { AtomicU64::new(0) }; COUNTS_N];
/// Slots holding a range, and copies with a memo, now.
static HELD: AtomicU64 = AtomicU64::new(0);
static COPIES: AtomicU64 = AtomicU64::new(0);
/// Disagreements since the start.
static DISAGREED: AtomicU64 = AtomicU64::new(0);
/// (Tests) The copies a disagreement was found in.
#[cfg(test)]
static DISAGREED_IN: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

fn count(i: usize, n: u64) {
    COUNTS[i].fetch_add(n, Ordering::Relaxed);
}

/// A look ([`super::Shadow::nothing_new`]) of `bytes` found the range clean (`same`) or not,
/// with the slots' note `slots` and the memo's `memo`; `look(note)` looks again with another
/// note. Counted only where the memo's note is the higher.
pub(super) fn looked(same: bool, slots: u64, memo: u64, bytes: usize, look: impl FnOnce(u64) -> bool) {
    if memo <= slots {
        return;
    }
    match mode() {
        ON if same => {
            count(C_RAISED, 1);
            count(C_RAISED_BYTES, bytes as u64);
            // Whether the slots alone would have said so too (every 8th: a second look).
            static N: AtomicU64 = AtomicU64::new(0);
            if N.fetch_add(1, Ordering::Relaxed).is_multiple_of(8) {
                count(C_SAMPLED, 1);
                if !look(slots) {
                    count(C_NEEDED, 1);
                }
            }
        }
        VERIFY if !same => {
            if look(memo) {
                count(C_V_WOULD, 1);
                count(C_V_WOULD_BYTES, bytes as u64);
            }
        }
        _ => {}
    }
}

/// A refresh that went to `Shadow::copy_stale`, asked at `at`.
pub(super) fn refreshed(at: std::time::Instant) {
    if mode() == OFF {
        return;
    }
    count(C_REFRESH_NS, at.elapsed().as_nanos() as u64);
    count(C_REFRESHES, 1);
}

/// What the memo does in one `Shadow::copy_stale`: the pages it spares (or, with `verify`,
/// would spare), and with `verify` their bytes compared before the take.
pub(super) struct Kept {
    slots: u64,
    memo: u64,
    /// Bytes spared.
    bytes: usize,
    /// (Verify) Those pages' bytes in the range, to compare; then the ones that differed.
    pages: Vec<(usize, usize)>,
    differ: Vec<(usize, usize)>,
}

impl Kept {
    pub(super) fn new(slots: u64, memo: u64) -> Kept {
        Kept { slots, memo, bytes: 0, pages: Vec::new(), differ: Vec::new() }
    }

    /// Page `page` of the refresh of `[from, to)`: noted at `copied` as `cur`, last written at
    /// `write` (0: never). Noted if the memo's note leaves it while the slots' would take it.
    #[inline]
    pub(super) fn page(&mut self, page: usize, cur: u64, write: u64, from: usize, to: usize) {
        if self.memo <= self.slots {
            return;
        }
        let without = cur.max(self.slots);
        let with = without.max(self.memo);
        if with != 0 && write <= with && (without == 0 || write > without) {
            let (a, b) = ((page * PAGE).max(from), ((page + 1) * PAGE).min(to));
            self.bytes += b - a;
            if mode() == VERIFY {
                self.pages.push((a, b));
            }
        }
    }

    /// (Verify) Before the take: the pages the memo would have spared, title memory against the
    /// copy's CPU side (at `data`, title address `start`), if it can be read (`readable`).
    pub(super) fn compare(&mut self, start: usize, data: *const u8, readable: bool) {
        if self.pages.is_empty() {
            return;
        }
        static N: AtomicU64 = AtomicU64::new(0);
        let pages = std::mem::take(&mut self.pages);
        if !readable || data.is_null() || !(cfg!(test) || N.fetch_add(1, Ordering::Relaxed).is_multiple_of(4)) {
            return;
        }
        let mut left = 256usize << 10;
        let mut title = Vec::new();
        for (a, b) in pages {
            let b = b.min(a + left);
            if a >= b || a < start {
                break;
            }
            left -= b - a;
            title.resize(b - a, 0);
            if !crate::host::read_into(a as *const u8, &mut title) {
                count(C_V_UNREAD, 1);
                continue;
            }
            // SAFETY: inside the copy's CPU side (the page's bytes lie in the refreshed range,
            // inside the buffer, at or after `start`); read only, before the take.
            let held = unsafe { std::slice::from_raw_parts(data.add(a - start), b - a) };
            count(C_V_PAGES, 1);
            count(C_V_BYTES, (b - a) as u64);
            if held != &title[..] {
                self.differ.push((a, b));
            }
        }
    }

    /// The take began at `at` and took `bytes`.
    pub(super) fn took(&self, at: std::time::Instant, bytes: usize) {
        if mode() == OFF {
            return;
        }
        count(C_TAKE_NS, at.elapsed().as_nanos() as u64);
        count(C_TAKE_BYTES, bytes as u64);
        if self.bytes != 0 {
            count(C_KEPT_REFRESHES, 1);
            count(C_KEPT_BYTES, self.bytes as u64);
        }
    }

    /// (Verify) After the refresh, with no lock of the copy's held: of the pages that differed,
    /// those a title write after the refresh's asking `now` explains (asked again: written
    /// between that asking and the compare, which the next asking would have found anyway);
    /// the rest are disagreements. `id` names the copy, `written` whether shaders write it.
    pub(super) fn explain(self, id: u64, now: u64, written: bool) {
        for (a, b) in self.differ {
            let later = crate::watch::writes(a, b, true).is_some_and(|(_, w)| w.iter().any(|&(_, n)| n > now));
            if later {
                count(C_V_EXPLAINED, 1);
                continue;
            }
            count(C_V_DISAGREE, 1);
            if written {
                count(C_V_DISAGREE_WRITTEN, 1);
            }
            #[cfg(test)]
            DISAGREED_IN.lock().unwrap_or_else(|e| e.into_inner()).push(id);
            if DISAGREED.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    copy = id,
                    range = format_args!("{a:#x}..{b:#x}"),
                    asking = now,
                    shaders_write_it = written,
                    "the range memo would have left bytes of a copy that differ from title memory, with no title write since (DILIH_RANGE_MEMO=verify)"
                );
            }
        }
    }
}

/// The line every 5 s while the memo is on or verifying; `frames` since the last call (the
/// frame line's, every second).
pub(crate) fn line(frames: f64) {
    let mode = mode();
    if mode == OFF {
        return;
    }
    static WINDOW: std::sync::Mutex<Option<(std::time::Instant, f64)>> = std::sync::Mutex::new(None);
    let frames = {
        let mut w = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        let (since, n) = w.get_or_insert((std::time::Instant::now(), 0.0));
        *n += frames;
        if since.elapsed().as_secs() < 5 {
            return;
        }
        let n = n.max(1.0);
        *w = Some((std::time::Instant::now(), 0.0));
        n
    };
    let c: [u64; COUNTS_N] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    let held = [HELD.load(Ordering::Relaxed), COPIES.load(Ordering::Relaxed), DISAGREED.load(Ordering::Relaxed)];
    tracing::info!("{}", text(mode, &c, frames, held));
}

/// [`line`]'s text: counts `c` over `frames` frames; slots holding a range, copies with a memo,
/// disagreements since the start.
fn text(mode: u8, c: &[u64; COUNTS_N], frames: f64, [held, copies, disagreed]: [u64; 3]) -> String {
    let per = |i: usize| c[i] as f64 / frames;
    let mb = |i: usize| c[i] as f64 / 1e6 / frames;
    // Of the looks rechecked, the share the slots alone would have asked about (all of them
    // where none was rechecked).
    let needed = if c[C_SAMPLED] == 0 { 1.0 } else { c[C_NEEDED] as f64 / c[C_SAMPLED] as f64 };
    let refresh_us = if c[C_REFRESHES] == 0 { 0.0 } else { c[C_REFRESH_NS] as f64 / c[C_REFRESHES] as f64 / 1e3 };
    let take_gbs = if c[C_TAKE_NS] == 0 { 0.0 } else { c[C_TAKE_BYTES] as f64 / c[C_TAKE_NS] as f64 };
    let looks = if mode == ON { per(C_RAISED) * needed } else { per(C_V_WOULD) };
    let kept_ms = if take_gbs > 0.0 { mb(C_KEPT_BYTES) * 1e6 / take_gbs / 1e6 } else { 0.0 };
    let saved = looks * refresh_us / 1e3 + kept_ms;
    let estimate = format!(
        "~{saved:.2} ms a frame (estimate: {looks:.0} looks at {refresh_us:.0} us a refresh, the bytes at this run's {take_gbs:.2} GB/s of takes)"
    );
    let holds = format!("{:.0} ranges remembered a frame, {held} slots holding a range in {copies} copies", per(C_REMEMBERED));
    if mode == ON {
        format!(
            "range memo (DILIH_RANGE_MEMO=1), per frame over 5 s: {:.0} looks found clean by its note ({:.1} MB; of {} rechecked {:.0}% needed it), \
             {:.0} refreshes it spared {:.1} MB of; {holds}; saved {estimate}",
            per(C_RAISED),
            mb(C_RAISED_BYTES),
            c[C_SAMPLED],
            needed * 100.0,
            per(C_KEPT_REFRESHES),
            mb(C_KEPT_BYTES)
        )
    } else {
        format!(
            "range memo verify (DILIH_RANGE_MEMO=verify, its answers not used), over 5 s: compared {} pages ({:.1} MB) it would have spared, \
             {} disagreements ({} on copies shaders write; {disagreed} since the start; must be 0), {} differing pages a later title write explains, {} not readable; \
             per frame it would have found {:.0} looks clean ({:.1} MB) and spared {:.0} refreshes {:.1} MB; {holds}; it would save {estimate}",
            c[C_V_PAGES],
            c[C_V_BYTES] as f64 / 1e6,
            c[C_V_DISAGREE],
            c[C_V_DISAGREE_WRITTEN],
            c[C_V_EXPLAINED],
            c[C_V_UNREAD],
            per(C_V_WOULD),
            mb(C_V_WOULD_BYTES),
            per(C_KEPT_REFRESHES),
            mb(C_KEPT_BYTES)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::{PAGE, Shadow};
    use super::*;
    use std::sync::{Arc, Mutex, MutexGuard};
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

    /// The tests here one at a time, each with its mode; none after.
    static LOCK: Mutex<()> = Mutex::new(());
    struct Mode(#[allow(dead_code)] MutexGuard<'static, ()>);
    impl Mode {
        fn set(mode: u8) -> Mode {
            let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
            FORCED.store(mode, Ordering::Relaxed);
            Mode(lock)
        }
    }
    impl Drop for Mode {
        fn drop(&mut self) {
            FORCED.store(u8::MAX, Ordering::Relaxed);
        }
    }

    const PAGES: usize = 4;
    const LEN: usize = PAGES * PAGE;
    const MEM_WRITE_WATCH: u32 = 0x20_0000;

    /// Fresh write-watched title memory, all 1, and a copy of it never taken (neither is given
    /// back).
    fn copy() -> (Arc<Shadow>, usize, *mut u8) {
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
        (Shadow::unbacked(region as u64, data, LEN as u64, false), region, data)
    }

    /// Three ranges in parts of pages, none holding another, in slots of their own: A (in page
    /// 0), then B and C, each longer than the one before, so that after B and C the two
    /// `ranged` slots hold C and nothing holds A but the memo.
    fn ranges(region: usize) -> [(usize, usize); 3] {
        let mut shift = 0;
        loop {
            let a = (region + 100 + shift, region + 5000 + shift);
            let b = (region + PAGE + 100, region + 2 * PAGE + 200 + shift);
            let c = (region + 2 * PAGE + 300, region + 4 * PAGE - 10 - shift);
            let slot = |r: (usize, usize)| index(r.0, r.1, SLOTS);
            if slot(a) != slot(b) && slot(a) != slot(c) && slot(b) != slot(c) {
                return [a, b, c];
            }
            shift += 16;
        }
    }

    fn update(copy: &Shadow, (from, to): (usize, usize)) -> usize {
        copy.update(from, to - from)
    }

    /// The look under a standing asking (the submission's), as the submit thread makes it.
    fn clean(copy: &Shadow, region: usize, (from, to): (usize, usize)) -> bool {
        crate::watch::ask_once(&[(region, region + LEN)]);
        let clean = copy.nothing_new(from, to - from);
        crate::watch::ask_once_end();
        clean
    }

    fn write(at: usize, value: u8) {
        // SAFETY: the test's own memory.
        unsafe { (at as *mut u8).write_volatile(value) };
    }

    fn held(region: usize, data: *mut u8, at: usize) -> u8 {
        // SAFETY: the copy's own bytes.
        unsafe { data.add(at - region).read_volatile() }
    }

    #[test]
    fn the_switch_reads_0_1_and_verify() {
        assert_eq!(parse(None), OFF);
        assert_eq!(parse(Some("0")), OFF);
        assert_eq!(parse(Some(" 1 ")), ON);
        assert_eq!(parse(Some("verify")), VERIFY);
        assert_eq!(parse(Some("yes")), OFF);
    }

    /// Off, or for a small copy: no slots, nothing said or kept.
    #[test]
    fn off_there_are_no_slots() {
        let _mode = Mode::set(OFF);
        let memo = Memo::new(1 << 20);
        memo.remember(10, 20, 5);
        assert_eq!(memo.said(10, 20), 0);
        assert_eq!(answer(3, 9), 3);
        drop(_mode);
        let _mode = Mode::set(ON);
        assert!(Memo::new(SMALLEST).0.is_empty());
        assert_eq!(answer(3, 9), 9);
        assert_eq!(answer(9, 3), 9);
    }

    /// A slot answers for ranges inside the one it holds, and only those; a writer in the slot
    /// makes it say nothing; a later range of the same slot replaces it.
    #[test]
    fn a_slot_holds_one_range() {
        let _mode = Mode::set(ON);
        let memo = Memo::new(1 << 20);
        memo.remember(1000, 2000, 7);
        assert_eq!(memo.said(1000, 2000), 7);
        assert_eq!(memo.said(999, 2000), 0, "wider than the range");
        // A range inside it, if it hashes to the same slot (found by search).
        let inside = (1001..2000).map(|a| (a, 2000)).find(|&(a, b)| index(a, b, SLOTS) == index(1000, 2000, SLOTS)).unwrap();
        assert_eq!(memo.said(inside.0, inside.1), 7);
        let slot = memo.slot(1000, 2000).unwrap();
        slot.seq.fetch_add(1, Ordering::Relaxed);
        assert_eq!(memo.said(1000, 2000), 0, "a writer in the slot");
        memo.remember(1000, 2000, 9);
        assert_eq!(memo.said(1000, 2000), 0, "a second writer forgets");
        slot.seq.fetch_add(1, Ordering::Relaxed);
        assert_eq!(memo.said(1000, 2000), 7);
        let other = (3000..).map(|a| (a, a + 10)).find(|&(a, b)| index(a, b, SLOTS) == index(1000, 2000, SLOTS)).unwrap();
        memo.remember(other.0, other.1, 11);
        assert_eq!(memo.said(1000, 2000), 0, "replaced: forgotten");
        assert_eq!(memo.said(other.0, other.1), 11);
    }

    /// The plan's test: A taken whole, then B and C, which take both `ranged` slots; A again
    /// copies nothing and its look is clean with the memo, and is copied again without it.
    #[test]
    fn a_range_taken_whole_is_known_after_others_took_the_slots() {
        for mode in [ON, OFF] {
            let _mode = Mode::set(mode);
            let (copy, region, _) = copy();
            let [a, b, c] = ranges(region);
            assert_eq!(update(&copy, a), a.1 - a.0, "never taken: all of it");
            update(&copy, b);
            update(&copy, c);
            if mode == ON {
                assert_eq!(update(&copy, a), 0, "the memo knows A");
                assert!(clean(&copy, region, a));
            } else {
                assert!(!clean(&copy, region, a));
                assert_eq!(update(&copy, a), a.1 - a.0, "without the memo: copied again");
            }
        }
    }

    /// A write inside a remembered range is taken, by the look and the refresh alike; so is one
    /// in the same page beside it.
    #[test]
    fn a_write_inside_a_remembered_range_is_taken() {
        let _mode = Mode::set(ON);
        let (copy, region, data) = copy();
        let [a, b, c] = ranges(region);
        for r in [a, b, c, a] {
            update(&copy, r);
        }
        assert!(clean(&copy, region, a));
        write(a.0 + 40, 9);
        assert!(!clean(&copy, region, a), "written since: not clean");
        assert!(update(&copy, a) > 0);
        assert_eq!(held(region, data, a.0 + 40), 9);
        // Remembered again after the take; then a write in A's page outside A.
        update(&copy, b);
        update(&copy, c);
        assert_eq!(update(&copy, a), 0);
        write(a.1 + 100, 4);
        assert!(!clean(&copy, region, a), "a page of A was written");
        assert!(update(&copy, a) > 0);
    }

    /// What shaders write in a remembered range: the look asks while they may be writing it,
    /// and what the title writes after the copy-back is taken; what they wrote stays.
    #[test]
    fn gpu_writes_in_a_remembered_range() {
        let _mode = Mode::set(ON);
        let (copy, region, data) = copy();
        let [a, b, c] = ranges(region);
        for r in [a, b, c, a] {
            update(&copy, r);
        }
        assert!(clean(&copy, region, a));
        copy.writing(a.0, a.1 - a.0);
        super::super::take_snapshots();
        assert!(!clean(&copy, region, a), "shaders may be writing it");
        assert_eq!(update(&copy, a), 0, "the refresh goes around it");
        // The card's write into the copy, then its copy-back into title memory.
        // SAFETY: the copy's own bytes.
        unsafe { data.add(a.0 + 64 - region).write_volatile(0x5a) };
        copy.copy_back(a.0, a.1 - a.0);
        copy.copy_back_done(&[a]);
        // SAFETY: title memory of the test's own.
        assert_eq!(unsafe { ((a.0 + 64) as *const u8).read_volatile() }, 0x5a);
        // The title writes beside it, after the copy-back.
        write(a.0 + 200, 0x33);
        assert!(!clean(&copy, region, a));
        assert!(update(&copy, a) > 0);
        assert_eq!(held(region, data, a.0 + 200), 0x33);
        assert_eq!(held(region, data, a.0 + 64), 0x5a);
    }

    /// Verify: an answer the memo gets right is compared and agrees; a copy left stale on
    /// purpose (its bytes changed with no title write) is found, once, in this copy.
    #[test]
    fn verify_counts_what_the_memo_would_get_wrong() {
        let _mode = Mode::set(VERIFY);
        let (copy, region, data) = copy();
        let [a, b, c] = ranges(region);
        let pages = COUNTS[C_V_PAGES].load(Ordering::Relaxed);
        for r in [a, b, c] {
            update(&copy, r);
        }
        assert_eq!(update(&copy, a), a.1 - a.0, "verify uses the slots alone");
        assert!(COUNTS[C_V_PAGES].load(Ordering::Relaxed) > pages, "compared");
        let disagreed = |id: u64| DISAGREED_IN.lock().unwrap().iter().filter(|&&d| d == id).count();
        assert_eq!(disagreed(copy.id()), 0);
        // The copy's byte changed behind the memo's back.
        // SAFETY: the copy's own bytes.
        unsafe { data.add(a.0 + 8 - region).write_volatile(0xee) };
        update(&copy, b);
        update(&copy, c);
        update(&copy, a);
        assert_eq!(disagreed(copy.id()), 1);
        assert_eq!(held(region, data, a.0 + 8), 1, "taken all the same");
    }

    /// Title memory of view memory (a section, as xmem's physical pages), shown at `at` (or
    /// anywhere), told as the runtime tells it.
    mod views {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFileEx, PAGE_READWRITE, UnmapViewOfFile,
        };

        pub(super) fn section(len: usize, fill: u8) -> HANDLE {
            // SAFETY: a new pagefile section; filled through a view of its own, let go after.
            unsafe {
                let s = CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, len as u32, std::ptr::null());
                assert!(!s.is_null());
                let at = map(s, None, len).expect("a view");
                std::ptr::write_bytes(at as *mut u8, fill, len);
                unmap(at);
                s
            }
        }

        /// A view of `section` at `at` (or where the system puts it); `None` if the address is
        /// taken.
        pub(super) fn map(section: HANDLE, at: Option<usize>, len: usize) -> Option<usize> {
            // SAFETY: a view of our own section.
            let v = unsafe { MapViewOfFileEx(section, FILE_MAP_WRITE, 0, 0, len, at.unwrap_or(0) as *const _) };
            (!v.Value.is_null()).then_some(v.Value as usize)
        }

        pub(super) fn unmap(at: usize) {
            // SAFETY: a view of ours.
            unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut _ }) };
        }

        pub(super) fn close(section: HANDLE) {
            // SAFETY: our handle.
            unsafe { CloseHandle(section) };
        }
    }

    /// A copy of view memory at a view of `section`, its ranges A, B, C taken and A known by
    /// the memo alone. `None` where the guards do not run here.
    fn view_copy(section: windows_sys::Win32::Foundation::HANDLE) -> (Arc<Shadow>, usize, *mut u8, [(usize, usize); 3]) {
        let at = views::map(section, None, LEN).expect("a view");
        crate::title_memory_remapped(at, LEN);
        // SAFETY: a plain allocation.
        let data = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast::<u8>() };
        let copy = Shadow::unbacked(at as u64, data, LEN as u64, false);
        let [a, b, c] = ranges(at);
        for r in [a, b, c] {
            update(&copy, r);
        }
        assert_eq!(update(&copy, a), 0, "A known by the memo (guarded memory)");
        (copy, at, data, [a, b, c])
    }

    /// The runtime shows other pages at a remembered range's address: the refresh takes them.
    #[test]
    fn a_remap_under_a_remembered_range_is_taken() {
        let _mode = Mode::set(ON);
        let (one, two) = (views::section(LEN, 1), views::section(LEN, 2));
        let (copy, at, data, [a, ..]) = view_copy(one);
        crate::title_memory_unmapping(at, LEN);
        views::unmap(at);
        let Some(again) = views::map(two, Some(at), LEN) else {
            eprintln!("the address was taken meanwhile: not tested");
            return;
        };
        assert_eq!(again, at);
        crate::title_memory_remapped(at, LEN);
        assert!(update(&copy, a) > 0);
        assert_eq!(held(at, data, a.0 + 10), 2);
        crate::title_memory_unmapping(at, LEN);
        views::unmap(at);
        views::close(one);
        views::close(two);
    }

    /// The runtime unmaps a remembered range's pages, they change while they are not there
    /// (through another view), and the same pages are shown there again: the refresh takes
    /// them. A copy made again over the address starts with an empty memo.
    #[test]
    fn an_unmap_and_map_again_under_a_remembered_range_is_taken() {
        let _mode = Mode::set(ON);
        let one = views::section(LEN, 1);
        let (copy, at, data, [a, ..]) = view_copy(one);
        crate::title_memory_unmapping(at, LEN);
        views::unmap(at);
        let elsewhere = views::map(one, None, LEN).expect("a view");
        write(elsewhere + (a.0 - at) + 10, 7);
        views::unmap(elsewhere);
        let Some(again) = views::map(one, Some(at), LEN) else {
            eprintln!("the address was taken meanwhile: not tested");
            return;
        };
        assert_eq!(again, at);
        crate::title_memory_remapped(at, LEN);
        assert!(update(&copy, a) > 0);
        assert_eq!(held(at, data, a.0 + 10), 7);
        // SAFETY: a plain allocation.
        let fresh = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast::<u8>() };
        let new = Shadow::unbacked(at as u64, fresh, LEN as u64, false);
        assert_eq!(new.memo.said(a.0, a.1), 0, "a new copy knows nothing");
        crate::title_memory_unmapping(at, LEN);
        views::unmap(at);
        views::close(one);
    }

    #[test]
    fn the_line_says_what_it_saved_and_what_verify_found() {
        let mut c = [0u64; COUNTS_N];
        c[C_RAISED] = 1000;
        c[C_RAISED_BYTES] = 10_000_000;
        c[C_SAMPLED] = 10;
        c[C_NEEDED] = 5;
        c[C_KEPT_REFRESHES] = 100;
        c[C_KEPT_BYTES] = 20_000_000;
        c[C_REMEMBERED] = 300;
        c[C_TAKE_NS] = 10_000_000;
        c[C_TAKE_BYTES] = 20_000_000;
        c[C_REFRESH_NS] = 2_000_000;
        c[C_REFRESHES] = 1000;
        let on = text(ON, &c, 10.0, [500, 40, 0]);
        assert_eq!(
            on,
            "range memo (DILIH_RANGE_MEMO=1), per frame over 5 s: 100 looks found clean by its note (1.0 MB; of 10 rechecked 50% needed it), \
             10 refreshes it spared 2.0 MB of; 30 ranges remembered a frame, 500 slots holding a range in 40 copies; \
             saved ~1.10 ms a frame (estimate: 50 looks at 2 us a refresh, the bytes at this run's 2.00 GB/s of takes)"
        );
        c[C_V_PAGES] = 7;
        c[C_V_BYTES] = 70_000;
        c[C_V_DISAGREE] = 1;
        let verify = text(VERIFY, &c, 10.0, [500, 40, 3]);
        assert!(verify.contains("compared 7 pages (0.1 MB) it would have spared, 1 disagreements (0 on copies shaders write; 3 since the start; must be 0)"), "{verify}");
    }
}
