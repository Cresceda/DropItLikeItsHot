//! Spare pieces of the builds' card memory go when no build takes them, and fewer can be kept
//! on a small card (`DILIH_RT_LEASE_IDLE_S=<s>`; off unless given, until a game run has
//! tested it: kept for the run, as before. `DILIH_RT_LEASE_SPARE_MB=<MB>` or `=tier`: the
//! most kept, 256 MB as before unless given).
//!
//! A piece ([`super::LeasePool`]) comes back when the list that used it is reset, and is handed
//! out again only to a build that asks for exactly its size. Up to 256 MB of them stayed for
//! the rest of the run whatever the builds went on asking for: on an RTX 5080 (run AO15a, the
//! "video memory by pool" line) 179-240 MB of spare pieces lay beside the 34-85 MB the builds
//! of a frame held, sizes a burst of builds at the world's load had asked for once. On an 8 GB
//! card that is a thirtieth of the budget kept for nothing.
//!
//! With an idle time given (8 s is the one it was written for), a spare piece no build took
//! for that long is let go (`super::trim_spares`, once a second from the host's sweep): a
//! free piece is named by no list (it came back at its list's reset), and it goes as one past
//! the bound always did, once the submissions running then have finished. With
//! `DILIH_RT_LEASE_SPARE_MB=tier` the bound follows the low-VRAM profile's tier: 256 MB, 128
//! on the low tier, 64 on the tight one. A build that finds no piece makes one, as the first
//! build of that size did.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64};

use crate::lowvram::Tier;

/// A piece was given back since the start: the pools exist.
pub(super) static GIVEN: AtomicBool = AtomicBool::new(false);

/// Since the start: spare pieces let go as idle, and their bytes.
pub(super) static LET_GO: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Milliseconds a spare piece waits for a build under the commit guard
/// (`crate::lowvram::guard`), whatever the idle time says.
pub(super) const SHORT_MS: u64 = 2_000;

/// [`idle_ms`] for a `DILIH_RT_LEASE_IDLE_S` of `given` seconds: `None` (kept for the run,
/// as before) unset or for 0, at most an hour.
pub(crate) fn idle_ms_of(given: Option<u64>) -> Option<u64> {
    given.filter(|&s| s != 0).map(|s| s.min(3600) * 1000)
}

/// Milliseconds a spare piece may wait for a build before it goes; `None`: for the run.
pub(super) fn idle_ms() -> Option<u64> {
    static MS: OnceLock<Option<u64>> = OnceLock::new();
    *MS.get_or_init(|| idle_ms_of(std::env::var("DILIH_RT_LEASE_IDLE_S").ok().and_then(|v| v.trim().parse().ok())))
}

/// [`most`] for a `DILIH_RT_LEASE_SPARE_MB` of `given` on a card of `tier`: 256 MB unset (as
/// before); a number of MB (16 at least: one piece of the largest power-of-two size); `tier`:
/// 256, 128 or 64 MB by the tier (64 in the tight and minimal tiers). Anything else: as unset.
pub(crate) fn most_of(given: Option<&str>, tier: Tier) -> u64 {
    match given.map(str::trim) {
        Some("tier") => match tier {
            Tier::Normal => super::LEASE_SPARE,
            Tier::Low => super::LEASE_SPARE / 2,
            Tier::Tight => super::LEASE_SPARE / 4,
            // (the minimal tier's ray tracing is off by default; asked for, as tight)
            Tier::Minimal => super::LEASE_SPARE / 4,
        },
        Some(mb) => mb.parse::<u64>().map_or(super::LEASE_SPARE, |mb| mb.max(16) << 20),
        None => super::LEASE_SPARE,
    }
}

/// The most bytes of spare pieces a pool keeps.
pub(super) fn most() -> u64 {
    static MOST: OnceLock<u64> = OnceLock::new();
    *MOST.get_or_init(|| {
        most_of(std::env::var("DILIH_RT_LEASE_SPARE_MB").ok().as_deref(), crate::lowvram::caps().tier)
    })
}

