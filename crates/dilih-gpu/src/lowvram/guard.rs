//! The commit guard (`DILIH_COMMIT_ROOM_MB=<MB>`; off unless given, until a game run has
//! tested it; 2048 is the floor it was written for): while the PC has less commit left than
//! that, host copies of textures that are only kept in case they are drawn again go, the
//! longest idle first.
//!
//! Why: every allocation of ours on the card, and every one shared with it, is commit of
//! this process as well. The memory map of run AO15a (RTX 5080 16 GB, 31.6 GB of RAM) had
//! 15.4 GB of write-combined allocations committed with 4.3 GB of them in memory: one region
//! per texture block, per target, per buffer pool of the driver's, the size of each to the
//! byte (86 of 64 MB beside 84 texture blocks and page heaps and 2 staging blocks). So what
//! fills the card empties the PC's commit, at the same rate.
//!
//! The copies of textures are kept by the card's room alone (`crate::host::vram_keep`): ten
//! minutes while the card is under its line, however long nothing has drawn them. On a walk
//! they grew from 2.6 GB at the world's load to 5.0 GB five minutes later (half a GB a
//! minute, "let go for room 0 MB"), the process went from 25.0 to 30.0 GB committed, and
//! the PC was left with 4.4 GB of commit at the world's load, 1.2 GB a minute later and
//! 0.43 to 0.8 GB from then on. Under 2 GB of it no texture is parked in the PC's memory any
//! more (`crate::governor::park_room`); under 1.5 the pass over the textures shaders pick by
//! index is cut to 16 MiB a frame (`crate::residency::critical_commit`: 11,691 frames of
//! that run, nearly every frame of its world); under 1 GB that pass gets no new staging
//! block, and under 512 MB it makes no texture at all (`crate::residency`): what is not
//! uploaded then is not there to be drawn. An allocation refused ends a list or the
//! process. The card had room; the PC had none.
//!
//! So, once a second (the host's sweep), with less commit left than the floor: a pass on a
//! thread of its own takes the copies the governor's slot release may take
//! (`crate::resource::idle_copies`: the title fills the texture, nothing asked for it for
//! `DILIH_COMMIT_IDLE_S` seconds (120), no list holds it and **no descriptor slot shows it**),
//! the longest idle first, and of those only the ones whose title memory is all mapped now:
//! such a copy can be made again whole by the next draw that wants it. One whose memory the
//! title has unmapped, in whole or in part, stays (it could only be made again black or in
//! part). They are let go at the next look, on the sweep's thread, by the governor's own
//! `crate::resource::released_retire`, which asks everything again; at most 256 MB a pass, a
//! pass every three seconds (a block's pieces rest 2.5 s before the block can go) and 512
//! copies a look, until 1 GB more than the floor is left; a pass that found none is followed
//! by the next only 15 s later. Spare ray-tracing build memory goes after 2 s meanwhile
//! (`crate::hwrt::trim_spares`).
//!
//! Nothing shown is taken and nothing stale is shown: a copy let go is made again from title
//! memory by the path every texture's first use takes. What it costs is that upload, for a
//! texture drawn again after more than the idle time.
//!
//! With `DILIH_COMMIT_GROWABLE=1` (off by default) the commit left counts what the page
//! files can still grow by ([`super::pagefile`]): on a PC whose page file Windows manages,
//! with room on its disk, the guard then rests until that room is used up too.
//!
//! What comes back: the pieces and pages the copies held are free for the next copies after
//! their rest, so the pools stop growing at once; a block or page heap goes back to the
//! system, and its commit with it, when its last piece does (run AO15b: the card's own rule
//! let 1,366 MB of copies go in the run's last half minute and no block had gone 20 s
//! later). The longest idle copies were made together and lie together, so their blocks
//! empty first.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

const MB: u64 = 1 << 20;

/// Once on, the guard stays on until this much more than the floor is left.
pub(crate) const MARGIN: u64 = 1024 * MB;
/// The most bytes of copies one pass offers.
pub(crate) const PASS_CAP: u64 = 256 * MB;
/// Milliseconds from one pass to the next, and after a pass that found nothing to let go.
const PASS_EVERY_MS: u64 = 3_000;
const PASS_EMPTY_MS: u64 = 15_000;
/// The most copies a pass asks about (at 125 KB a copy, run AO15a's mean, a pass's 256 MB).
const PASS_MOST: usize = 2048;
/// The most copies let go at one look (each takes its lock, its staging state and a place
/// in the queue of what is buried, on the thread that submits).
const AT_A_LOOK: usize = 512;
/// Frames a copy must have gone unasked for, beside the idle time.
const IDLE_FRAMES: u64 = 30;
/// Milliseconds a copy whose title memory was not all mapped is left out of the passes.
const SKIP_MS: u64 = 60_000;

