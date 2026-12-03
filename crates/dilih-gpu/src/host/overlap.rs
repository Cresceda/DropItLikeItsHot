//! (`DILIH_REFRESH_OVERLAP=1`; off by default until a run in the game has shown the picture and
//! the gain; `=verify` measures what it would overlap and reorders nothing) A submission's
//! refreshes in front of its steps go on beside the thread that prepares the submission while
//! that thread goes over the lists' steps.
//!
//! Why: the thread that prepares submissions is the one a frame waits for, and of its 17 to 20
//! ms a frame "in the lists' steps" 10.5 to 11.4 are the frame line's "copies" (runs AO45 to
//! AO50, 120 to 250 s): [`Batch::refresh_front`] gives the copies' refreshes and the textures
//! due to the kept threads (`crate::shadow::wide_each`) and stands there, working with them,
//! until the last is done; only then does it go over the lists' steps
//! ([`HostList::run_deferred`]: 30,000 to 50,000 refresh steps a frame, each a look into the
//! batch's tables), which is most of the 4 ms or so of the stage that is neither copies nor
//! textures. The two do not need one another until a step needs the copies' bytes.
//!
//! With the switch `refresh_front` begins the same work on the kept threads
//! (`crate::shadow::wide_begin`), with the same ranges in the same tables of the batch, and
//! returns; the lists' steps are gone over at once, and the front is *joined*
//! ([`Batch::join_front`]: the thread takes pieces too, then waits for the last) before the
//! first thing that reads or writes what a refresh reads or writes.
//!
//! # Why the order of everything that matters is as before
//!
//! A refresh in front reads title memory and the watch's journal and writes one host copy and
//! that copy's own notes (a texture's: its staging buffer and its notes). While the front is
//! not joined the submitting thread does only this, per step:
//!
//! - a refresh step: [`Batch::add`] finds it in what was refreshed in front (`ahead`,
//!   `ahead_runs`, written before the front began) or notes it in `refreshes` for a later
//!   flush. The batch's tables only; the copy is not touched;
//! - a texture step: noted as due in the batch (`texture_due`, `due`) for the flush;
//! - a fill with `DILIH_WIDE_FILLS` (on): noted in `fills` for [`Batch::fill`].
//!
//! Every other step joins first, and so does everything that does work: a title buffer copy,
//! a fill done at once, a copy at its place, a step of ours ([`Step::Run`], [`Step::Host`]), a
//! range given to shaders (its copy's pending refresh and its snapshot), a texture refreshed
//! at once, a movie plane, uploads claimed by the first title list, a list the submission
//! names twice, and the end of the steps (before `Batch::fill` and `Batch::flush`).
//! [`Batch::flush`], [`Batch::flush_one`], [`Batch::fill`], [`Batch::refresh_textures`] and the
//! title-write notes join too if anything is still running when they are reached (counted on
//! the line as a join at a place the code did not name; it is expected to stay 0).
//!
//! So, as before:
//!
//! - **the title's writes.** A refresh reads the title's bytes at some moment between the
//!   submission's asking and the first step that writes title memory; before, at some moment
//!   between the asking and the end of `refresh_front`. What the title's other threads write
//!   after the asking is seen by the next submission's asking in both (`crate::watch::once`);
//!   what the lists read was written before they were submitted.
//! - **our writes into title memory** (title buffer copies, steps of ours, copies at their
//!   place) come after the join: no refresh in front reads title memory while one is made,
//!   and those behind it are asked for again, as they were.
//! - **shaders' ranges and snapshots** (`Shadow::writing`, `crate::shadow::take_snapshots`)
//!   come after the join.
//! - **the queue.** The lists go to the card after the stage's end, which is after the join;
//!   the copies in the card's memory are taken and compared after it too.
//! - **the preludes** ([`HostList::prelude`]) read the textures' states and what a texture's
//!   refresh leaves (`detile_due`), so none is made while the front runs: a list whose steps
//!   ended before the join owes its prelude ([`Batch::owe`]), and the join makes the owed
//!   ones, in the lists' order, before the step that asked for it goes on. A prelude is then
//!   made after the looks of later lists' steps into the batch's tables, which it does not
//!   read, and before every step of them that does anything; the preludes' order among
//!   themselves is the lists', as it was.
//!
//! What does change: the kept threads do the refreshes without the submitting thread until the
//! join (it was one of five), and the looks whether a copy has anything new, done on the
//! submitting thread for 256 copies or fewer, are done by them as for more.
//!
//! `=verify`: the refresh in front is begun and joined at once (the same pieces on the same
//! threads as before, through `wide_begin`), and the line says how long the submitting thread
//! then went over steps before the first one that would have joined: what `=1` would have run
//! beside the refresh.

