//! `DILIH_DUE_INDEX` (live; off by default; `1` on, `verify` both ways).
//! Rewritten from Darner's `DARNER_DUE_INDEX` (tyr0nsur/Darner, GPL-3.0,
//! `DueBuckets` in its `descriptor/host.rs`).
//!
//! Each texture pass asks the texture queue for the slots due
//! ([`TextureQueue::due_and_census`]), under the lock every descriptor write
//! of the title's recording threads takes. The queue holds 25,000-33,000
//! slots and the plain answer walks all of them, though most are not due.
//! The index keeps the queue's entries by (due frame, slot), so the answer
//! walks only those due, and keeps the census's frame-free counts as entries
//! change. Darner, RTX 3060 A/B: the lock held taking the slots due, per 5 s,
//! 75 -> 41 ms median; longest frame 640 -> 269 ms.
//!
//! **Live.** `slots` stays the queue's truth. The index exists only while the
//! switch is on: the first pass that finds it on builds it from `slots` under
//! the queue's lock (once, a few ms for 30,000 entries); the first that finds
//! it off drops it. While it exists every change of an entry goes through
//! [`TextureQueue::put`], [`TextureQueue::take_out`] or
//! [`TextureQueue::update`], which keep it, under the same lock. So at any
//! moment the index and the walk of `slots` give the same slots and the same
//! census, and the switch only chooses which of them answers; the order a
//! pass serves is made by [`super::Due::order`] from the write numbers
//! (unique), not from the order the slots were found in. A change between
//! frames, or between two passes of one frame, is no harm.
//!
//! `verify`: the index answers, and the walk is made too and compared; the
//! passes whose answers differ are counted in the line (must be 0).
//!
//! Line every 5 s (with the frame lines) once the switch was on in the run:
//! entries and due slots per pass, and ms a pass taking the slots due (under
//! the lock) by the index and by the full walk.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use super::{Due, TextureQueue, Waiting};

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_DUE_INDEX", |v| match v.map(str::trim) {
    Some("1") => 1,
    Some("verify") => 2,
    _ => 0,
});

/// 0 off, 1 on, 2 verify.
pub(super) fn mode() -> u64 {
    SWITCH.get()
}

/// Whether the switch was on at a pass in this run (the line is shown from
/// then on, so stretches with it off give the walk's time).
static EVER: AtomicBool = AtomicBool::new(false);

/// Since the last line: passes, entries, slots due, ns and passes by the
/// index, ns and passes by the walk, verify passes whose answers differed.
static STATS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// What a due entry gives the pass and the census.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Item {
    write: u64,
    written: u64,
    /// Looked at before ([`Due::again`]).
    again: bool,
}

/// The queue's entries by (due frame, slot), and the census's counts that
/// do not depend on the frame: waiting for their memory (looked at, nothing
/// uploaded), uploaded in part.
#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct DueIndex {
    by_due: BTreeMap<(u64, u32), Item>,
    counts: [u64; 2],
}

/// Which of [`DueIndex::counts`] an entry adds to (census `c[2]`, `c[3]`).
fn kind(w: &Waiting) -> Option<usize> {
    if w.mapped > 0 {
        Some(1)
    } else if w.looks > 0 {
        Some(0)
    } else {
        None
    }
}

impl DueIndex {
    fn build(slots: &BTreeMap<u32, Waiting>) -> Self {
        let mut ix = DueIndex::default();
        for (&index, w) in slots {
            ix.add(index, w);
        }
        ix
    }

    pub(super) fn add(&mut self, index: u32, w: &Waiting) {
        let item = Item { write: w.write, written: w.written, again: w.looks > 0 || w.mapped > 0 };
        self.by_due.insert((w.due, index), item);
        if let Some(k) = kind(w) {
            self.counts[k] += 1;
        }
    }

    pub(super) fn remove(&mut self, index: u32, w: &Waiting) {
        self.by_due.remove(&(w.due, index));
        if let Some(k) = kind(w) {
            self.counts[k] -= 1;
        }
    }

    /// As [`TextureQueue::scan_due_and_census`], for a queue of `len` slots.
    fn due_and_census(&self, frame: u64, len: usize) -> (Due, [u64; 5]) {
        let mut due = Due::default();
        let mut c = [len as u64, 0, self.counts[0], self.counts[1], 0];
        for (&(_, index), it) in self.by_due.range(..=(frame, u32::MAX)) {
            c[1] += 1;
            c[4] = c[4].max(frame.saturating_sub(it.written));
            let class = if it.again { &mut due.again } else { &mut due.fresh };
            class.push((index, it.write));
        }
        (due, c)
    }
}

impl TextureQueue {
    /// Builds the index if `mode` is on and there is none, drops it if off.
    pub(super) fn sync_due_index(&mut self, mode: u64) {
        match (mode != 0, self.due_index.is_some()) {
            (true, false) => {
                self.due_index = Some(DueIndex::build(&self.slots));
                EVER.store(true, Relaxed);
            }
            (false, true) => self.due_index = None,
            _ => {}
        }
    }

    /// Changes slot `index`'s entry by `f` if it is still the write `write`
    /// (the pass was handed), keeping the index; whether it was.
    pub(super) fn update(&mut self, index: u32, write: u64, f: impl FnOnce(&mut Waiting)) -> bool {
        let Some(w) = self.slots.get_mut(&index).filter(|w| w.write == write) else {
            return false;
        };
        let old = *w;
        f(w);
        if let Some(ix) = &mut self.due_index
            && *w != old
        {
            ix.remove(index, &old);
            ix.add(index, w);
        }
        true
    }

