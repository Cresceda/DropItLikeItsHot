use std::sync::atomic::{AtomicU32, Ordering};

use super::super::{PAGE, Shadow};
use super::*;

/// Bytes that differ from place to place.
fn pattern(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2_654_435_761).max(1);
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

/// Title memory of `len` bytes on a 64 KiB line, filled with a pattern, and a copy of it
/// (two sides with `card`) whose CPU side holds zeros.
struct Room {
    _room: Vec<u8>,
    title: usize,
    side: Vec<u8>,
    copy: Arc<Shadow>,
}

fn room(len: usize, seed: u32, card: bool) -> Room {
    let mut room = vec![0u8; len + PAGE];
    let title = (room.as_ptr() as usize).next_multiple_of(PAGE);
    let at = title - room.as_ptr() as usize;
    room[at..at + len].copy_from_slice(&pattern(len, seed));
    let mut side = vec![0u8; len];
    let copy = Shadow::unbacked(title as u64, side.as_mut_ptr(), len as u64, card);
    Room { _room: room, title, side, copy }
}

impl Room {
    fn title_bytes(&self, from: usize, to: usize) -> &[u8] {
        // SAFETY: inside the room's title memory.
        unsafe { std::slice::from_raw_parts((self.title + from) as *const u8, to - from) }
    }

    /// Title offsets as the runs a refresh takes.
    fn runs(&self, parts: &[(usize, usize)]) -> Vec<(usize, usize, bool)> {
        parts.iter().map(|&(a, b)| (self.title + a, self.title + b, false)).collect()
    }
}

#[test]
fn the_switch_reads_a_number_auto_or_off() {
    assert_eq!(read_switch(None), 0);
    assert_eq!(read_switch(Some("")), 0);
    assert_eq!(read_switch(Some("0")), 0);
    assert_eq!(read_switch(Some("off")), 0);
    assert_eq!(read_switch(Some(" 4 ")), 4);
    assert_eq!(read_switch(Some("99")), MOST as u64);
    assert_eq!(read_switch(Some("yes")), 0);
    let auto = read_switch(Some("auto"));
    assert!((1..=6).contains(&auto), "auto {auto}");
    assert_eq!(read_switch(Some("on")), auto);
}

/// Pieces are whole pages of at most [`PIECE`], lie apart and cover the runs exactly.
#[test]
fn runs_are_cut_in_whole_pages() {
    let runs = [(0, 3 * PIECE + 100, true), (5 * PIECE, 5 * PIECE + PAGE, false), (6 * PIECE + 4096, 7 * PIECE + 4096, true)];
    let parts = pieces_of(&runs);
    let mut covered: Vec<(usize, usize)> = Vec::new();
    for &(a, b, known) in &parts {
        assert!(a < b && b - a <= PIECE, "{a:#x}..{b:#x}");
        assert!(b.is_multiple_of(PAGE) || runs.iter().any(|r| r.1 == b), "{b:#x} ends inside a page");
        let run = runs.iter().find(|r| r.0 <= a && b <= r.1).expect("inside a run");
        assert_eq!(known, run.2);
        if let Some(last) = covered.last_mut()
            && last.1 == a
        {
            last.1 = b;
            continue;
        }
        covered.push((a, b));
    }
    assert_eq!(covered, runs.iter().map(|r| (r.0, r.1)).collect::<Vec<_>>());
    // The third run starts inside a page: its first piece ends at a page's end.
    assert!(parts.iter().any(|p| p.0 == 6 * PIECE + 4096 && p.1 == 7 * PIECE));
}

/// Every number is done exactly once, whatever the threads, and the call returns after all.
#[test]
fn every_piece_is_done_once() {
    for threads in [1, 2, 3, 8] {
        for n in [0, 1, 2, 7, 64] {
            let done: Vec<AtomicU32> = (0..n).map(|_| AtomicU32::new(0)).collect();
            fan(n, threads, 0, Site::Read, &|i| {
                // Some work, so that the fan-out threads take some.
                std::hint::black_box((0..2_000).fold(i, |a, b| a ^ b));
                done[i].fetch_add(1, Ordering::Relaxed);
            });
            assert!(done.iter().all(|d| d.load(Ordering::Relaxed) == 1), "threads {threads}, n {n}");
        }
    }
    assert!(pool().started.load(Ordering::Relaxed) <= MOST);
}