use super::*;
use std::sync::atomic::AtomicU64;
use std::time::Instant;

/// `DILIH_REFRESH_OVERLAP`: 0 off (unset, or anything else), 1 on (`1`), 2 verify (`verify`).
fn mode_of(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("1") => 1,
        Some("verify") => 2,
        _ => 0,
    }
}

/// The mode, read once.
pub(super) fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = mode_of(std::env::var("DILIH_REFRESH_OVERLAP").ok().as_deref());
        if mode != 0 {
            tracing::info!(
                "a submission's refreshes in front of its steps {} (DILIH_REFRESH_OVERLAP={}; needs the refreshes in front, \
                 DILIH_JOIN_PARTS or DILIH_REFRESH_FRONT: {})",
                if mode == 1 {
                    "go on beside the thread that prepares it while it goes over the lists' steps"
                } else {
                    "are done as before, and what could go on beside the lists' steps is measured"
                },
                if mode == 1 { "1" } else { "verify" },
                if refresh_front() { "on" } else { "OFF, so this does nothing" }
            );
        }
        mode
    })
}

/// Why a front was joined: the first thing that needed the copies' bytes.
pub(super) const END: usize = 0;
pub(super) const COPY: usize = 1;
pub(super) const FILL: usize = 2;
pub(super) const PLACED: usize = 3;
pub(super) const RUN: usize = 4;
pub(super) const WRITE: usize = 5;
pub(super) const TEXTURE: usize = 6;
pub(super) const PLANE: usize = 7;
pub(super) const UPLOADS: usize = 8;
pub(super) const TWICE: usize = 9;
/// A place that joins whatever is still running, which the places above should have left
/// nothing for.
pub(super) const GUARD: usize = 10;
const WHYS: usize = 11;

const WHY: [&str; WHYS] = [
    "the end of the steps",
    "a title buffer copy",
    "a fill done at once",
    "a copy at its place",
    "a step of ours",
    "a range given to shaders",
    "a texture refreshed at once",
    "a movie plane",
    "uploads claimed",
    "a list named twice",
    "a place the code did not name (expected 0)",
];

/// Since the last line.
struct Counts {
    /// Fronts begun (or, `=verify`, measured), and their pieces (copies' ranges and textures).
    fronts: AtomicU64,
    pieces: AtomicU64,
    /// Pieces the kept threads did.
    helped: AtomicU64,
    /// Nanoseconds the submitting thread went over steps between a front's beginning (`=verify`:
    /// its end) and the join, preludes left out.
    scan_ns: AtomicU64,
    /// Nanoseconds it stood at joins (`=verify`: in the refresh in front, as before).
    join_ns: AtomicU64,
    /// (`=verify`) Nanoseconds of `scan_ns` that a front as long as the one before them could
    /// have covered.
    could_ns: AtomicU64,
    /// Fronts a kept thread took a piece of, the microseconds until its first, the most.
    woke: [AtomicU64; 3],
    /// Preludes made at a join for lists whose steps ended before it.
    owed: AtomicU64,
    why: [AtomicU64; WHYS],
}

static COUNTS: Counts = Counts {
    fronts: AtomicU64::new(0),
    pieces: AtomicU64::new(0),
    helped: AtomicU64::new(0),
    scan_ns: AtomicU64::new(0),
    join_ns: AtomicU64::new(0),
    could_ns: AtomicU64::new(0),
    woke: [const { AtomicU64::new(0) }; 3],
    owed: AtomicU64::new(0),
    why: [const { AtomicU64::new(0) }; WHYS],
};

