//! The lanes kept filled while memory is short (`DILIH_LANES_PRESSED`; on by default since
//! 2026-12-03, tested in the pan bench AO113 and the live A/B AO114; `=0` off: the PC's lanes
//! emptied while commit is short, the card's lane filled only under four fifths of its budget,
//! the thread below normal priority, as before).
//!
//! In the pan benches (AO107, d5b57c5cc) the lanes stood empty for the whole pan: the PC's
//! commit left was 320 to 1,700 MB from the world's first seconds on (under the 1.5 GiB of
//! `crate::residency::critical_commit`, with the page files able to grow by 23 GB), and the card
//! was at 78 to 95 % of its budget (over the 80 % the card's lane is filled under). So "made
//! ahead" stopped and every ask was made by the asker: 9,000 in the 100 s of the pan, 0.8 ms
//! each, on the threads that record and submit lists; the smoothness lines put a fifth of the
//! slow frames' lost time on them.
//!
//! An empty lane saves no memory: the asker makes the same buffer, in the same heap, a moment
//! later. What a lane holds beyond that is its ready buffers. With the switch:
//!
//! * the PC's lanes keep a quarter of their cap ([`Room::Quarter`], 17 MB at most over the three)
//!   while commit is short, and are emptied as before only under [`FLOOR`] of commit left (the
//!   floor uploads stop at, `residency::has_upload_reserve`) or after an allocation was refused;
//! * the card's lane is filled while [`CARD_FREE`] of the card's budget stays free past its
//!   ready bytes (16 MB at most);
//! * the thread runs at normal priority: under the pan's load (500 ms of CPU a frame on 8 cores)
//!   a thread below normal is the last to run, and a lane it does not fill is no lane.
//!
//! A buffer handed out is the one the asker would have made: the same heap, flags, size and
//! state, new (never handed out before), made resident and mapped by the standby thread, as
//! `standby` says. Nothing about it changes with the switch; only when lanes hold some.
//!
//! [`say`] writes a line every 5 s, with the switch on or off: per lane the asks served ready
//! and made by the asker (their milliseconds, the longest), what was made ahead and its mean
//! cost, the milliseconds the askers were spared (served times that mean), and how often
//! pressure held a fill back.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Commit left under which the PC's lanes are emptied even with the switch (bytes).
pub(super) const FLOOR: u64 = 512 << 20;

/// Bytes of the card's budget that stay free past a lane's ready bytes, with the switch.
pub(super) const CARD_FREE: u64 = 512 << 20;

/// Whether the lanes keep serving under pressure: on unless `DILIH_LANES_PRESSED=0` (off in
/// unit tests, which start no thread).
pub(super) fn on() -> bool {
    if cfg!(test) {
        return false;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_LANES_PRESSED"))
}

/// What the PC's lanes may hold now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Room {
    /// Their caps (commit is not short).
    All,
    /// A quarter of their caps (commit short, above [`FLOOR`]; with the switch).
    Quarter,
    /// Nothing: emptied and not filled.
    None,
}

/// The PC's lanes' room: `pressed` (the switch), whether commit is short
/// (`residency::critical_commit`), whether an allocation was refused lately, the commit left.
pub(super) fn pc_room(pressed: bool, critical: bool, refused: bool, commit_left: u64) -> Room {
    if !critical {
        Room::All
    } else if !pressed || refused || commit_left < FLOOR {
        Room::None
    } else {
        Room::Quarter
    }
}

/// How many a lane of cap `cap` may hold in `room`.
pub(super) fn limit(room: Room, cap: usize) -> usize {
    match room {
        Room::All => cap,
        Room::Quarter => (cap / 4).max(1),
        Room::None => 0,
    }
}

/// Whether the card's lane may be filled: with the switch while [`CARD_FREE`] stays free past the
/// lane's `ready` bytes and one more `size`; without, under `hundredths` of the budget, as before.
pub(super) fn card_room(pressed: bool, [budget, used]: [u64; 2], ready: u64, size: u64, hundredths: u64) -> bool {
    if pressed {
        used.saturating_add(ready).saturating_add(size).saturating_add(CARD_FREE) <= budget
    } else {
        used + size <= budget / 100 * hundredths
    }
}

/// Per lane, since the start: served ready, made by the asker, their microseconds, the longest
/// since the last line; made ahead and their microseconds.
static LANE: [[AtomicU64; 6]; 4] = [const { [const { AtomicU64::new(0) }; 6] }; 4];
const SERVED: usize = 0;
const MISSED: usize = 1;
const MISSED_US: usize = 2;
const LONGEST: usize = 3;
const MADE: usize = 4;
const MADE_US: usize = 5;

