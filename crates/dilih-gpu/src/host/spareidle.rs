//! (`DILIH_SPARE_IDLE_S=<n>`, live; off unless given) Spare upload memory that nothing took
//! for n seconds goes: send buffers and list scratch chunks.
//!
//! Both pools keep what submissions and lists gave back, up to a cap (256 MB of send buffers
//! and 128 MB of chunks on a PC of 32 GB): memory shared with the card, in the PC's RAM and
//! its commit. Run AO195's last line: send buffers 232 MB, all of it spare; scratch 139 MB,
//! 66 spare. A lower cap lets go what the next frame takes again (run AO126: the stutter
//! grew, buffers were made inside frames). Here only what no one took for n seconds goes:
//! - a send buffer given back n seconds ago and not taken since (a send takes the smallest
//!   that fits, so the buffers in use keep coming back and the big ones of a burst lie);
//! - of the scratch chunks, as many as were spare at every moment of the last n seconds
//!   (the pool's low mark, `Spare::low`), from the front of the line, the oldest.
//!
//! Kept whatever their age: [`SEND_RESERVE`] of send buffers and [`SCRATCH_RESERVE`] chunks.
//! At most [`A_SWEEP`] buffers go per sweep (once a second, the sweep's last step), dropped
//! as other retired objects are (`retire`). A line every 10 s while the switch is on.

use super::*;

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_SPARE_IDLE_S", crate::live::number);

/// Spare send memory kept whatever its age.
const SEND_RESERVE: u64 = 64 << 20;
/// Spare scratch chunks kept whatever their age.
const SCRATCH_RESERVE: usize = 8;
/// The most send buffers and the most chunks let go by one sweep.
const A_SWEEP: usize = 4;

/// Since the start: send buffers let go and their bytes, chunks and theirs; then when the
/// scratch pool's low mark was last taken and when the line was last said (ms).
static COUNTS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// Which of the spare send buffers (bytes, ms since given back) go: those idle for `idle_ms`,
/// the longest idle first, while `reserve` bytes stay spare; at most `most`.
pub(super) fn idle_sends(spare: &[(u64, u64)], idle_ms: u64, reserve: u64, most: usize) -> Vec<usize> {
    let mut left: u64 = spare.iter().map(|s| s.0).sum();
    let mut idle: Vec<usize> = (0..spare.len()).filter(|&i| spare[i].1 >= idle_ms).collect();
    idle.sort_by_key(|&i| std::cmp::Reverse(spare[i].1));
    idle.retain(|&i| {
        let goes = left >= reserve + spare[i].0;
        left -= if goes { spare[i].0 } else { 0 };
        goes
    });
    idle.truncate(most);
    idle
}

/// How many chunks go from the front of a pool of `kept` whose low mark over the window was
/// `low`: what was never taken, less the reserve; at most `most`.
pub(super) fn idle_chunks(low: usize, kept: usize, reserve: usize, most: usize) -> usize {
    low.min(kept).saturating_sub(reserve).min(most)
}

/// The sweep's turn, once a second.
pub(super) fn sweep() {
    let secs = SWITCH.get().min(3600);
    if secs == 0 {
        return;
    }
    let now = now_ms();
    let sends = send::take_idle(|spare| idle_sends(spare, secs * 1000, SEND_RESERVE, A_SWEEP));
    // The chunks: the low mark judged once a window, then taken anew.
    let mut chunks: Vec<(Chunk, u64)> = Vec::new();
    let last = COUNTS[4].load(Ordering::Relaxed);
    if now >= last + secs * 1000 {
        COUNTS[4].store(now, Ordering::Relaxed);
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        // (The first window only takes the mark.)
        if last != 0 {
            let n = idle_chunks(spare.low, spare.kept.len(), SCRATCH_RESERVE, A_SWEEP);
            chunks = spare.kept.drain(..n).collect();
            spare.bytes -= chunks.iter().map(|c| c.1).sum::<u64>();
            spare.settled = spare.settled.saturating_sub(n);
        }
        spare.low = spare.kept.len();
    }
    let bytes: u64 = chunks.iter().map(|c| c.1).sum();
    if !chunks.is_empty() {
        let n = chunks.len() as u64;
        for (alive, by) in [(1, n), (2, bytes), (3, n), (4, bytes)] {
            ALIVE[alive].fetch_sub(by, Ordering::Relaxed);
        }
        COUNTS[2].fetch_add(n, Ordering::Relaxed);
        COUNTS[3].fetch_add(bytes, Ordering::Relaxed);
        retire(chunks);
    }
    if !sends.is_empty() {
        COUNTS[0].fetch_add(sends.len() as u64, Ordering::Relaxed);
        COUNTS[1].fetch_add(sends.iter().map(send::Memory::bytes).sum(), Ordering::Relaxed);
        retire(sends);
    }
    let said = COUNTS[5].load(Ordering::Relaxed);
    if now >= said + 10_000 && COUNTS[5].compare_exchange(said, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        let c: [u64; 4] = std::array::from_fn(|i| COUNTS[i].load(Ordering::Relaxed));
        let m = send::meter();
        tracing::info!(
            "{}",
            line(secs, c, [m[2], m[3]], [ALIVE[3].load(Ordering::Relaxed), ALIVE[4].load(Ordering::Relaxed)])
        );
    }
}