fn count_joined(joined: &crate::shadow::Joined) {
    use Ordering::Relaxed;
    COUNTS.fronts.fetch_add(1, Relaxed);
    COUNTS.pieces.fetch_add(joined.all as u64, Relaxed);
    COUNTS.helped.fetch_add(joined.helped as u64, Relaxed);
    if let Some(us) = joined.helped_after_us {
        COUNTS.woke[0].fetch_add(1, Relaxed);
        COUNTS.woke[1].fetch_add(us, Relaxed);
        COUNTS.woke[2].fetch_max(us, Relaxed);
    }
}

/// A submission's refresh in front, not joined yet; or (`=verify`) one that is done, kept to
/// measure how long the steps are gone over before something needs it.
pub(super) struct Front {
    /// The work on the kept threads (`None`: `=verify`, nothing is running).
    begun: Option<crate::shadow::Begun>,
    /// What follows the refreshes once they are all done (the hull's verify, the pages' line,
    /// the asking's end): as after `wide_each` before.
    finish: Option<Box<dyn FnOnce()>>,
    /// [`PREPARING`]'s copies and textures when the front began.
    before: [u64; 2],
    /// Microseconds the submitting thread took to begin it.
    begin_us: u64,
    /// When the submitting thread went on to the steps.
    since: Instant,
    /// (`=verify`) How long the refresh in front took, and the time in preludes since.
    wall_ns: u64,
    prelude_ns: u64,
}

impl Front {
    /// A front begun on the kept threads; `started`: when the submitting thread began on it.
    pub(super) fn begun(begun: crate::shadow::Begun, finish: Box<dyn FnOnce()>, before: [u64; 2], started: Instant) -> Front {
        Front {
            begun: Some(begun),
            finish: Some(finish),
            before,
            begin_us: started.elapsed().as_micros() as u64,
            since: Instant::now(),
            wall_ns: 0,
            prelude_ns: 0,
        }
    }

    /// (`=verify`) A front done as before, in `wall`, by the pieces `joined` tells of.
    pub(super) fn measured(joined: &crate::shadow::Joined, wall: std::time::Duration) -> Front {
        count_joined(joined);
        COUNTS.join_ns.fetch_add(wall.as_nanos() as u64, Ordering::Relaxed);
        Front { begun: None, finish: None, before: [0; 2], begin_us: 0, since: Instant::now(), wall_ns: wall.as_nanos() as u64, prelude_ns: 0 }
    }

    /// Joined for `why`: every refresh is done when this returns, and what followed them
    /// before has been done.
    fn join(mut self, why: usize) {
        use Ordering::Relaxed;
        COUNTS.why[why.min(WHYS - 1)].fetch_add(1, Relaxed);
        let scan = self.since.elapsed().as_nanos() as u64;
        let Some(begun) = self.begun.take() else {
            // (`=verify`) What the refresh could have covered of the steps gone over since.
            let scan = scan.saturating_sub(self.prelude_ns);
            COUNTS.scan_ns.fetch_add(scan, Relaxed);
            COUNTS.could_ns.fetch_add(could(scan, self.wall_ns), Relaxed);
            return;
        };
        let joining = Instant::now();
        let _join = crate::timeline::span("refreshes of copies: joined");
        let joined = begun.join();
        if let Some(finish) = self.finish.take() {
            finish();
        }
        let join_us = joining.elapsed().as_micros() as u64;
        // The time counted is the time the submitting thread spent on it (beginning it and
        // standing at the join), not the threads' sum: as `refresh_front` counts its own.
        let summed = [0, 2].map(|i| PREPARING[i].load(Relaxed)).iter().zip(self.before).map(|(now, was)| now.saturating_sub(was)).collect::<Vec<_>>();
        preparing_sub(2, summed[1]);
        preparing_sub(0, summed[0]);
        preparing(0, self.begin_us + join_us);
        count_joined(&joined);
        COUNTS.scan_ns.fetch_add(scan, Relaxed);
        COUNTS.join_ns.fetch_add((self.begin_us + join_us) * 1_000, Relaxed);
    }
}