/// Several threads fan out at once: each call gets its own pieces done, none waits for another's.
#[test]
fn calls_from_several_threads_at_once() {
    let handles: Vec<_> = (0..4)
        .map(|t| {
            std::thread::spawn(move || {
                for round in 0..50 {
                    let sum = AtomicU64::new(0);
                    fan(16, 3, 0, Site::Read, &|i| {
                        sum.fetch_add(i as u64 + 1, Ordering::Relaxed);
                    });
                    assert_eq!(sum.load(Ordering::Relaxed), 136, "thread {t} round {round}");
                }
            })
        })
        .collect();
    for h in handles {
        h.join().expect("no panic");
    }
}

/// A read in pieces copies every byte as the one-thread read; overlapping source and
/// destination are not cut; a piece that fails fails the read.
#[test]
fn reads_in_pieces_are_the_whole_read() {
    let len = 3 * PIECE + 12_345;
    let src = pattern(len, 7);
    let mut dst = vec![0u8; len];
    let plain: fn(*const u8, *mut u8, usize) -> bool = |s, d, n| {
        // SAFETY: the test's own buffers, `n` bytes inside each.
        unsafe { std::ptr::copy(s, d, n) };
        true
    };
    let _ = take_counts();
    assert!(read_with(4, src.as_ptr(), dst.as_mut_ptr(), len, plain));
    assert_eq!(dst, src);
    let c = take_counts();
    assert_eq!(c[F_CALLS], 1);
    assert_eq!(c[F_READ_BYTES], len as u64);
    assert_eq!(c[F_PIECES], 4);
    // Off: one read, counted as left on one thread.
    let mut again = vec![0u8; len];
    assert!(read_with(0, src.as_ptr(), again.as_mut_ptr(), len, plain));
    assert_eq!(again, src);
    let c = take_counts();
    assert_eq!((c[F_CALLS], c[S_CALLS], c[S_READ_BYTES]), (0, 1, len as u64));
    // Overlapping: one memmove, as before.
    let mut both = pattern(len + PIECE, 9);
    let want: Vec<u8> = both[..len].to_vec();
    let at = both.as_mut_ptr();
    // SAFETY: inside `both`.
    assert!(read_with(4, at.cast_const(), unsafe { at.add(PIECE / 2) }, len, plain));
    assert_eq!(&both[PIECE / 2..PIECE / 2 + len], &want[..]);
    let c = take_counts();
    assert_eq!((c[F_CALLS], c[S_CALLS]), (0, 1));
    // A failing piece (the second) fails it.
    let failing: fn(*const u8, *mut u8, usize) -> bool = |s, d, n| {
        // SAFETY: as above.
        unsafe { std::ptr::copy(s, d, n) };
        n != PIECE || (s as usize).is_multiple_of(2 * PIECE)
    };
    let mut aligned = vec![0u8; len + 2 * PIECE];
    let base = (aligned.as_ptr() as usize).next_multiple_of(2 * PIECE) - aligned.as_ptr() as usize;
    aligned[base..base + len].copy_from_slice(&src);
    assert!(!read_with(4, aligned[base..].as_ptr(), dst.as_mut_ptr(), len, failing));
}