/// The idle time a look goes by: [`idle_ms`], and no more than [`SHORT_MS`] while the PC's
/// commit is short (`short`); `None`: nothing goes.
pub(crate) fn idle_for(idle_ms: Option<u64>, short: bool) -> Option<u64> {
    match (idle_ms, short) {
        (Some(ms), true) => Some(ms.min(SHORT_MS)),
        (None, true) => Some(SHORT_MS),
        (ms, false) => ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn spares_are_kept_for_the_run_unless_an_idle_time_is_given() {
        assert_eq!(idle_ms_of(None), None, "off unless given: as before");
        assert_eq!(idle_ms_of(Some(0)), None);
        assert_eq!(idle_ms_of(Some(8)), Some(8_000));
        assert_eq!(idle_ms_of(Some(30)), Some(30_000));
        assert_eq!(idle_ms_of(Some(1 << 40)), Some(3_600_000));
    }

    #[test]
    fn the_bound_is_as_before_unless_given_and_follows_the_tier_when_asked() {
        for tier in [Tier::Normal, Tier::Low, Tier::Tight, Tier::Minimal] {
            assert_eq!(most_of(None, tier), 256 * MB, "as before");
            assert_eq!(most_of(Some("what"), tier), 256 * MB);
        }
        assert_eq!(most_of(Some("tier"), Tier::Normal), 256 * MB);
        assert_eq!(most_of(Some(" tier "), Tier::Low), 128 * MB);
        assert_eq!(most_of(Some("tier"), Tier::Tight), 64 * MB);
        assert_eq!(most_of(Some("tier"), Tier::Minimal), 64 * MB);
        assert_eq!(most_of(Some("512"), Tier::Tight), 512 * MB);
        assert_eq!(most_of(Some("0"), Tier::Normal), 16 * MB);
    }

    /// A burst at the world's load asks for a big piece once; the frames go on with small
    /// ones, a piece in turns. The big piece and the small one past what a frame holds go
    /// after the idle time; the one in turns stays.
    #[test]
    fn spare_pieces_no_build_took_go_and_the_one_in_turns_stays() {
        use super::super::LeasePool;
        let mut pool: LeasePool<u32> = LeasePool::new();
        let (small, big) = (LeasePool::<u32>::bucket(1 << 20), LeasePool::<u32>::bucket(40 << 20));
        assert_eq!(big, 48 * MB);
        assert_eq!(pool.give_at(big, 1, 1_000, 256 * MB), None);
        assert_eq!(pool.give_at(small, 2, 1_000, 256 * MB), None);
        assert_eq!(pool.give_at(small, 3, 1_000, 256 * MB), None);
        for frame in 0..8u64 {
            let piece = pool.take(small).expect("a small piece");
            assert_eq!(piece, 3, "the newest of a size is handed out first");
            assert_eq!(pool.give_at(small, piece, 2_000 + frame * 1_000, 256 * MB), None);
        }
        // Not yet: nothing waited 8 s at 8.9 s.
        assert!(pool.trim(8_900, 8_000).is_empty());
        let mut gone = pool.trim(9_500, 8_000);
        gone.sort_unstable();
        assert_eq!(gone, [(small, 2), (big, 1)]);
        assert_eq!(pool.free_bytes, small);
        assert_eq!(pool.take(big), None, "let go: the next build of that size makes its own");
        assert_eq!(pool.take(small), Some(3));
        assert_eq!(pool.free_bytes, 0);
    }

    #[test]
    fn a_small_cards_bound_lets_a_piece_go_sooner_and_a_short_commit_takes_what_waited_two_seconds() {
        use super::super::LeasePool;
        let mut pool: LeasePool<u32> = LeasePool::new();
        let most = most_of(Some("tier"), Tier::Tight);
        assert_eq!(pool.give_at(48 * MB, 1, 0, most), None);
        assert_eq!(pool.give_at(32 * MB, 2, 500, most), Some(2), "past 64 MB: let go at once");
        assert_eq!(pool.give_at(16 * MB, 3, 1_500, most), None);
        assert_eq!(pool.free_bytes, 64 * MB);
        // The commit guard's look at 2.5 s: only what waited 2 s.
        let idle = idle_for(idle_ms_of(Some(8)), true).unwrap();
        assert_eq!(pool.trim(2_500, idle), [(48 * MB, 1)]);
        assert_eq!(pool.free_bytes, 16 * MB);
    }

    #[test]
    fn a_short_commit_shortens_the_wait_and_overrules_kept_for_the_run() {
        assert_eq!(idle_for(Some(8_000), false), Some(8_000));
        assert_eq!(idle_for(None, false), None);
        assert_eq!(idle_for(Some(8_000), true), Some(SHORT_MS));
        assert_eq!(idle_for(Some(500), true), Some(500));
        assert_eq!(idle_for(None, true), Some(SHORT_MS));
    }
}