/// (`=verify`) Of `scan` nanoseconds of steps gone over after a refresh in front that took
/// `wall`: what would have run beside it. The steps are gone over while the kept threads
/// refresh, so the shorter of the two.
fn could(scan: u64, wall: u64) -> u64 {
    scan.min(wall)
}

impl Batch {
    /// Whether a refresh in front is still running on the kept threads.
    pub(super) fn front_running(&self) -> bool {
        self.front_task.as_ref().is_some_and(|f| f.begun.is_some())
    }

    /// Before anything that reads or writes what a refresh in front reads or writes (`why`):
    /// the front is joined, and the preludes owed are made, in the lists' order. Nothing when
    /// no front is kept.
    pub(super) fn join_front(&mut self, why: usize) {
        let Some(front) = self.front_task.take() else {
            return;
        };
        front.join(why);
        if !self.owed.is_empty() {
            COUNTS.owed.fetch_add(self.owed.len() as u64, Ordering::Relaxed);
            for at in std::mem::take(&mut self.owed) {
                // SAFETY: `owe` is given lists of the submission being prepared, which
                // `Host::submit` borrows for longer than its batch lives; the batch is
                // dropped (or joined, at the end of the steps) before it returns.
                let list = unsafe { &*(at as *const HostList) };
                self.preludes.push(list.prelude(self.submission, &[]));
            }
        }
        // (`DILIH_WIDE_READY`) The flushes follow.
        crate::shadow::wide_ready();
    }

    /// The steps of `list` ended with the front still running: its prelude is made at the
    /// join, after those owed before it.
    pub(super) fn owe(&mut self, list: &HostList) {
        self.owed.push(std::ptr::from_ref(list) as usize);
    }

    /// Whether `list`'s prelude is owed: its steps are not gone over again before it is made
    /// (the prelude takes the list's lock, which going over the steps holds).
    pub(super) fn owes(&self, list: &HostList) -> bool {
        self.owed.contains(&(std::ptr::from_ref(list) as usize))
    }

    /// (`=verify`) A prelude took `took` while a front is kept for measuring: not time the
    /// steps were gone over.
    pub(super) fn front_prelude(&mut self, took: std::time::Duration) {
        if let Some(front) = &mut self.front_task {
            front.prelude_ns += took.as_nanos() as u64;
        }
    }
}

/// The frames since the line before, at least 1.
fn frames_since() -> f64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::frame::current();
    now.saturating_sub(LAST.swap(now, Ordering::Relaxed)).max(1) as f64
}

/// The five-second line (when on, or with `DILIH_WIDE_READY`).
pub(super) fn line() {
    use Ordering::Relaxed;
    let mode = mode();
    if mode == 0 && crate::shadow::ready::us() == 0 {
        return;
    }
    let frames = frames_since();
    let ready = crate::shadow::ready::line_part(frames);
    if mode == 0 {
        tracing::info!("refresh overlap: off (DILIH_REFRESH_OVERLAP unset){ready}");
        return;
    }
    let c = &COUNTS;
    let take = |n: &AtomicU64| n.swap(0, Relaxed);
    let numbers = Numbers {
        fronts: take(&c.fronts),
        pieces: take(&c.pieces),
        helped: take(&c.helped),
        scan_ns: take(&c.scan_ns),
        join_ns: take(&c.join_ns),
        could_ns: take(&c.could_ns),
        woke: c.woke.each_ref().map(take),
        owed: take(&c.owed),
        why: c.why.each_ref().map(take),
    };
    tracing::info!("{}{ready}", text(mode, &numbers, frames));
}

/// What the line says, since the line before.
struct Numbers {
    fronts: u64,
    pieces: u64,
    helped: u64,
    scan_ns: u64,
    join_ns: u64,
    could_ns: u64,
    woke: [u64; 3],
    owed: u64,
    why: [u64; WHYS],
}

