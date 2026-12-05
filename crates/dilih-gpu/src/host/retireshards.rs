//! (`DILIH_RETIRE_SHARDS=1`, live; off unless `1`) Retired objects kept in 16 queues, one per
//! group of threads, each in the order of the numbers they wait for.
//!
//! After Darner (tyr0nsur/Darner, `host.rs` `RETIRED: [Mutex<RetirementQueue>; 16]`,
//! `retired_shard()`, and the ordered fast path of `select_ready`).
//!
//! **Why.** Every retirement took the one `RETIRED` lock (20,000 resources a frame from the
//! translating and the title's threads: AO207 `retire_resource` 1.39 ms a frame on the translating
//! threads, and 76 % of all `lock_contended`), and every bury scanned a window of up to 16
//! submissions' entries for numbers pushed out of order (`burypace::select`, 2.8 ms a frame with
//! the bury on the relay thread).
//!
//! **What.** A thread pushes into its own queue (threads take queues in turn). An entry whose
//! number is below the last of its queue is put in its place (a thread's numbers rise but for a
//! submission starting between its two reads: one or two places from the end). So each queue is
//! in order and a bury takes the due prefix of each. Due objects are the same; only the order of
//! dropping them among queues differs. Nothing the card or a list names is due before.
//!
//! The queues are emptied at every bury whatever the switch says: what went in while it was on
//! is dropped after it goes off.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_RETIRE_SHARDS", crate::live::one);
/// (`DILIH_RETIRE_TAIL=1`, live; off unless `1`) An entry numbered below its queue's last takes
/// the last one's number and goes at the end: dropped a little later, never earlier, and no
/// memmove under the shard lock (AO288: `VecDeque::insert` 18.5 ms a frame of the translating
/// threads, 40 % of ~44k retirements a frame out of order).
static TAIL: crate::live::Switch = crate::live::Switch::new("DILIH_RETIRE_TAIL", crate::live::one);

const SHARDS: usize = 16;

/// Since the last line: pushes, of them put in their place (not at the end), buries' takings.
static N: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Whether retirements go to the queues (read per retirement).
pub(super) fn on() -> bool {
    SWITCH.on()
}

pub(super) struct Shards<T> {
    queues: [Mutex<VecDeque<(u64, T)>>; SHARDS],
}

impl<T> Shards<T> {
    pub(super) const fn new() -> Self {
        Shards { queues: [const { Mutex::new(VecDeque::new()) }; SHARDS] }
    }

    fn mine(&self) -> &Mutex<VecDeque<(u64, T)>> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        thread_local! {
            static INDEX: usize = NEXT.fetch_add(1, Relaxed) % SHARDS;
        }
        &self.queues[INDEX.with(|&i| i)]
    }

    /// `entry` into this thread's queue, in order.
    pub(super) fn push(&self, entry: (u64, T)) {
        let mut q = self.mine().lock().unwrap_or_else(|e| e.into_inner());
        insert(&mut q, entry);
    }

    /// Entries into this thread's queue under one lock.
    pub(super) fn push_all(&self, entries: impl Iterator<Item = (u64, T)>) {
        let mut q = self.mine().lock().unwrap_or_else(|e| e.into_inner());
        entries.for_each(|e| insert(&mut q, e));
    }

    /// Takes every entry numbered `finished` or lower into `done`.
    pub(super) fn take_due(&self, finished: u64, done: &mut Vec<(u64, T)>) {
        N[2].fetch_add(1, Relaxed);
        for q in &self.queues {
            let mut q = q.lock().unwrap_or_else(|e| e.into_inner());
            let n = q.partition_point(|(at, _)| *at <= finished);
            done.extend(q.drain(..n));
        }
    }
}

fn insert<T>(q: &mut VecDeque<(u64, T)>, entry: (u64, T)) {
    insert_with(q, entry, TAIL.on());
}

