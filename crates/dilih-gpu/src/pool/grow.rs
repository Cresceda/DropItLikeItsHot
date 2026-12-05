//! `DILIH_POOL_GROW_UNLOCKED=1` (off by default; read once): a new block of the
//! texture or staging pool is made with the pool's lock let go.
//!
//! Making one is `CreateHeap` (or a 64 MiB upload buffer), `MakeResident` and
//! the wait for its mapping: up to 270 ms on an RTX 3080 (more over the
//! budget). Under the lock every texture let go, [`super::texture_room`] and
//! every other texture or staging piece, one with room in a block too, waited
//! for it.
//!
//! The pool decides as before (`take`/`take_ripe` and every switch of theirs
//! are unchanged): it is first asked with a maker that makes nothing and notes
//! that a block was wanted. A block wanted for want of room is then made with
//! the lock let go, added, and the pool asked again; one wanted ahead of need
//! is made after the piece is taken. One block at a time is made for want of
//! room: a thread that needs one while another is made waits for that one. A
//! block counts as made by the submissions begun after it was made (`Ripe`).
//!
//! From OP-lite (`VICTORY_POOL_GROW_UNLOCKED`), itself ported from mandy's
//! ProjectLeonida d3d12 tree (`LEONIDA_POOL_GROW_UNLOCKED`, c78140d1, by
//! TheGeogeo); GPL-3.0-or-later. Rewritten for DILIH's pool.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};

use super::{Piece, Pool, lock};

/// Whether blocks are made with the lock let go.
pub(super) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("DILIH_POOL_GROW_UNLOCKED"))
}

/// A block of each pool made ([`take`]).
pub(super) static TEXTURES_GROWN: Condvar = Condvar::new();
pub(super) static STAGING_GROWN: Condvar = Condvar::new();

/// Since the start: blocks made with the lock let go, microseconds making
/// them, waits for another thread's block.
static GROWN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// For the memory housekeeping line: empty unless the switch is on.
pub(crate) fn line() -> String {
    if !on() {
        return String::new();
    }
    format!(
        "; blocks made with the pool's lock let go (DILIH_POOL_GROW_UNLOCKED=1) since the start: {}, {} ms making them, {} waits for another thread's block",
        GROWN[0].load(Ordering::Relaxed),
        GROWN[1].load(Ordering::Relaxed) / 1000,
        GROWN[2].load(Ordering::Relaxed),
    )
}

type Taken<B> = Option<(Piece, B, bool)>;