/// The floor for a `DILIH_COMMIT_ROOM_MB` of `given_mb`: none (off) unset or for 0, at most
/// 64 GB. (2,048 is the commit under which no texture is parked any more.)
pub(crate) fn floor_of(given_mb: Option<u64>) -> u64 {
    given_mb.unwrap_or(0).min(65_536) * MB
}

/// The commit left under which the guard works (bytes; 0: off).
pub(crate) fn floor() -> u64 {
    static FLOOR: OnceLock<u64> = OnceLock::new();
    *FLOOR.get_or_init(|| floor_of(std::env::var("DILIH_COMMIT_ROOM_MB").ok().and_then(|v| v.trim().parse().ok())))
}

/// The idle time for a `DILIH_COMMIT_IDLE_S` of `given_s`: 120 s unset (a camera that cuts
/// away and back within two minutes finds its textures), 10 s at least (the governor's own
/// idle time, which the letting go asks again).
pub(crate) fn idle_ms_of(given_s: Option<u64>) -> u64 {
    given_s.unwrap_or(120).clamp(10, 3600) * 1000
}

fn idle_ms() -> u64 {
    static MS: OnceLock<u64> = OnceLock::new();
    *MS.get_or_init(|| idle_ms_of(std::env::var("DILIH_COMMIT_IDLE_S").ok().and_then(|v| v.trim().parse().ok())))
}

/// What a look decides, with `left` bytes of commit left: whether the guard is on from
/// here, and how many bytes of copies to offer now. It starts under the `floor`, asks for
/// what is missing to `floor + margin` (at most `cap` at a time) and stops once that much
/// is left: no letting go and making again at one line.
pub(crate) fn plan(on: bool, left: u64, floor: u64, margin: u64, cap: u64) -> (bool, u64) {
    if floor == 0 || (!on && left >= floor) {
        return (false, 0);
    }
    match floor.saturating_add(margin).saturating_sub(left) {
        0 => (false, 0),
        need => (true, need.min(cap)),
    }
}

/// `items` (last use, bytes, what) with the longest unused first, at most `most` of them.
pub(crate) fn oldest_first<T>(mut items: Vec<(u64, u64, T)>, most: usize) -> Vec<(u64, u64, T)> {
    items.sort_by_key(|&(used, ..)| used);
    items.truncate(most);
    items
}

/// Of `offered` (bytes, whether its title memory is all mapped), in order, the places of
/// those to let go: the mapped ones until their bytes cover `need`; and how many were passed
/// over as not mapped before that.
pub(crate) fn mapped_covering(offered: &[(u64, bool)], need: u64) -> (Vec<usize>, u64) {
    let (mut picked, mut sum, mut passed) = (Vec::new(), 0u64, 0u64);
    for (i, &(bytes, mapped)) in offered.iter().enumerate() {
        if sum >= need {
            break;
        }
        if mapped {
            sum += bytes;
            picked.push(i);
        } else {
            passed += 1;
        }
    }
    (picked, passed)
}

/// The guard is on: the PC's commit is short.
static ON: AtomicBool = AtomicBool::new(false);
/// A pass runs on its own thread now.
static BUSY: AtomicBool = AtomicBool::new(false);
/// When the next pass may start (ms).
static NEXT_MS: AtomicU64 = AtomicU64::new(0);
/// Since the start: times on; passes; copies let go and their bytes; copies passed over as
/// not all mapped; bytes of spare ray-tracing memory let go while on; the commit left at
/// the last look (bytes).
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// The title textures a pass chose, let go at the next look.
static PENDING: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Title textures whose memory was not all mapped, and until when they are left out (ms).
static SKIPPED: Mutex<Option<HashMap<usize, u64>>> = Mutex::new(None);

/// Whether the PC's commit is short now (and the guard is not off).
pub(crate) fn on() -> bool {
    ON.load(Relaxed)
}

/// For the memory-by-owner line: the floor, whether on, then [`COUNTS`].
pub(crate) fn figures() -> (u64, bool, [u64; 7]) {
    (floor(), on(), std::array::from_fn(|i| COUNTS[i].load(Relaxed)))
}