/// Fills held back since the start: the PC's lanes emptied for commit, the PC's lanes held to a
/// quarter, the card's lane by its budget.
static HELD: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// An ask of lane `lane`: served ready, or made by the asker in `us`.
pub(super) fn asked(lane: usize, served: bool, us: u64) {
    let Some(l) = LANE.get(lane) else { return };
    if served {
        l[SERVED].fetch_add(1, Relaxed);
    } else {
        l[MISSED].fetch_add(1, Relaxed);
        l[MISSED_US].fetch_add(us, Relaxed);
        l[LONGEST].fetch_max(us, Relaxed);
    }
}

/// A buffer of lane `lane` made ahead in `us`.
pub(super) fn made(lane: usize, us: u64) {
    let Some(l) = LANE.get(lane) else { return };
    l[MADE].fetch_add(1, Relaxed);
    l[MADE_US].fetch_add(us, Relaxed);
}

/// The PC's lanes were looked at in `room` (once per round of the filling thread).
pub(super) fn pc_held(room: Room) {
    match room {
        Room::All => {}
        Room::Quarter => {
            HELD[1].fetch_add(1, Relaxed);
        }
        Room::None => {
            HELD[0].fetch_add(1, Relaxed);
        }
    }
}

/// The card's lane was short and not filled for its budget.
pub(super) fn card_held() {
    HELD[2].fetch_add(1, Relaxed);
}

/// The lanes' names in the line, in `standby::LANES`' order.
const NAMES: [&str; 4] = ["scratch 256 KiB", "scratch 4 MiB", "shared 64 KiB", "card 64 KiB"];

/// What the line compares: per lane the counters, and the held-back counts.
type Snapshot = ([[u64; 6]; 4], [u64; 3]);

/// The line's text for the window between `before` and `now` (`secs` long), with what the lanes
/// hold `ready` (count, MB) and the pressure seen at the line (`commit_mb`, `card_free_mb`).
fn line(pressed: bool, secs: f64, before: &Snapshot, now: &Snapshot, ready: (usize, u64), commit_mb: u64, card_free_mb: Option<u64>) -> String {
    let d = |lane: usize, k: usize| now.0[lane][k].saturating_sub(before.0[lane][k]);
    let ms = |us: u64| us as f64 / 1000.0;
    let mut lanes = String::new();
    let (mut served, mut missed, mut missed_us, mut made, mut made_us, mut spared_us) = (0, 0, 0, 0, 0, 0.0);
    for (lane, name) in NAMES.iter().enumerate() {
        let (s, m, mu, longest, a, au) = (d(lane, SERVED), d(lane, MISSED), d(lane, MISSED_US), now.0[lane][LONGEST], d(lane, MADE), d(lane, MADE_US));
        // What a served ask spared its asker: the mean cost of one made ahead in the window, else
        // the mean of one made by an asker (no line of nothing).
        let each = if a > 0 { au as f64 / a as f64 } else if m > 0 { mu as f64 / m as f64 } else { 0.0 };
        spared_us += s as f64 * each;
        (served, missed, missed_us, made, made_us) = (served + s, missed + m, missed_us + mu, made + a, made_us + au);
        lanes.push_str(&format!(
            "; {name}: {s} served ready, {m} made by the asker ({:.1} ms, the longest {:.1} ms), {a} made ahead ({:.2} ms each)",
            ms(mu),
            ms(longest),
            ms(each as u64),
        ));
    }
    let held = |k: usize| now.1[k].saturating_sub(before.1[k]);
    format!(
        "buffers asked of the lanes, last {secs:.0} s (DILIH_LANES_PRESSED={}): {served} served ready, {missed} made by the asker \
         ({:.1} ms on the asking threads), {made} made ahead ({:.1} ms on the standby thread); the askers were spared about {:.1} ms{lanes}. \
         Rounds with the PC's lanes emptied for commit {}, held to a quarter {}; card fills held back for its budget {}; ready now {} \
         ({} MB); commit left {commit_mb} MB, the card {} MB free",
        u8::from(pressed),
        ms(missed_us),
        ms(made_us),
        spared_us / 1000.0,
        held(0),
        held(1),
        held(2),
        ready.0,
        ready.1 >> 20,
        card_free_mb.map_or_else(|| "-".to_string(), |mb| mb.to_string()),
    )
}

fn snapshot() -> Snapshot {
    (std::array::from_fn(|l| std::array::from_fn(|k| LANE[l][k].load(Relaxed))), std::array::from_fn(|k| HELD[k].load(Relaxed)))
}

