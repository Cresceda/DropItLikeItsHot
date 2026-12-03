//! Spare scratch chunks under memory pressure: with `DILIH_TRIM_IDLE=1` only
//! the idle ones go (off unless given: every spare chunk at every sweep, as
//! before), and with `DILIH_DROP_ASIDE=1` what goes is dropped by a thread of
//! ours (`crate::drops`; off unless given too). Neither has run in the title
//! yet. The sweep's time by part is said every 10 s whatever the switches
//! ([`Parts`]), so a run with them and one without compare on it.
//!
//! While the PC is short of memory the once-a-second sweep let every spare
//! scratch chunk go ([`super::trim_spare_chunks`]). The spare chunks are not
//! idle memory, though: every list takes one when it first needs scratch and
//! gives it back when it is reset, so the chunks no list holds at the moment
//! of the sweep are the ones the next frame's lists take. Runs AO15a to AO17
//! (2026-12-02, memory pressure on from the world's start to the end) show
//! what that costs: 46 to 61 chunks spare at a look on average and up to 160
//! (up to 115 MB), let go each second on the submitting thread, while the
//! threads that record and submit made 60 to 75 buffers a second themselves,
//! at 0.7 to 0.8 ms each (some 50 ms of every second, the longest one 29 to 51 ms; the
//! lanes that make buffers ahead are empty while commit is short, and not
//! every one of those buffers is a scratch chunk). The frames that hold the
//! sweep's five-second lines are 12 to 18 ms longer than their neighbours
//! (the sweeps between leave no line to find their frames by); no memory is
//! saved, as the chunks are back within a frame or two.
//!
//! With the switch a sweep lets go the chunks that were spare at the sweep
//! before and that no list has taken since. The chunks are kept in the order
//! they were given back and taken from the end ([`super::Spare::take`]), so
//! those are the front of the line: [`super::Spare::settled`] counts them.
//! What the frames use stays; what a burst left behind goes a second later.

use super::*;

/// Whether a sweep lets only idle chunks go (`DILIH_TRIM_IDLE=1`; off unless given).
fn idle_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("DILIH_TRIM_IDLE"))
}

/// Takes out of `spare` what a sweep lets go: with `idle_only`, what was
/// there at the sweep before and has not been taken since; without, all of
/// it. What stays is what the next sweep looks at.
pub(super) fn let_go<T>(spare: &mut Spare<T>, idle_only: bool) -> Vec<(T, u64)> {
    let n = if idle_only { spare.settled.min(spare.kept.len()) } else { spare.kept.len() };
    let gone: Vec<(T, u64)> = spare.kept.drain(..n).collect();
    spare.bytes -= gone.iter().map(|(_, size)| *size).sum::<u64>();
    spare.settled = spare.kept.len();
    gone
}

/// Since the start: sweeps under pressure, chunks they let go and their
/// bytes; and when the line was last said (ms).
static COUNTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The sweep's turn under memory pressure ([`super::trim_spare_chunks`]).
pub(super) fn trim() {
    trim_with(crate::drops::aside);
}

/// [`trim`], with what goes handed to `dispose` (out of the pool and the
/// counts already): `DILIH_SWEEP_SLICES` drops it a little each frame.
pub(super) fn trim_with(dispose: impl FnOnce(Vec<(Chunk, u64)>)) {
    let idle_only = idle_only();
    let (gone, kept, kept_bytes) = {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let gone = let_go(&mut spare, idle_only);
        (gone, spare.kept.len() as u64, spare.bytes)
    };
    let count = gone.len() as u64;
    let bytes: u64 = gone.iter().map(|(_, size)| *size).sum();
    COUNTS[0].fetch_add(1, Ordering::Relaxed);
    COUNTS[1].fetch_add(count, Ordering::Relaxed);
    COUNTS[2].fetch_add(bytes, Ordering::Relaxed);
    if count > 0 {
        ALIVE[1].fetch_sub(count, Ordering::Relaxed);
        ALIVE[2].fetch_sub(bytes, Ordering::Relaxed);
        ALIVE[3].fetch_sub(count, Ordering::Relaxed);
        ALIVE[4].fetch_sub(bytes, Ordering::Relaxed);
        // Out of the pool and the counts: only the drop is left, which with
        // `DILIH_DROP_ASIDE=1` is not the submitting thread's to wait for.
        dispose(gone);
    }
    let now = now_ms();
    let last = COUNTS[3].load(Ordering::Relaxed);
    if now >= last + 10_000 && COUNTS[3].compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        tracing::info!(
            "{}",
            line(
                idle_only,
                crate::drops::on(),
                [COUNTS[0].load(Ordering::Relaxed), COUNTS[1].load(Ordering::Relaxed), COUNTS[2].load(Ordering::Relaxed)],
                [kept, kept_bytes],
            )
        );
    }
}