/// Once a second, from the host's sweep (the thread that submits).
pub(crate) fn tick() {
    let floor = floor();
    if floor == 0 {
        return;
    }
    let now = crate::host::now_ms();
    // What the last pass chose: let go here, between submissions, as the sweep's own, a part
    // at each look.
    let (chosen, left_over): (Vec<usize>, bool) = {
        let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        let n = pending.len().min(AT_A_LOOK);
        let part: Vec<usize> = pending.drain(..n).collect();
        (part, !pending.is_empty())
    };
    if !chosen.is_empty() {
        let (_, went, bytes) = crate::resource::released_retire(&chosen);
        COUNTS[2].fetch_add(went, Relaxed);
        COUNTS[3].fetch_add(bytes, Relaxed);
    }
    let Some((_, under_limit)) = crate::residency::system_free() else { return };
    // (`DILIH_COMMIT_GROWABLE=1`) With what the page files can still grow by.
    let growable = super::pagefile::counted();
    let left = under_limit.saturating_add(growable);
    COUNTS[6].store(left, Relaxed);
    let was = ON.load(Relaxed);
    let (on, need) = plan(was, left, floor, MARGIN, PASS_CAP);
    ON.store(on, Relaxed);
    if on != was {
        say(on, under_limit, growable, floor);
    }
    if !on {
        return;
    }
    COUNTS[5].fetch_add(crate::hwrt::trim_spares(true), Relaxed);
    if need > 0 && !left_over && now >= NEXT_MS.load(Relaxed) && !BUSY.swap(true, Relaxed) {
        NEXT_MS.store(now + PASS_EVERY_MS, Relaxed);
        let spawned = std::thread::Builder::new().name("dilih-commit-guard".into()).spawn(move || {
            if pass(need) == 0 {
                NEXT_MS.store(crate::host::now_ms() + PASS_EMPTY_MS, Relaxed);
            }
            BUSY.store(false, Relaxed);
        });
        if spawned.is_err() {
            BUSY.store(false, Relaxed);
        }
    }
}

/// One pass, for `need` bytes: the idle copies, the longest idle first, and of them the ones
/// whose title memory is all mapped, until they cover `need`. How many it chose.
fn pass(need: u64) -> usize {
    COUNTS[1].fetch_add(1, Relaxed);
    let now = crate::host::now_ms();
    let skipped: HashMap<usize, u64> = {
        let mut skipped = SKIPPED.lock().unwrap_or_else(|e| e.into_inner());
        let map = skipped.get_or_insert_with(HashMap::new);
        map.retain(|_, until| *until > now);
        map.clone()
    };
    let idle = crate::resource::idle_copies(idle_ms(), IDLE_FRAMES, PASS_MOST, &|at| skipped.contains_key(&at));
    // (Out of the textures' lock: the views' record, and the host where that says in part.)
    // Asked in order until the mapped ones cover the need.
    let mut offered: Vec<(u64, bool)> = Vec::with_capacity(idle.len());
    let mut sum = 0u64;
    for copy in &idle {
        if sum >= need {
            break;
        }
        let mapped =
            copy.memory.is_some_and(|(at, len)| len > 0 && crate::texture::mapped_bytes(at as *const u8, len as usize) >= len);
        if mapped {
            sum += copy.bytes;
        }
        offered.push((copy.bytes, mapped));
    }
    let (picked, passed) = mapped_covering(&offered, need);
    COUNTS[4].fetch_add(passed, Relaxed);
    if passed > 0 {
        let mut skipped = SKIPPED.lock().unwrap_or_else(|e| e.into_inner());
        let map = skipped.get_or_insert_with(HashMap::new);
        for (copy, _) in idle.iter().zip(&offered).filter(|(_, offer)| !offer.1) {
            map.insert(copy.at, now + SKIP_MS);
        }
    }
    let chosen = picked.len();
    if chosen > 0 {
        PENDING.lock().unwrap_or_else(|e| e.into_inner()).extend(picked.into_iter().map(|i| idle[i].at));
    }
    chosen
}