/// The line, every 5 s (called once a second by the sweep), when anything was asked.
pub(super) fn say(ready: impl FnOnce() -> (usize, u64), card: Option<[u64; 2]>) {
    use std::sync::Mutex;
    static LAST: Mutex<Option<(std::time::Instant, Snapshot)>> = Mutex::new(None);
    let Ok(mut last) = LAST.try_lock() else { return };
    let now = std::time::Instant::now();
    let snap = snapshot();
    let Some((then, before)) = last.as_ref() else {
        *last = Some((now, snap));
        return;
    };
    let secs = now.duration_since(*then).as_secs_f64();
    if secs < 5.0 {
        return;
    }
    let asked: u64 = (0..4).map(|l| snap.0[l][SERVED] + snap.0[l][MISSED]).sum::<u64>()
        - (0..4).map(|l| before.0[l][SERVED] + before.0[l][MISSED]).sum::<u64>();
    if asked > 0 {
        let text = line(
            on(),
            secs,
            before,
            &snap,
            ready(),
            crate::residency::commit_left_now() >> 20,
            card.map(|[budget, used]| budget.saturating_sub(used) >> 20),
        );
        tracing::info!("{text}");
    }
    for l in &LANE {
        l[LONGEST].store(0, Relaxed);
    }
    *last = Some((now, snapshot()));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Off, the PC's lanes are emptied while commit is short and full otherwise, as before; on,
    /// a quarter is kept above the floor, nothing under it or after a refusal.
    #[test]
    fn the_pcs_lanes_by_commit() {
        const GB: u64 = 1 << 30;
        assert_eq!(pc_room(false, false, false, 10 * GB), Room::All);
        assert_eq!(pc_room(false, true, false, GB), Room::None, "off: as before");
        assert_eq!(pc_room(true, false, false, 10 * GB), Room::All);
        assert_eq!(pc_room(true, true, false, GB), Room::Quarter);
        assert_eq!(pc_room(true, true, false, FLOOR), Room::Quarter);
        assert_eq!(pc_room(true, true, false, FLOOR - 1), Room::None, "under the floor: emptied");
        assert_eq!(pc_room(true, true, true, GB), Room::None, "an allocation was refused: emptied");
        assert_eq!(limit(Room::All, 512), 512);
        assert_eq!(limit(Room::Quarter, 512), 128);
        assert_eq!(limit(Room::Quarter, 8), 2);
        assert_eq!(limit(Room::Quarter, 2), 1, "a lane keeps one at least");
        assert_eq!(limit(Room::None, 512), 0);
    }

    /// Off, the card's lane fills under four fifths of the budget, as before; on, while 512 MB
    /// stay free past what it holds.
    #[test]
    fn the_cards_lane_by_budget() {
        const MB: u64 = 1 << 20;
        let budget = 14_817 * MB;
        // AO107 in the pan: 82 to 95 % of the budget in use.
        let used = budget / 100 * 95;
        assert!(!card_room(false, [budget, used], 0, 64 << 10, 80), "off: none over 80 %");
        assert!(card_room(true, [budget, used], 16 * MB, 64 << 10, 80), "on: 740 MB free is room");
        let full = budget - CARD_FREE;
        assert!(!card_room(true, [budget, full], 0, 64 << 10, 80), "on: the last 512 MB stay free");
        assert!(card_room(true, [budget, full - (64 << 10)], 0, 64 << 10, 80));
        assert!(!card_room(true, [budget, full - (64 << 10)], 64 << 10, 64 << 10, 80), "what it holds counts");
        assert!(card_room(false, [budget, budget / 2], 0, 64 << 10, 80));
    }

    /// The line sums the lanes, prices what was served at what making one ahead cost, and says
    /// the pressure it saw.
    #[test]
    fn the_line_sums_and_prices() {
        let mut before: Snapshot = ([[0; 6]; 4], [0; 3]);
        before.0[2][SERVED] = 10;
        let mut now = before;
        // Shared 64 KiB: 40 served, 5 made by the asker (4 ms), 20 made ahead (10 ms: 0.5 each).
        now.0[2][SERVED] = 50;
        now.0[2][MISSED] = 5;
        now.0[2][MISSED_US] = 4000;
        now.0[2][LONGEST] = 1500;
        now.0[2][MADE] = 20;
        now.0[2][MADE_US] = 10_000;
        // Card: 2 served, none made ahead in the window, 1 made by the asker in 300 us.
        now.0[3][SERVED] = 2;
        now.0[3][MISSED] = 1;
        now.0[3][MISSED_US] = 300;
        now.1 = [3, 4, 5];
        let text = line(true, 5.0, &before, &now, (7, 3 << 20), 900, Some(700));
        assert!(text.contains("(DILIH_LANES_PRESSED=1): 42 served ready, 6 made by the asker (4.3 ms on the asking threads)"), "{text}");
        assert!(text.contains("20 made ahead (10.0 ms on the standby thread)"), "{text}");
        // 40 x 0.5 ms + 2 x 0.3 ms.
        assert!(text.contains("spared about 20.6 ms"), "{text}");
        assert!(text.contains("shared 64 KiB: 40 served ready, 5 made by the asker (4.0 ms, the longest 1.5 ms), 20 made ahead (0.50 ms each)"), "{text}");
        assert!(text.contains("emptied for commit 3, held to a quarter 4; card fills held back for its budget 5; ready now 7 (3 MB); commit left 900 MB, the card 700 MB free"), "{text}");
    }
}