    /// [`TextureQueue::due`]'s slots, not in order yet, and
    /// [`TextureQueue::census`], in one look: by the index while there is
    /// one, else by the walk of every entry.
    pub(super) fn due_and_census(&self, frame: u64) -> (Due, [u64; 5]) {
        match &self.due_index {
            Some(ix) => ix.due_and_census(frame, self.slots.len()),
            None => self.scan_due_and_census(frame),
        }
    }

    /// [`TextureQueue::due_and_census`], timed for the line; with `mode`
    /// verify the walk is made too and compared.
    pub(super) fn timed_due_and_census(&self, frame: u64, mode: u64) -> (Due, [u64; 5]) {
        let at = Instant::now();
        let (due, c) = self.due_and_census(frame);
        note(self.due_index.is_some(), at, &c);
        if mode == 2 && self.due_index.is_some() {
            let at = Instant::now();
            let (walk, wc) = self.scan_due_and_census(frame);
            STATS[5].fetch_add(at.elapsed().as_nanos() as u64, Relaxed);
            STATS[6].fetch_add(1, Relaxed);
            if wc != c || !same(&due, &walk) {
                STATS[7].fetch_add(1, Relaxed);
            }
        }
        (due, c)
    }
}

/// A pass's answer taken `by_index` (else by the walk) since `at`.
pub(super) fn note(by_index: bool, at: Instant, c: &[u64; 5]) {
    let ns = at.elapsed().as_nanos() as u64;
    STATS[0].fetch_add(1, Relaxed);
    STATS[1].fetch_add(c[0], Relaxed);
    STATS[2].fetch_add(c[1], Relaxed);
    let k = if by_index { 3 } else { 5 };
    STATS[k].fetch_add(ns, Relaxed);
    STATS[k + 1].fetch_add(1, Relaxed);
}

/// Whether two answers hold the same slots in the same classes.
fn same(a: &Due, b: &Due) -> bool {
    let sorted = |v: &[(u32, u64)]| {
        let mut v = v.to_vec();
        v.sort_unstable();
        v
    };
    sorted(&a.again) == sorted(&b.again) && sorted(&a.fresh) == sorted(&b.fresh)
}

/// For the frame lines.
pub(crate) fn line() {
    let mode = mode();
    if mode == 0 && !EVER.load(Relaxed) {
        return;
    }
    let v: [u64; 8] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed));
    let per = |sum: u64, n: u64| sum as f64 / n.max(1) as f64;
    tracing::info!(
        "due index (DILIH_DUE_INDEX={}) per texture pass: {:.0} entries, {:.0} due; taking the slots due {:.3} ms by the index ({} passes), {:.3} ms by the full walk ({} passes); verify, passes whose answers differed: {} (must be 0)",
        ["0", "1", "verify"][mode.min(2) as usize],
        per(v[1], v[0]),
        per(v[2], v[0]),
        per(v[3], v[4]) / 1e6,
        v[4],
        per(v[5], v[6]) / 1e6,
        v[6],
        v[7],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small random number source (xorshift).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    /// Over random writes, looks, holds, uploads and removals, the index
    /// answers as the walk of every entry (same slots, classes, order once
    /// ordered, census), and equals one built anew from the entries.
    #[test]
    fn the_index_answers_as_the_walk() {
        for seed in 1..=8u64 {
            let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ seed);
            let mut q = TextureQueue::default();
            q.sync_due_index(1);
            let mut frame = 0u64;
            for step in 0..3000 {
                frame += rng.next(3);
                let index = rng.next(64) as u32;
                let write = q.slots.get(&index).map_or(0, |w| w.write);
                let write = if rng.next(10) == 0 { write + 1 } else { write };
                match rng.next(11) {
                    0 | 1 => q.written(index, frame, frame + rng.next(8), rng.next(4) == 0),
                    2 => q.changed(index, frame, frame + rng.next(8)),
                    3 => q.later(index, write, frame, 1 + rng.next(64)),
                    4 => {
                        q.away(index, write, frame, 1 + rng.next(64), rng.next(2) == 0);
                    }
                    5 => q.hold(index, write, frame + rng.next(30)),
                    6 => {
                        q.room(frame);
                    }
                    7 => q.partly(index, write, frame + rng.next(8), rng.next(3) * 4096),
                    8 => q.recheck(index, write, frame + rng.next(8), (0x1000, 4096), 1 + rng.next(9), rng.next(3) as u8, frame),
                    9 => q.done(index, write),
                    _ => q.remove(index),
                }
                // Turned off and on again now and then: rebuilt from the entries.
                if step % 997 == 0 {
                    q.sync_due_index(0);
                    assert!(q.due_index.is_none());
                    q.sync_due_index(2);
                }
                assert_eq!(q.due_index.as_ref(), Some(&DueIndex::build(&q.slots)));
                for at in [frame.saturating_sub(5), frame, frame + 3, frame + 40, u64::MAX] {
                    let (ix, c) = q.due_and_census(at);
                    let (walk, wc) = q.scan_due_and_census(at);
                    assert_eq!(c, wc);
                    assert_eq!(c, q.census(at));
                    assert!(same(&ix, &walk));
                    assert_eq!(ix.order(50), q.due(at, 50));
                }
            }
        }
    }

    #[test]
    fn mode_reads_1_and_verify() {
        crate::live::set_for_test("DILIH_DUE_INDEX", None);
        assert_eq!(mode(), 0);
        crate::live::set_for_test("DILIH_DUE_INDEX", Some("1"));
        assert_eq!(mode(), 1);
        crate::live::set_for_test("DILIH_DUE_INDEX", Some("verify"));
        assert_eq!(mode(), 2);
        crate::live::set_for_test("DILIH_DUE_INDEX", None);
        assert_eq!(mode(), 0);
    }
}