/// Each change is said once. `left`: the commit left under the limit of now; `growable`: what
/// is counted beside it of the page files' room to grow.
fn say(on: bool, left: u64, growable: u64, floor: u64) {
    let grow = if super::pagefile::on() {
        format!(" and {} MB the page files can still grow by (DILIH_COMMIT_GROWABLE=1)", growable / MB)
    } else {
        String::new()
    };
    if on {
        let n = COUNTS[0].fetch_add(1, Relaxed) + 1;
        tracing::info!(
            "commit guard on: {} MB of the PC's commit left{grow}, under the {} MB of DILIH_COMMIT_ROOM_MB (time {n} since the \
             start): \
             host copies of textures that no slot shows and no list holds, not asked for in {} s (DILIH_COMMIT_IDLE_S) and \
             with all of their title memory mapped (the next draw makes them again whole) go, the longest idle first, at \
             most {} MB every {} s, until {} MB are left; spare ray-tracing build memory goes after 2 s \
             (DILIH_COMMIT_ROOM_MB unset or 0: none of it)",
            left / MB,
            floor / MB,
            idle_ms() / 1000,
            PASS_CAP / MB,
            PASS_EVERY_MS / 1000,
            (floor + MARGIN) / MB,
        );
    } else {
        tracing::info!(
            "commit guard off: {} MB of the PC's commit left again{grow}; since the start: on {} times, {} passes, {} copies of \
             textures let go ({} MB), {} passed over as their title memory was not all mapped, {} MB of spare ray-tracing \
             memory let go",
            left / MB,
            COUNTS[0].load(Relaxed),
            COUNTS[1].load(Relaxed),
            COUNTS[2].load(Relaxed),
            COUNTS[3].load(Relaxed) / MB,
            COUNTS[4].load(Relaxed),
            COUNTS[5].load(Relaxed) / MB,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    #[test]
    fn the_guard_is_off_unless_a_floor_is_given() {
        assert_eq!(floor_of(None), 0);
        assert_eq!(floor_of(Some(0)), 0);
        assert_eq!(floor_of(Some(2048)), 2 * GB);
        assert_eq!(floor_of(Some(3072)), 3 * GB);
        assert_eq!(floor_of(Some(u64::MAX)), 64 * GB);
        assert_eq!(idle_ms_of(None), 120_000);
        assert_eq!(idle_ms_of(Some(1)), 10_000, "never under the governor's own idle time");
        assert_eq!(idle_ms_of(Some(60)), 60_000);
    }

    #[test]
    fn the_guard_starts_under_the_floor_and_stops_a_margin_above_it() {
        let (floor, margin, cap) = (2 * GB, GB, 256 * MB);
        // Room: nothing, and it does not start between the floor and the margin.
        assert_eq!(plan(false, 5 * GB, floor, margin, cap), (false, 0));
        assert_eq!(plan(false, floor, floor, margin, cap), (false, 0), "at the floor is not under it");
        assert_eq!(plan(false, 2 * GB + 500 * MB, floor, margin, cap), (false, 0));
        // Under the floor: on, a pass's worth at most.
        assert_eq!(plan(false, 700 * MB, floor, margin, cap), (true, cap));
        // On, between the floor and the margin: still on, for what is missing.
        assert_eq!(plan(true, 2 * GB + 924 * MB, floor, margin, cap), (true, 100 * MB));
        // A margin above: off.
        assert_eq!(plan(true, 3 * GB, floor, margin, cap), (false, 0));
        assert_eq!(plan(true, 8 * GB, floor, margin, cap), (false, 0));
        // Off by its switch, whatever is left.
        assert_eq!(plan(true, 0, 0, margin, cap), (false, 0));
    }

    #[test]
    fn the_longest_idle_come_first_and_no_more_than_asked() {
        let items = vec![(30, 100, 'a'), (10, 50, 'b'), (20, 80, 'c'), (40, 10, 'd')];
        let order = |v: Vec<(u64, u64, char)>| v.into_iter().map(|(.., c)| c).collect::<String>();
        assert_eq!(order(oldest_first(items.clone(), 10)), "bcad");
        assert_eq!(order(oldest_first(items.clone(), 2)), "bc");
        assert_eq!(order(oldest_first(items, 0)), "");
    }

    /// Run AO15a's shape: 0.7 GB of commit left, the floor at 2 GB: passes of 256 MB until
    /// 3 GB are left, each taking only copies that can be made again whole.
    #[test]
    fn only_copies_whose_title_memory_is_all_mapped_go_until_the_need_is_covered() {
        // (bytes, mapped), the longest idle first.
        let offered = [(100 * MB, false), (60 * MB, true), (50 * MB, true), (10 * MB, false), (200 * MB, true), (70 * MB, true)];
        // 256 MB wanted: the first three mapped ones cover it; the two unmapped before them are passed over.
        assert_eq!(mapped_covering(&offered, 256 * MB), (vec![1, 2, 4], 2));
        // 100 MB: two, and only the unmapped one before them counts.
        assert_eq!(mapped_covering(&offered, 100 * MB), (vec![1, 2], 1));
        // Nothing wanted, nothing taken.
        assert_eq!(mapped_covering(&offered, 0), (vec![], 0));
        // None mapped: none goes, however short the commit.
        assert_eq!(mapped_covering(&[(GB, false), (GB, false)], GB), (vec![], 2));
        // More wanted than there is: all the mapped ones.
        assert_eq!(mapped_covering(&offered, 64 * GB), (vec![1, 2, 4, 5], 2));
    }
}