/// `take` on `pool` (its lock `guard` held), its blocks made while the lock is
/// not held; `made_at` is the submissions begun now, for a block just made.
/// Gives back the lock, held, and what was taken.
pub(super) fn take<B: Clone>(
    pool: &'static Mutex<Pool<B>>,
    mut guard: MutexGuard<'static, Pool<B>>,
    grown: &Condvar,
    made_at: impl Fn() -> u64,
    mut take: impl FnMut(&mut Pool<B>, &mut dyn FnMut() -> Option<B>) -> Taken<B>,
    mut make: impl FnMut() -> Option<B>,
) -> (MutexGuard<'static, Pool<B>>, Taken<B>) {
    loop {
        // Asked with a maker that makes nothing: what it wanted is noted, and
        // its asking is no failure (no backoff).
        let retry = guard.retry_growth_at;
        let mut wanted = false;
        let taken = take(&mut guard, &mut || {
            wanted = true;
            None
        });
        if wanted {
            guard.retry_growth_at = retry;
        }
        match taken {
            Some(taken) => {
                // A block ahead of need: made now, the piece taken already.
                if wanted && guard.growing == 0 {
                    guard.growing += 1;
                    drop(guard);
                    guard = outside(pool, grown, &made_at, &mut make).0;
                }
                return (guard, Some(taken));
            }
            // Refused, or within half a second of a failed block.
            None if !wanted => return (guard, None),
            None if guard.growing > 0 => {
                GROWN[2].fetch_add(1, Ordering::Relaxed);
                guard = grown.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            None => {
                guard.growing += 1;
                drop(guard);
                let (back, made) = outside(pool, grown, &made_at, &mut make);
                guard = back;
                if !made {
                    return (guard, None);
                }
            }
        }
    }
}

/// Makes a block of `pool` with its lock not held (the maker counted in
/// [`Pool::growing`] by the caller), and adds it. Gives back the lock, held
/// since then, and whether a block was made.
fn outside<B: Clone>(
    pool: &'static Mutex<Pool<B>>,
    grown: &Condvar,
    made_at: &impl Fn() -> u64,
    make: &mut impl FnMut() -> Option<B>,
) -> (MutexGuard<'static, Pool<B>>, bool) {
    /// If making panics: takes the maker off [`Pool::growing`] and wakes
    /// those waiting for a block.
    struct Unwound<'a, B: Clone + 'static>(&'static Mutex<Pool<B>>, &'a Condvar);
    impl<B: Clone + 'static> Drop for Unwound<'_, B> {
        fn drop(&mut self) {
            lock(self.0).growing -= 1;
            self.1.notify_all();
        }
    }
    let unwound = Unwound(pool, grown);
    let started = std::time::Instant::now();
    let memory = make();
    // Submissions begun while it was made count as begun before it (`Ripe`).
    let begun = made_at();
    let mut guard = lock(pool);
    std::mem::forget(unwound);
    guard.growing -= 1;
    let made = match memory {
        Some(memory) => {
            guard.add(memory, begun);
            GROWN[0].fetch_add(1, Ordering::Relaxed);
            GROWN[1].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
            true
        }
        None => {
            // No other attempt for half a second, as `Pool::grow` has it.
            let now = super::now();
            guard.retry_growth_at = guard.retry_growth_at.max(now.saturating_add(500));
            false
        }
    };
    // (They take the lock once the caller lets it go.)
    grown.notify_all();
    (guard, made)
}

#[cfg(test)]
mod tests {
    use super::super::{BLOCK, Ripe, SPARE_KEPT};
    use super::*;

    /// The pool decides as with blocks made under its lock: the same pieces
    /// in the same blocks for the same asks (with a give between, with and
    /// without blocks made ahead); no block is made with the lock held.
    #[test]
    fn blocks_made_unlocked_give_the_same_pieces() {
        static P: Mutex<Pool<u32>> = Mutex::new(Pool::new(SPARE_KEPT));
        static G: Condvar = Condvar::new();
        let asks: [(u64, u64); 8] = [
            (BLOCK / 2, 4096),
            (BLOCK / 2 - (4 << 20), 4096),
            (BLOCK / 2, 65536),
            (1 << 20, 4096),
            (BLOCK / 4, 4096),
            (3 << 20, 65536),
            (BLOCK / 2 + 1, 4096),
            (0, 4096),
        ];
        for ahead in [0usize, 2] {
            let ripe = Ripe { started: 7, finished: 7, ahead };
            let mut locked: Pool<u32> = Pool::new(SPARE_KEPT);
            let mut n = 0u32;
            let mut want = Vec::new();
            for &(len, align) in &asks {
                let t = locked.take_ripe(len, align, 0, ripe, || {
                    n += 1;
                    Some(n)
                });
                want.push(t.map(|(p, b, again)| (p.block, p.start, p.len, b, again)));
            }
            *P.lock().unwrap() = Pool::new(SPARE_KEPT);
            let mut m = 0u32;
            let mut got = Vec::new();
            for &(len, align) in &asks {
                let (guard, t) = take(&P, lock(&P), &G, || 7, |p, mk| p.take_ripe(len, align, 0, ripe, mk), || {
                    assert!(P.try_lock().is_ok(), "a block is made with the pool's lock let go");
                    m += 1;
                    Some(m)
                });
                drop(guard);
                got.push(t.map(|(p, b, again)| (p.block, p.start, p.len, b, again)));
            }
            assert_eq!(got, want, "ahead {ahead}");
            assert_eq!(m, n, "as many blocks made");
            let p = P.lock().unwrap();
            assert_eq!(p.blocks(), locked.blocks());
            assert_eq!(p.growing, 0);
        }
    }

    /// Threads that need a block at once: one is made at a time, the others
    /// wait for it and take their pieces from it; no two pieces overlap; a
    /// failed block is not asked for again within half a second.
    #[test]
    fn one_block_at_a_time_is_made_unlocked() {
        use std::sync::atomic::AtomicUsize;
        static P: Mutex<Pool<u32>> = Mutex::new(Pool::new(SPARE_KEPT));
        static G: Condvar = Condvar::new();
        static MAKING: AtomicUsize = AtomicUsize::new(0);
        static MADE: AtomicUsize = AtomicUsize::new(0);
        let threads: Vec<_> = (0..6)
            .map(|_| {
                std::thread::spawn(|| {
                    let (_g, t) = take(&P, lock(&P), &G, || 0, |p, mk| p.take(BLOCK / 8, 4096, 0, mk), || {
                        assert_eq!(MAKING.fetch_add(1, Ordering::SeqCst), 0, "one block at a time");
                        std::thread::sleep(std::time::Duration::from_millis(30));
                        MAKING.fetch_sub(1, Ordering::SeqCst);
                        Some(MADE.fetch_add(1, Ordering::SeqCst) as u32)
                    });
                    let (p, ..) = t.unwrap();
                    (p.block, p.start)
                })
            })
            .collect();
        let mut pieces: Vec<(usize, u64)> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(MADE.load(Ordering::SeqCst), 1, "six eighths fit one block");
        pieces.sort_unstable();
        pieces.dedup();
        assert_eq!(pieces.len(), 6, "no two pieces in one place");
        *P.lock().unwrap() = Pool::new(SPARE_KEPT);
        let mut asked = 0;
        for _ in 0..3 {
            let (_g, t) = take(&P, lock(&P), &G, || 0, |p, mk| p.take(BLOCK / 8, 4096, super::super::now(), mk), || {
                asked += 1;
                None
            });
            assert!(t.is_none());
        }
        assert_eq!(asked, 1, "a failed block is not asked for again within half a second");
    }
}