/// The line every 10 s while the PC is short of memory.
fn line(idle_only: bool, aside: bool, [sweeps, gone, gone_bytes]: [u64; 3], [kept, kept_bytes]: [u64; 2]) -> String {
    format!(
        "spare scratch chunks under memory pressure (DILIH_TRIM_IDLE={}): {sweeps} sweeps since the start let {gone} chunks go ({} MB), \
         {}; {kept} spare now ({} MB){}; let go by {} (DILIH_DROP_ASIDE)",
        if idle_only { "1" } else { "0" },
        gone_bytes >> 20,
        if idle_only { "those no list had taken since the sweep before" } else { "every spare one at each sweep" },
        kept_bytes >> 20,
        if idle_only { ", taken or given back since the sweep before" } else { "" },
        if aside { "a thread of ours" } else { "the sweeping thread" },
    )
}

/// The sweep's parts, as [`Parts`] counts them: the looks at the PC's memory
/// and the spare scratch chunks; the card's scratch buffers
/// (`recycle::sweep`); texture and staging blocks (`crate::pool::room`); the
/// rest (idle copies of windows, staging buffers and textures, idle lists,
/// the governor and the lines).
const PARTS: usize = 4;

/// Since the last line: sweeps, the microseconds of each part, the longest
/// sweep's; and when the line was last said (ms).
static SWEPT: [std::sync::atomic::AtomicU64; PARTS + 3] = [const { std::sync::atomic::AtomicU64::new(0) }; PARTS + 3];

/// The time of one sweep ([`super::sweep`]), part by part: the sweep runs on
/// the submitting thread between two submissions, and the frames that hold
/// it came out 12 to 18 ms longer than their neighbours (runs AO15a to AO17)
/// with nothing saying which part of it that was. A line every 10 s says.
pub(super) struct Parts {
    at: std::time::Instant,
    part: usize,
    us: [u64; PARTS],
}

impl Parts {
    pub(super) fn begin() -> Parts {
        Parts { at: std::time::Instant::now(), part: 0, us: [0; PARTS] }
    }

    /// The part that ran since [`Parts::begin`] or the last call ends here.
    pub(super) fn next(&mut self) {
        let now = std::time::Instant::now();
        self.us[self.part.min(PARTS - 1)] += now.saturating_duration_since(self.at).as_micros() as u64;
        self.at = now;
        self.part += 1;
    }

    /// The sweep is over: counted, and said every 10 s.
    pub(super) fn end(mut self) {
        self.next();
        SWEPT[0].fetch_add(1, Ordering::Relaxed);
        for (sum, us) in SWEPT[1..=PARTS].iter().zip(self.us) {
            sum.fetch_add(us, Ordering::Relaxed);
        }
        SWEPT[PARTS + 1].fetch_max(self.us.iter().sum(), Ordering::Relaxed);
        let now = now_ms();
        let last = SWEPT[PARTS + 2].load(Ordering::Relaxed);
        if now < last + 10_000 || SWEPT[PARTS + 2].compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return;
        }
        let sweeps = SWEPT[0].swap(0, Ordering::Relaxed);
        let us: [u64; PARTS] = std::array::from_fn(|i| SWEPT[1 + i].swap(0, Ordering::Relaxed));
        let longest = SWEPT[PARTS + 1].swap(0, Ordering::Relaxed);
        tracing::info!("{}", sweep_line(sweeps, us, longest));
    }
}

