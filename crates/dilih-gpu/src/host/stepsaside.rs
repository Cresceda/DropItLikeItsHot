//! `DILIH_CARD_STEPS_ASIDE=1` (off by default; a live switch, read once per submission): the
//! copies and barriers of the list of steps done on the card (`DILIH_CARD_STEPS`,
//! [`super::card_steps`]), some 2,000-3,000 commands a submission, are recorded on a thread of
//! ours (`dilih-card-steps`) while the submitting thread goes on with the lists' steps, the fills,
//! the last refreshes, the snapshots and the take of copies in the card's memory. It waits for the
//! helper, and closes the list itself, before the submission's lists are put together. After
//! foxhound's `VICTORY_CARD_STEPS_ASIDE` (readmet3xt-lab/foxhound PR #404 by leixner, e922ac0):
//! steps on the card 5.2 -> 3.3 ms, the submitting thread 4.5 ms shorter at the median and 10.5
//! ms at the 99th percentile (8 cores).
//!
//! The rule between the two threads:
//! - The helper is handed its own references to the command list and the buffers ([`Record`]);
//!   it never touches the `HostList` (its steps, its close).
//! - From the hand-over until [`Recording::wait`] returns, the submitting thread does not touch
//!   the command list: no recording, close, reset or cast. It may read the list's steps.
//! - A panic on the helper is never a wait without end: its guard ([`Told`]) says so as it goes,
//!   and the submitting thread stops the run there (`fail`).
//! - A recording let go of before it was waited for is waited for first (its drop), so the list
//!   is never pooled or freed under the helper.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;

use super::fail;

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_CARD_STEPS_ASIDE", crate::live::one);

/// Whether this submission's list of steps done on the card is recorded aside. Read once per
/// submission, as that list is recorded: the submission keeps the answer (its `Taken` holds the
/// recording or not) and waits for its own recording before it is sent, so a change between
/// submissions is harmless, and one turned off leaves no recording behind.
pub(super) fn on() -> bool {
    SWITCH.on()
}

/// Copies of one side of a level: (buffer, offset in it, offset in the buffer between, bytes).
pub(super) type Copies = Vec<(ID3D12Resource, u64, u64, u64)>;

/// What the helper records into `list` (open): every level in order, the reads into `between`,
/// then the writes out of it (`card_steps::record`). Its own references: not the `HostList`.
pub(super) struct Record {
    pub(super) list: ID3D12GraphicsCommandList,
    pub(super) between: ID3D12Resource,
    pub(super) levels: Vec<(Copies, Copies)>,
    /// (`DILIH_STEP_GATHER`) The reads gathered by a dispatch for each host copy, if on.
    pub(super) gather: Option<super::stepgather::Gathering>,
}

// SAFETY: D3D12 objects are free-threaded; the command list is recorded by the helper alone until
// the submitting thread has waited for it (the rule above).
unsafe impl Send for Record {}

/// One side as `card_steps::record` takes it.
fn side(c: &Copies) -> Vec<(&ID3D12Resource, u64, u64, u64)> {
    c.iter().map(|(b, o, a, l)| (b, *o, *a, *l)).collect()
}

impl Record {
    /// What the submitting thread would have recorded, level by level; the copies recorded.
    fn run(&mut self) -> u64 {
        let mut copies = 0;
        for (level, (reads, writes)) in self.levels.iter().enumerate() {
            super::card_steps::record(level == 0, &self.list, &self.between, &side(reads), &side(writes), self.gather.as_mut());
            copies += (reads.len() + writes.len()) as u64;
        }
        copies
    }
}

/// Since the last line: lists recorded aside, copies recorded on the helper, microseconds on the
/// helper, microseconds the submitting thread waited for it.
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// How the helper's recording ended: not yet (`None`), done, or not done (it panicked).
type Ended = Arc<(Mutex<Option<bool>>, Condvar)>;

/// The submitting thread's side of a recording on the helper ([`record_aside`]).
pub(super) struct Recording(Ended);

impl Recording {
    /// Until the helper has recorded every level and let go of its references (counted as the
    /// submitting thread's wait). If it did not (it panicked), the run stops here.
    pub(super) fn wait(&self) {
        let waiting = Instant::now();
        let _span = crate::timeline::span("submit: the steps on the card, recorded aside");
        self.until_ended();
        STATS[3].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
    }

