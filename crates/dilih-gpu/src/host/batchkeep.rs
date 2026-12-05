//! (`DILIH_BATCH_KEEP=1`, live; off by default; HotScarlett/HotDaduska's `VICTORY_BATCH_KEEP`,
//! its `Batch::reused`/`give_back`, after trustno1 19720fe) The submitting thread's last
//! [`Batch`], emptied, with the room its tables and lists grew to: every submission (38-42 a
//! frame in run AO207) made them anew, and they regrew (AO207, the submitting thread:
//! `finish_grow` 1.49 ms, `reserve_rehash` 0.4-0.8 ms a frame).
//!
//! Exact: every field is emptied or set as a new one's (the destructuring below names each, so
//! a field added to `Batch` does not build until it is said here how it is emptied). A batch
//! whose front refresh is still held (not joined) is not kept.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use super::Batch;

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_BATCH_KEEP", crate::live::one);

/// Since the start: submissions whose batch was the thread's kept one, and all; when the line
/// was last said (ms).
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Entries past which a container is let go of rather than kept (one odd submission).
const MOST: usize = 1 << 16;

thread_local! {
    static SPARE: Cell<Option<Batch>> = const { Cell::new(None) };
}

impl Batch {
    /// This thread's last one, emptied, or a new one.
    pub(super) fn reused() -> Batch {
        COUNTS[1].fetch_add(1, Ordering::Relaxed);
        if !SWITCH.on() {
            return Batch::default();
        }
        match SPARE.take() {
            Some(b) => {
                COUNTS[0].fetch_add(1, Ordering::Relaxed);
                b
            }
            None => Batch::default(),
        }
    }

    /// Emptied (the room kept) for the thread's next submission.
    pub(super) fn give_back(self) {
        if !SWITCH.on() {
            return;
        }
        let Batch {
            mut refreshes,
            mut index,
            mut textures,
            mut due,
            mut placed,
            mut fills,
            mut ahead,
            front: _,
            mut once,
            mut narrow_checks,
            mut runs,
            mut ahead_runs,
            front_task,
            mut owed,
            mut preludes,
            submission: _,
        } = self;
        if front_task.is_some() {
            return;
        }
        refreshes.clear();
        index.clear();
        textures.clear();
        due.clear();
        placed.clear();
        fills.clear();
        ahead.clear();
        once.clear();
        narrow_checks.clear();
        runs.clear();
        ahead_runs.clear();
        owed.clear();
        preludes.clear();
        if [refreshes.capacity(), index.capacity(), textures.capacity(), ahead.capacity(), once.capacity()].into_iter().any(|c| c > MOST) {
            return;
        }
        SPARE.set(Some(Batch {
            refreshes,
            index,
            textures,
            due,
            placed,
            fills,
            ahead,
            front: false,
            once,
            narrow_checks,
            runs,
            ahead_runs,
            front_task: None,
            owed,
            preludes,
            submission: 0,
        }));
    }
}

/// The line every 10 s while on (the submitting thread, once a submission).
pub(super) fn say() {
    if !SWITCH.on() {
        return;
    }
    let now = super::now_ms();
    let said = COUNTS[2].load(Ordering::Relaxed);
    if now >= said + 10_000 && COUNTS[2].compare_exchange(said, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        let [kept, all] = [0, 1].map(|i| COUNTS[i].load(Ordering::Relaxed));
        tracing::info!("submission batches kept (DILIH_BATCH_KEEP=1): since the start {kept} of {all} submissions took the thread's emptied last batch");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Off: a new one each time. On: the one given back, emptied, its room kept.
    #[test]
    fn a_kept_batch_comes_back_empty_with_its_room() {
        crate::live::set_for_test("DILIH_BATCH_KEEP", None);
        let mut b = Batch::reused();
        b.fills.extend((0..100).map(|i| (i, i, i)));
        b.give_back();
        assert_eq!(Batch::reused().fills.capacity(), 0, "off: nothing kept");
        crate::live::set_for_test("DILIH_BATCH_KEEP", Some("1"));
        let mut b = Batch::reused();
        b.fills.extend((0..100).map(|i| (i, i, i)));
        b.textures.insert(7, (1, 2));
        b.ahead.insert(3, (4, 5));
        b.once.insert(3, (4, 5));
        b.front = true;
        b.submission = 9;
        b.owed.push(1);
        b.give_back();
        let b = Batch::reused();
        assert!(b.fills.is_empty() && b.fills.capacity() >= 100, "emptied, room kept");
        assert!(b.textures.is_empty() && b.ahead.is_empty() && b.once.is_empty() && b.owed.is_empty());
        assert!(!b.front && b.submission == 0 && b.front_task.is_none());
        assert!(SPARE.take().is_none(), "taken: none left");
        crate::live::set_for_test("DILIH_BATCH_KEEP", None);
    }
}