fn text(mode: u8, n: &Numbers, frames: f64) -> String {
    let frames = frames.max(1.0);
    let per = |v: u64| v as f64 / frames;
    let ms = |ns: u64| ns as f64 / 1e6 / frames;
    let woke = match n.woke[1].checked_div(n.woke[0]) {
        None => "no kept thread took a piece".to_string(),
        Some(mean) => format!("kept threads took their first piece {mean} us after the word in the mean (the most {} us)", n.woke[2]),
    };
    let share = if n.pieces == 0 { 0.0 } else { n.helped as f64 * 100.0 / n.pieces as f64 };
    let whys = WHY
        .iter()
        .zip(n.why)
        .filter(|(_, count)| *count != 0)
        .map(|(why, count)| format!("{why} {:.1}", per(count)))
        .collect::<Vec<_>>()
        .join(", ");
    let whys = if whys.is_empty() { "none".to_string() } else { whys };
    if mode == 1 {
        format!(
            "refresh overlap (DILIH_REFRESH_OVERLAP=1) per frame: {:.1} refreshes in front begun on the kept threads ({:.0} copies' \
             ranges and textures, {share:.0} % of them done by kept threads); the submitting thread went over the lists' steps for \
             {:.2} ms beside them, then stood {:.2} ms beginning and joining them (the frame line's \"copies\" counts that); {woke}; \
             joined by: {whys}; preludes made at a join for lists gone over before it {:.1}; MUST BE 0: joins at a place the code did \
             not name {:.2}",
            per(n.fronts),
            per(n.pieces),
            ms(n.scan_ns),
            ms(n.join_ns),
            per(n.owed),
            per(n.why[GUARD])
        )
    } else {
        format!(
            "refresh overlap (DILIH_REFRESH_OVERLAP=verify: nothing reordered) per frame: {:.1} refreshes in front ({:.0} copies' \
             ranges and textures, {share:.0} % of them done by kept threads) took {:.2} ms with the submitting thread standing there; \
             it then went over the lists' steps for {:.2} ms before the first thing that needs the copies, {:.2} ms of which a \
             refresh as long as the one before could have run beside (what =1 would take off the lists' steps, at most); {woke}; \
             what needed the copies first: {whys}",
            per(n.fronts),
            per(n.pieces),
            ms(n.join_ns),
            ms(n.scan_ns),
            ms(n.could_ns)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shadow::Shadow;
    use std::sync::Arc;

    #[test]
    fn the_switch_reads_one_and_verify() {
        assert_eq!(mode_of(None), 0);
        assert_eq!(mode_of(Some("0")), 0);
        assert_eq!(mode_of(Some("on")), 0);
        assert_eq!(mode_of(Some("1")), 1);
        assert_eq!(mode_of(Some(" verify ")), 2);
    }

    #[test]
    fn what_could_overlap_is_the_shorter_of_the_two() {
        assert_eq!(could(300, 1_000), 300);
        assert_eq!(could(1_000, 300), 300);
        assert_eq!(could(0, 300), 0);
    }

    fn numbers() -> Numbers {
        let mut why = [0; WHYS];
        (why[END], why[COPY], why[WRITE]) = (150, 30, 20);
        Numbers { fronts: 200, pieces: 60_000, helped: 45_000, scan_ns: 30_000_000, join_ns: 50_000_000, could_ns: 20_000_000, woke: [100, 7_000, 400], owed: 250, why }
    }

    #[test]
    fn the_line_says_what_was_overlapped() {
        let line = text(1, &numbers(), 10.0);
        assert!(line.contains("DILIH_REFRESH_OVERLAP=1) per frame: 20.0 refreshes in front begun"), "{line}");
        assert!(line.contains("(6000 copies' ranges and textures, 75 % of them done by kept threads)"), "{line}");
        assert!(line.contains("for 3.00 ms beside them, then stood 5.00 ms beginning and joining"), "{line}");
        assert!(line.contains("their first piece 70 us after the word in the mean (the most 400 us)"), "{line}");
        assert!(line.contains("joined by: the end of the steps 15.0, a title buffer copy 3.0, a range given to shaders 2.0;"), "{line}");
        assert!(line.contains("preludes made at a join for lists gone over before it 25.0"), "{line}");
        assert!(line.ends_with("MUST BE 0: joins at a place the code did not name 0.00"), "{line}");
    }

    #[test]
    fn the_verify_line_says_what_could_be() {
        let line = text(2, &numbers(), 10.0);
        assert!(line.contains("=verify: nothing reordered) per frame: 20.0 refreshes in front"), "{line}");
        assert!(line.contains("took 5.00 ms with the submitting thread standing there"), "{line}");
        assert!(line.contains("for 3.00 ms before the first thing that needs the copies, 2.00 ms of which"), "{line}");
        assert!(line.contains("what needed the copies first: the end of the steps 15.0,"), "{line}");
        let mut none = numbers();
        (none.woke, none.why, none.pieces) = ([0; 3], [0; WHYS], 0);
        let line = text(2, &none, 0.0);
        assert!(line.contains("no kept thread took a piece") && line.ends_with("first: none"), "{line}");
    }

    /// A front that is joined: nothing is running after, the batch keeps none, and a second
    /// join does nothing.
    #[test]
    fn a_join_leaves_nothing_running() {
        let done = Arc::new(AtomicU64::new(0));
        let finished = Arc::new(AtomicU64::new(0));
        let mut batch = Batch::default();
        assert!(!batch.front_running());
        // (Nothing kept: a join is nothing.)
        batch.join_front(GUARD);
        let begun = {
            let done = done.clone();
            crate::shadow::wide_begin(1_000, move |_| {
                done.fetch_add(1, Ordering::Relaxed);
            })
        };
        let finish = {
            let (done, finished) = (done.clone(), finished.clone());
            // What follows the refreshes finds every one of them done.
            Box::new(move || finished.store(done.load(Ordering::Relaxed), Ordering::Relaxed))
        };
        batch.front_task = Some(Front::begun(begun, finish, [0, 2].map(|i| PREPARING[i].load(Ordering::Relaxed)), Instant::now()));
        assert!(batch.front_running());
        batch.join_front(END);
        assert!(!batch.front_running() && batch.front_task.is_none());
        assert_eq!((done.load(Ordering::Relaxed), finished.load(Ordering::Relaxed)), (1_000, 1_000));
        batch.join_front(END);
        assert_eq!(done.load(Ordering::Relaxed), 1_000);
    }

    /// Every place of the batch that does work joins a front that is still running first: a
    /// flush, a flush of one copy, the fills, the textures, a title write.
    #[test]
    fn the_batch_s_work_joins_the_front_first() {
        type Work = fn(&mut Batch);
        let works: [(&str, Work); 6] = [
            ("flush", |b| b.flush()),
            ("fill", |b| {
                let (to, from) = (Box::leak(Box::new([0u8; 16])), Box::leak(Box::new([7u8; 16])));
                b.fills.push((to.as_mut_ptr() as usize, from.as_ptr() as usize, 16));
                b.fill();
                assert_eq!(to, from);
            }),
            ("textures", |b| b.refresh_textures()),
            ("title write", |b| b.title_written()),
            ("title write at", |b| b.title_written_at(0x1000, 16)),
            ("flush of one", |b| {
                let mut bytes = vec![0u8; 64];
                let copy = Shadow::unbacked(0x7000_0000, bytes.as_mut_ptr(), 64, false);
                std::mem::forget(bytes);
                b.flush_one(&copy)
            }),
        ];
        for (what, work) in works {
            let running = Arc::new(AtomicU64::new(0));
            let mut batch = Batch::default();
            let begun = {
                let running = running.clone();
                crate::shadow::wide_begin(64, move |_| {
                    std::thread::sleep(std::time::Duration::from_micros(200));
                    running.fetch_add(1, Ordering::Relaxed);
                })
            };
            let seen = Arc::new(AtomicU64::new(0));
            let finish = {
                let (running, seen) = (running.clone(), seen.clone());
                Box::new(move || seen.store(running.load(Ordering::Relaxed), Ordering::Relaxed))
            };
            batch.front_task = Some(Front::begun(begun, finish, [0; 2], Instant::now()));
            work(&mut batch);
            assert!(batch.front_task.is_none(), "{what} left the front running");
            assert_eq!(seen.load(Ordering::Relaxed), 64, "{what} went on before every refresh was done");
        }
    }
}
