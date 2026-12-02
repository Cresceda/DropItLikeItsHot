//! Fetch buffers that get smaller when memory is short, instead of the run
//! ending (`DILIH_FETCH_STEP_DOWN`, on unless `0`).
//!
//! What shaders wrote to the card's memory comes down through a buffer in
//! system memory the card writes and we read: the relay's fetch and the
//! card-back path's. Such a buffer used to be made in 16 MiB steps so that
//! the next fetches fit it too, and when the system turned that one size
//! down the run was ended ("no memory to fetch ..."), even where a buffer
//! of the few megabytes the fetch needed would have been made.
//!
//! Now each fetch tries a list of sizes, largest first, every one big
//! enough for its bytes: the 16 MiB step (left out while
//! `crate::residency::pressured` says host memory is tight), then a 2 MiB
//! step, then the bytes rounded to 64 KiB. If none is made, the smallest is
//! tried once more after a short sleep (the card lets go of what it is done
//! with meanwhile). Only when that fails too is the fetch left out: logged
//! as an error (the first time and at every power of two), and the pieces
//! stay as they are in title memory until a later fetch brings them down.
//! The title goes on.
//!
//! `DILIH_FETCH_STEP_DOWN=0`: the single 16 MiB try and the end of the run
//! when it fails, as before.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The step the usual size is rounded up to, so later fetches fit it.
const ROOMY: u64 = 16 << 20;
/// The middle step.
const MIDDLE: u64 = 2 << 20;
/// The finest step (and the least size made).
const FINE: u64 = 64 << 10;

/// Whether sizes step down and a fetch may be left out.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_FETCH_STEP_DOWN").is_none_or(|v| v != "0"))
}

/// The size a fetch of `bytes` asked for before this: the 16 MiB step.
pub(crate) fn roomy(bytes: u64) -> u64 {
    bytes.max(1).next_multiple_of(ROOMY)
}

/// The sizes to try for `bytes`, largest first, none twice, each at least
/// `bytes`; the roomy one is left out when `tight`.
pub(crate) fn ladder(bytes: u64, tight: bool) -> Vec<u64> {
    let bytes = bytes.max(1);
    let steps: &[u64] = if tight { &[MIDDLE, FINE] } else { &[ROOMY, MIDDLE, FINE] };
    let mut sizes: Vec<u64> = Vec::with_capacity(steps.len());
    for &step in steps {
        let size = bytes.next_multiple_of(step);
        if sizes.last() != Some(&size) {
            sizes.push(size);
        }
    }
    sizes
}

/// Since the start: fetches left out, their bytes, buffers made under the
/// first size tried.
static TALLY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A buffer for a fetch of `bytes`: `make` is tried with each size of
/// [`ladder`], then, after `rest`, with the smallest again. The buffer and
/// its size; `None` when nothing could be made (the caller leaves the fetch
/// out and calls [`left_out`]). With the switch off: the roomy size, once.
pub(crate) fn make<T>(bytes: u64, tight: bool, mut make: impl FnMut(u64) -> Option<T>, rest: impl FnOnce()) -> Option<(T, u64)> {
    if !on() {
        let size = roomy(bytes);
        return make(size).map(|made| (made, size));
    }
    let sizes = ladder(bytes, tight);
    for (i, &size) in sizes.iter().enumerate() {
        if let Some(made) = make(size) {
            if i > 0 {
                smaller(bytes, size);
            }
            return Some((made, size));
        }
    }
    rest();
    let least = *sizes.last()?;
    let made = make(least)?;
    smaller(bytes, least);
    Some((made, least))
}

/// A buffer was made smaller than first asked: counted, and said the first
/// time and at every power of two.
fn smaller(bytes: u64, size: u64) {
    let n = TALLY[2].fetch_add(1, Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::warn!(bytes, size, times = n, "fetch buffer: the first size was turned down; a smaller one was made");
    }
}

/// A fetch of `bytes` in `pieces` pieces got no buffer at all and was left
/// out (`path` names which fetch).
pub(crate) fn left_out(path: &str, bytes: u64, pieces: usize) {
    let n = TALLY[0].fetch_add(1, Relaxed) + 1;
    let stale = TALLY[1].fetch_add(bytes, Relaxed) + bytes;
    if n.is_power_of_two() {
        tracing::error!(
            path,
            bytes,
            pieces,
            times = n,
            stale_bytes = stale,
            "fetch buffer: NO MEMORY for any size; this fetch of what shaders wrote to the card's memory is left out and the run goes on \
             (those bytes in title memory stay as they are until a later fetch of them; DILIH_FETCH_STEP_DOWN=0 ends the run instead)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_size_holds_the_bytes_and_none_repeats() {
        for bytes in [0u64, 1, 4096, 65_536, 65_537, 1 << 20, 2_686_976, 3 << 20, 40 << 20] {
            for tight in [false, true] {
                let sizes = ladder(bytes, tight);
                assert!(!sizes.is_empty());
                assert!(sizes.iter().all(|&s| s >= bytes.max(1)), "{bytes} {sizes:?}");
                assert!(sizes.windows(2).all(|w| w[0] > w[1]), "{bytes} {sizes:?}");
            }
        }
    }

    #[test]
    fn the_steps_are_roomy_middle_and_fine() {
        let bytes = 2_686_976u64; // 2.56 MiB
        assert_eq!(ladder(bytes, false), vec![16 << 20, 4 << 20, bytes.next_multiple_of(64 << 10)]);
        assert_eq!(ladder(bytes, true), vec![4 << 20, bytes.next_multiple_of(64 << 10)]);
        // A small fetch: 16 MiB, 2 MiB, 64 KiB.
        assert_eq!(ladder(4128, false), vec![16 << 20, 2 << 20, 64 << 10]);
        // Steps that come out the same are one.
        assert_eq!(ladder(16 << 20, false), vec![16 << 20]);
    }

    #[test]
    fn the_first_size_that_is_made_is_kept() {
        let mut asked = Vec::new();
        let made = make(4128, false, |s| { asked.push(s); Some(s) }, || panic!("no rest needed"));
        assert_eq!(made, Some((16 << 20, 16 << 20)));
        assert_eq!(asked, vec![16 << 20]);

        let mut asked = Vec::new();
        let made = make(4128, false, |s| { asked.push(s); (s <= 2 << 20).then_some(s) }, || panic!("no rest needed"));
        assert_eq!(made, Some((2 << 20, 2 << 20)));
        assert_eq!(asked, vec![16 << 20, 2 << 20]);
    }

    #[test]
    fn the_least_is_tried_again_after_a_rest_and_then_given_up() {
        let mut asked = Vec::new();
        let mut rested = false;
        let none = make::<u64>(4128, false, |s| { asked.push(s); None }, || rested = true);
        assert!(none.is_none());
        assert!(rested);
        assert_eq!(asked, vec![16 << 20, 2 << 20, 64 << 10, 64 << 10]);

        // Freed meanwhile: the second try of the least is made.
        let mut tries = 0;
        let made = make(4128, true, |s| { tries += 1; (tries == 3).then_some(s) }, || {});
        assert_eq!(made, Some((64 << 10, 64 << 10)));
    }

    #[test]
    fn a_fetch_left_out_is_counted_with_its_bytes() {
        let before = [0, 1].map(|i| TALLY[i].load(Relaxed));
        left_out("a test", 4128, 3);
        assert!(TALLY[0].load(Relaxed) > before[0]);
        assert!(TALLY[1].load(Relaxed) >= before[1] + 4128);
    }
}