/// The line every 10 s.
fn line(secs: u64, [sends, send_bytes, chunks, chunk_bytes]: [u64; 4], send: [u64; 2], scratch: [u64; 2]) -> String {
    format!(
        "idle spare upload memory (DILIH_SPARE_IDLE_S={secs}): since the start {sends} send buffers ({} MB) and {chunks} scratch chunks \
         ({} MB) let go, none taken in {secs} s; spare now: {} send buffers ({} MB, {} MB kept whatever their age), {} chunks ({} MB, \
         {SCRATCH_RESERVE} kept)",
        send_bytes >> 20,
        chunk_bytes >> 20,
        send[0],
        send[1] >> 20,
        SEND_RESERVE >> 20,
        scratch[0],
        scratch[1] >> 20,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn idle_send_buffers_go_down_to_the_reserve_the_oldest_first() {
        // Run AO195's fifteen, roughly: the small ones in use, the big ones lying.
        let spare = [(64 * MB, 90_000), (8 * MB, 10), (32 * MB, 40_000), (16 * MB, 500), (64 * MB, 61_000), (48 * MB, 30_000)];
        assert_eq!(idle_sends(&spare, 30_000, 64 * MB, 8), vec![0, 4, 2], "232 MB spare: 160 go, 72 stay, the 48 would cut into the reserve");
        assert_eq!(idle_sends(&spare, 30_000, 64 * MB, 2), vec![0, 4], "two a sweep");
        assert_eq!(idle_sends(&spare, 30_000, 0, 8), vec![0, 4, 2, 5]);
        assert!(idle_sends(&spare, 100_000, 0, 8).is_empty(), "none that old");
        assert!(idle_sends(&spare, 0, 1 << 40, 8).is_empty(), "all of it is the reserve");
        assert!(idle_sends(&[], 1, 0, 8).is_empty());
    }

    #[test]
    fn chunks_never_taken_in_the_window_go_but_for_the_reserve() {
        assert_eq!(idle_chunks(20, 30, 8, 4), 4);
        assert_eq!(idle_chunks(10, 30, 8, 4), 2);
        assert_eq!(idle_chunks(8, 30, 8, 4), 0);
        assert_eq!(idle_chunks(50, 9, 8, 4), 1, "never more than are kept");
        assert_eq!(idle_chunks(0, 30, 8, 4), 0, "the pool ran empty in the window: all of it is in use");
    }

    #[test]
    fn the_pools_low_mark_follows_what_is_taken() {
        let mut spare: Spare<u32> = Spare::new();
        for i in 0..5 {
            assert_eq!(spare.give(i, 4, 100), None);
        }
        spare.low = spare.kept.len();
        assert_eq!(spare.take(4), Some(4));
        assert_eq!(spare.take(4), Some(3));
        assert_eq!(spare.give(9, 4, 100), None);
        assert_eq!((spare.low, spare.kept.len()), (3, 4), "three were spare all the while");
    }

    #[test]
    fn the_line_says_what_went_and_what_is_spare() {
        assert_eq!(
            line(30, [3, 160 * MB, 12, 48 * MB], [3, 72 * MB], [9, 20 * MB]),
            "idle spare upload memory (DILIH_SPARE_IDLE_S=30): since the start 3 send buffers (160 MB) and 12 scratch chunks (48 MB) let go, \
             none taken in 30 s; spare now: 3 send buffers (72 MB, 64 MB kept whatever their age), 9 chunks (20 MB, 8 kept)"
        );
    }
}