/// A refresh's runs taken in pieces leave the copy as the one-thread take does, with the same
/// ranges to send, while this thread holds the copy's `copied` (as a refresh does).
#[test]
fn a_refresh_in_pieces_takes_what_one_thread_takes() {
    let len = 64 * PAGE;
    let parts = [(0, 3 * PAGE + 4096), (5 * PAGE, 21 * PAGE), (30 * PAGE + 100, 31 * PAGE), (40 * PAGE, 64 * PAGE)];
    let (one, many) = (room(len, 3, true), room(len, 3, true));
    let bytes: usize = parts.iter().map(|p| p.1 - p.0).sum();
    assert!(bytes >= LEAST);
    take_alone(&one.copy, one.runs(&parts), bytes);
    {
        let _held = many.copy.copied.lock().unwrap_or_else(|e| e.into_inner());
        assert!(take_all_with(4, &many.copy, &many.runs(&parts), bytes));
    }
    assert_eq!(one.side, many.side);
    for &(a, b) in &parts {
        assert_eq!(&many.side[a..b], many.title_bytes(a, b));
    }
    // Outside the runs nothing was written.
    assert!(many.side[3 * PAGE + 4096..5 * PAGE].iter().all(|&b| b == 0));
    assert!(many.side[31 * PAGE..40 * PAGE].iter().all(|&b| b == 0));
    let joined = |c: &Shadow| {
        let mut d = c.take_dirty();
        d.sort_unstable();
        super::super::joined(d)
    };
    assert_eq!(joined(&one.copy), joined(&many.copy));
    // Short runs are not cut.
    let small = room(4 * PAGE, 5, false);
    assert!(!take_all_with(4, &small.copy, &small.runs(&[(0, PAGE)]), PAGE));
    assert!(!take_all_with(0, &small.copy, &small.runs(&[(0, 4 * PAGE)]), 4 * PAGE));
}

#[test]
fn the_line_says_what_was_cut_and_what_was_left() {
    let mut c = [0u64; N];
    c[F_CALLS] = 20;
    c[F_REFRESH_BYTES] = 30_000_000;
    c[F_READ_BYTES] = 10_000_000;
    c[F_PIECES] = 160;
    c[F_HELPED] = 120;
    c[F_OWN_WALL_NS] = 20_000_000;
    c[F_OWN_WORK_NS] = 60_000_000;
    c[F_WALL_NS] = 20_000_000;
    c[F_WORK_NS] = 60_000_000;
    c[S_CALLS] = 10;
    c[S_REFRESH_BYTES] = 5_000_000;
    c[S_NS] = 4_000_000;
    c[S_OWN_NS] = 2_000_000;
    let t = text(&c, 10.0, 1.0);
    assert!(t.contains("4.0 MB cut in pieces (3.0 of refreshes, 1.0 of reads) in 2.0 copies"), "{t}");
    assert!(t.contains("16 pieces (75% by the fan-out threads)"), "{t}");
    assert!(t.contains("stood 2.00 ms in them for 6.00 ms of work (saved ~4.00 ms"), "{t}");
    assert!(t.contains("left on one thread: 1.0 copies of 512 KiB and more, 0.5 MB (0.5 of refreshes, 0.0 of reads), 0.40 ms (0.20 on the submitting thread)"), "{t}");
}

#[test]
fn the_breakdown_puts_copies_in_their_size_class() {
    assert_eq!(class(0), 0);
    assert_eq!(class((64 << 10) - 1), 0);
    assert_eq!(class(64 << 10), 1);
    assert_eq!(class(PIECE), 2);
    assert_eq!(class(LEAST - 1), 2);
    assert_eq!(class(LEAST), 3);
    assert_eq!(where_text(&[0; WN], 10.0), "");
    let mut w = [0u64; WN];
    w[W_REFRESH] = 3_000;
    w[W_REFRESH + 1] = 9_000_000;
    w[W_REFRESH + 2] = 47_000_000;
    w[W_TAKE + 2] = 1_000_000;
    w[W_TAKE + 3] = 25_000_000;
    w[W_READ] = 2_000_000;
    w[W_READ + 1] = 18_000_000;
    w[W_WIDE] = 540;
    w[W_WIDE + 1] = 27_000_000;
    w[W_ITEMS] = 540;
    w[W_ITEMS + 1] = 95_000_000;
    w[W_ITEMS + 2] = 7_000_000;
    w[W_ITEMS + 3] = 27_800_000;
    let t = where_text(&w, 10.0);
    assert!(t.contains("300 refreshes of its own 0.90 ms, 4.7 MB"), "{t}");
    assert!(t.contains("bytes they took: < 64 KiB 0.00 ms 0.0 MB, 64-256 KiB 0.10 ms 2.5 MB"), "{t}");
    assert!(t.contains("reads outside refreshes: < 64 KiB 0.20 ms 1.8 MB"), "{t}");
    assert!(t.contains("helpers' calls 54 times, 2.70 ms; of them spread over numbers 54 calls, 2.78 ms wall for 9.50 ms"), "{t}");
    assert!(t.contains("the longest number of each 0.70 ms in all"), "{t}");
}