fn insert_with<T>(q: &mut VecDeque<(u64, T)>, mut entry: (u64, T), tail: bool) {
    N[0].fetch_add(1, Relaxed);
    let last = match q.back() {
        Some((at, _)) if *at > entry.0 => *at,
        _ => {
            q.push_back(entry);
            return;
        }
    };
    N[1].fetch_add(1, Relaxed);
    if tail {
        entry.0 = last;
        q.push_back(entry);
        return;
    }
    // After the equal ones: their order among themselves is kept.
    let at = q.partition_point(|(n, _)| *n <= entry.0);
    q.insert(at, entry);
}

fn line_text(n: [u64; 3], on: bool) -> Option<String> {
    let [pushed, placed, takings] = n;
    (pushed + takings > 0).then(|| {
        format!(
            "retired objects in 16 queues in order (DILIH_RETIRE_SHARDS={}, after Darner), last 5 s: {pushed} pushed, {placed} of them \
             put in their place, {takings} buries",
            u8::from(on)
        )
    })
}

/// Every 5 s, with the bury's line.
pub(super) fn line() {
    if let Some(text) = line_text(N.each_ref().map(|n| n.swap(0, Relaxed)), on()) {
        tracing::info!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queue_stays_in_order_and_a_bury_takes_exactly_what_is_due() {
        let shards: Shards<u32> = Shards::new();
        for (i, at) in [5u64, 6, 6, 4, 9, 7, 7, 3].into_iter().enumerate() {
            shards.push((at, i as u32));
        }
        shards.push_all([(8, 100), (2, 101)].into_iter());
        let mut done = Vec::new();
        shards.take_due(6, &mut done);
        let mut ats: Vec<u64> = done.iter().map(|d| d.0).collect();
        assert!(ats.windows(2).all(|w| w[0] <= w[1]), "{ats:?}");
        ats.sort_unstable();
        assert_eq!(ats, vec![2, 3, 4, 5, 6, 6]);
        // Equal numbers keep their order.
        let sixes: Vec<u32> = done.iter().filter(|d| d.0 == 6).map(|d| d.1).collect();
        assert_eq!(sixes, vec![1, 2]);
        done.clear();
        shards.take_due(100, &mut done);
        assert_eq!(done.iter().map(|d| d.0).collect::<Vec<_>>(), vec![7, 7, 8, 9]);
    }

    #[test]
    fn other_threads_push_into_other_queues_and_all_are_buried() {
        let shards: std::sync::Arc<Shards<u64>> = std::sync::Arc::new(Shards::new());
        let threads: Vec<_> = (0..8u64)
            .map(|t| {
                let s = shards.clone();
                std::thread::spawn(move || (0..1000u64).for_each(|i| s.push((i / 10 + t % 2, i))))
            })
            .collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        let mut done = Vec::new();
        shards.take_due(50, &mut done);
        assert!(done.iter().all(|d| d.0 <= 50));
        let first = done.len();
        shards.take_due(u64::MAX, &mut done);
        assert_eq!(done.len(), 8000);
        assert!(done[first..].iter().all(|d| d.0 > 50));
    }

    #[test]
    fn at_the_tail_an_entry_is_never_due_earlier_and_the_queue_stays_in_order() {
        let mut q = VecDeque::new();
        for (i, at) in [5u64, 6, 6, 4, 9, 7, 7, 3].into_iter().enumerate() {
            insert_with(&mut q, (at, i), true);
        }
        let ats: Vec<u64> = q.iter().map(|e| e.0).collect();
        assert!(ats.windows(2).all(|w| w[0] <= w[1]), "{ats:?}");
        let pushed = [5u64, 6, 6, 4, 9, 7, 7, 3];
        // Every entry's number is at least the one it was pushed with: dropped later, never earlier.
        assert!(q.iter().all(|&(at, i)| at >= pushed[i]), "{q:?}");
        assert_eq!(q.iter().map(|e| e.1).collect::<Vec<_>>(), (0..8).collect::<Vec<_>>());
    }

    #[test]
    fn the_line_says_the_switch() {
        assert!(line_text([0; 3], false).is_none());
        let text = line_text([10, 2, 3], true).unwrap();
        assert!(text.contains("=1, after Darner"), "{text}");
        assert!(text.contains("10 pushed, 2 of them put in their place, 3 buries"), "{text}");
    }
}