    fn until_ended(&self) {
        let (ended, moved) = &*self.0;
        let mut ended = ended.lock().unwrap_or_else(|e| e.into_inner());
        while ended.is_none() {
            ended = moved.wait(ended).unwrap_or_else(|e| e.into_inner());
        }
        if *ended != Some(true) {
            fail(format_args!("the list of steps done on the card was not recorded: its thread panicked (DILIH_CARD_STEPS_ASIDE)"));
        }
    }
}

impl Drop for Recording {
    /// Let go of before it was waited for: the helper is waited for all the same, so the list it
    /// records into is not freed or used again under it.
    fn drop(&mut self) {
        self.until_ended();
    }
}

/// The helper's side of a recording: says how it ended as it goes. Gone before it was marked done
/// (the recording panicked and this went with the unwinding), it says not done.
struct Told {
    ended: Ended,
    done: bool,
}

impl Drop for Told {
    fn drop(&mut self) {
        let (ended, moved) = &*self.ended;
        *ended.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.done);
        moved.notify_all();
    }
}

/// Records `work` and lets go of its references before telling.
fn run(mut work: Record, mut told: Told) {
    let recording = Instant::now();
    let copies = work.run();
    drop(work);
    STATS[1].fetch_add(copies, Ordering::Relaxed);
    STATS[2].fetch_add(recording.elapsed().as_micros() as u64, Ordering::Relaxed);
    told.done = true;
}

/// Records `work` on the thread kept for it; here if there is none.
pub(super) fn record_aside(work: Record) -> Recording {
    type Job = (Record, Told);
    static THREAD: OnceLock<Option<std::sync::mpsc::Sender<Job>>> = OnceLock::new();
    STATS[0].fetch_add(1, Ordering::Relaxed);
    let ended: Ended = Arc::new((Mutex::new(None), Condvar::new()));
    let told = Told { ended: ended.clone(), done: false };
    let thread = THREAD.get_or_init(|| {
        let (send, jobs) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("dilih-card-steps".into())
            .spawn(move || {
                crate::cores::keep_helper_on_fast_cores("dilih-card-steps");
                for (work, told) in jobs {
                    run(work, told);
                }
            })
            .ok()
            .map(|_| send)
    });
    // (The thread gone after a panic, or none: recorded here.)
    let unsent = match thread {
        Some(send) => send.send((work, told)).err().map(|e| e.0),
        None => Some((work, told)),
    };
    if let Some((work, told)) = unsent {
        run(work, told);
    }
    Recording(ended)
}

/// Its line, with the steps-on-the-card line (per frame over `frames`).
pub(super) fn line(frames: f64) {
    let s: [f64; 4] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if s[0] == 0.0 && !on() {
        return;
    }
    tracing::info!(
        "steps on the card recorded aside per frame (DILIH_CARD_STEPS_ASIDE={}): {:.2} lists, {:.0} copies recorded on the helper in \
         {:.2} ms; the submitting thread waited {:.2} ms for it",
        u8::from(on()),
        s[0],
        s[1],
        s[2] / 1000.0,
        s[3] / 1000.0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A recording that goes without being done (it panicked) says so as its guard goes, so the
    /// submitting thread stops the run instead of waiting for good; one done says done, and a
    /// waited recording's drop does not wait again for ever.
    #[test]
    fn a_recording_that_panics_says_so() {
        let ended: Ended = Arc::new((Mutex::new(None), Condvar::new()));
        let told = Told { ended: ended.clone(), done: false };
        let helper = std::thread::spawn(move || {
            let _told = told;
            panic!("a recording that panics");
        });
        assert!(helper.join().is_err());
        assert_eq!(*ended.0.lock().unwrap_or_else(|e| e.into_inner()), Some(false));
        let ended: Ended = Arc::new((Mutex::new(None), Condvar::new()));
        drop(Told { ended: ended.clone(), done: true });
        let recording = Recording(ended);
        recording.wait();
        drop(recording);
    }

    /// The drop of a recording not waited for waits for the helper to tell.
    #[test]
    fn a_recording_let_go_waits_for_the_helper() {
        let ended: Ended = Arc::new((Mutex::new(None), Condvar::new()));
        let told = Told { ended: ended.clone(), done: false };
        let helper = std::thread::spawn(move || {
            let mut told = told;
            std::thread::sleep(std::time::Duration::from_millis(50));
            told.done = true;
        });
        let began = Instant::now();
        drop(Recording(ended.clone()));
        assert!(began.elapsed() >= std::time::Duration::from_millis(40));
        assert_eq!(*ended.0.lock().unwrap_or_else(|e| e.into_inner()), Some(true));
        helper.join().unwrap();
    }
}