/// The line of `sweeps` sweeps that took `us` microseconds by part, the
/// longest of them `longest`.
fn sweep_line(sweeps: u64, us: [u64; PARTS], longest: u64) -> String {
    let each = |us: u64| us as f64 / 1e3 / sweeps.max(1) as f64;
    format!(
        "the once-a-second sweep (on the submitting thread, between two submissions): {sweeps} since the last line, {:.2} ms each \
         (the longest {:.1} ms): the PC's memory looked at and spare scratch chunks let go {:.2}, the card's scratch buffers {:.2}, \
         texture and staging blocks {:.2}, the rest (idle copies, idle lists, the governor, the lines) {:.2}",
        each(us.iter().sum()),
        longest as f64 / 1e3,
        each(us[0]),
        each(us[1]),
        each(us[2]),
        each(us[3]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sweeps_parts_are_counted_in_their_order() {
        let mut parts = Parts::begin();
        for _ in 0..PARTS + 2 {
            std::thread::sleep(std::time::Duration::from_millis(2));
            parts.next();
        }
        // Each part took its 2 ms at least; what comes past the last part is the last part's.
        assert!(parts.us[..PARTS - 1].iter().all(|&us| us >= 2_000), "{:?}", parts.us);
        assert!(parts.us[PARTS - 1] >= 6_000, "{:?}", parts.us);
        assert_eq!(parts.part, PARTS + 2);
    }

    #[test]
    fn the_sweeps_line_gives_each_part_per_sweep() {
        let text = sweep_line(10, [120_000, 5_000, 20_000, 5_000], 31_500);
        assert_eq!(
            text,
            "the once-a-second sweep (on the submitting thread, between two submissions): 10 since the last line, 15.00 ms each (the \
             longest 31.5 ms): the PC's memory looked at and spare scratch chunks let go 12.00, the card's scratch buffers 0.50, texture \
             and staging blocks 2.00, the rest (idle copies, idle lists, the governor, the lines) 0.50"
        );
        assert!(sweep_line(0, [0; PARTS], 0).contains("0 since the last line, 0.00 ms each"));
    }

    fn things(gone: Vec<(u32, u64)>) -> Vec<u32> {
        gone.into_iter().map(|(thing, _)| thing).collect()
    }

    /// What no one took between two sweeps goes at the second; what was
    /// given since the first stays for one more.
    #[test]
    fn idle_things_go_a_sweep_after_they_were_last_given() {
        let mut spare: Spare<u32> = Spare::new();
        for thing in [1, 2, 3] {
            assert_eq!(spare.give(thing, 4, 100), None);
        }
        // All three came since the start: none is idle yet.
        assert!(let_go(&mut spare, true).is_empty());
        assert_eq!((spare.settled, spare.bytes), (3, 12));
        // One is taken (the last given) and given back; a new one comes.
        assert_eq!(spare.take(4), Some(3));
        assert_eq!(spare.settled, 2);
        assert_eq!(spare.give(3, 4, 100), None);
        assert_eq!(spare.give(4, 4, 100), None);
        assert_eq!(things(let_go(&mut spare, true)), [1, 2]);
        assert_eq!((spare.kept.len(), spare.settled, spare.bytes), (2, 2, 8));
        // Nothing taken since: the rest goes.
        assert_eq!(things(let_go(&mut spare, true)), [3, 4]);
        assert_eq!((spare.kept.len(), spare.settled, spare.bytes), (0, 0, 0));
    }

    /// The chunks a frame's lists take and give back every frame stay
    /// through any number of sweeps; the surplus of a burst goes.
    #[test]
    fn what_every_frame_uses_stays() {
        let mut spare: Spare<u32> = Spare::new();
        for thing in 0..8 {
            assert_eq!(spare.give(thing, 4, 100), None);
        }
        let mut gone = 0;
        for _sweep in 0..5 {
            for _frame in 0..20 {
                let a = spare.take(4).unwrap();
                let b = spare.take(4).unwrap();
                let c = spare.take(4).unwrap();
                for thing in [a, b, c] {
                    assert_eq!(spare.give(thing, 4, 100), None);
                }
            }
            gone += let_go(&mut spare, true).len();
        }
        assert_eq!(gone, 5, "the five no frame needed");
        assert_eq!(spare.kept.len(), 3);
    }

    /// Sizes are taken apart: taking a big one leaves the small ones before
    /// and behind it where they are, idle.
    #[test]
    fn a_take_from_the_middle_keeps_the_count_of_the_idle_ones() {
        let mut spare: Spare<u32> = Spare::new();
        assert_eq!(spare.give(1, 1, 100), None);
        assert_eq!(spare.give(2, 64, 100), None);
        assert_eq!(spare.give(3, 1, 100), None);
        assert!(let_go(&mut spare, true).is_empty());
        assert_eq!(spare.take(64), Some(2));
        assert_eq!(spare.settled, 2);
        assert_eq!(spare.give(2, 64, 100), None);
        assert_eq!(things(let_go(&mut spare, true)), [1, 3]);
        assert_eq!((spare.kept.len(), spare.bytes), (1, 64));
    }

    /// `DILIH_TRIM_IDLE=0`: everything, as before.
    #[test]
    fn with_the_switch_off_every_spare_thing_goes() {
        let mut spare: Spare<u32> = Spare::new();
        for thing in [1, 2, 3] {
            assert_eq!(spare.give(thing, 4, 100), None);
        }
        assert_eq!(things(let_go(&mut spare, false)), [1, 2, 3]);
        assert_eq!((spare.kept.len(), spare.settled, spare.bytes), (0, 0, 0));
        assert!(let_go(&mut spare, false).is_empty());
    }

    /// A pool emptied behind the count's back (another trim of its own)
    /// lets nothing go that is not there.
    #[test]
    fn a_count_past_the_pool_takes_what_is_there() {
        let mut spare: Spare<u32> = Spare::new();
        assert_eq!(spare.give(1, 4, 100), None);
        spare.settled = 5;
        assert_eq!(things(let_go(&mut spare, true)), [1]);
        assert_eq!(spare.settled, 0);
    }

    #[test]
    fn the_line_says_which_way_chunks_go() {
        let text = line(true, true, [300, 420, 512 << 20], [57, 30 << 20]);
        assert_eq!(
            text,
            "spare scratch chunks under memory pressure (DILIH_TRIM_IDLE=1): 300 sweeps since the start let 420 chunks go (512 MB), \
             those no list had taken since the sweep before; 57 spare now (30 MB), taken or given back since the sweep before; let go by a \
             thread of ours (DILIH_DROP_ASIDE)"
        );
        let text = line(false, false, [1, 2, 3 << 20], [0, 0]);
        assert!(text.contains("(DILIH_TRIM_IDLE=0): 1 sweeps since the start let 2 chunks go (3 MB), every spare one at each sweep; 0 spare now (0 MB); let go by the sweeping thread"), "{text}");
    }
}
