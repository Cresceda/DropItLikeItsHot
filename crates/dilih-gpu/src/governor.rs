//! The card-memory governor (`DILIH_VRAM_GOVERNOR`; on by default; `=0`
//! turns it off).
//!
//! Without it the card only ever takes: host copies of textures are made on
//! the card whenever something draws them (only the queue of textures picked
//! by index asks whether there is room), texture blocks and page heaps grow
//! past the room line, and a copy a descriptor slot still shows is never let
//! go, however long no draw has shown that slot. On a 12 GB card the card's
//! memory in use passes the budget the system gives the process, and the
//! system then moves our memory into the PC's behind our back, or a list
//! fails for want of memory.
//!
//! With it, three rules, all measured against the live budget the system
//! gives (`QueryVideoMemoryInfo`, read again once a second):
//! - The line: the budget less [`keep_free`] (512 MB unless
//!   `DILIH_VRAM_KEEP_FREE_MB` says another), and with frame generation asked
//!   for at most 80 % of the budget (it takes 1.5 to 2 GB of the card for
//!   itself after the textures are placed; `DILIH_VRAM_CEILING_PERCENT` sets
//!   that share for every run). The queue of textures picked by index weighs
//!   against this line instead of its share of the budget.
//! - Parked textures (`crate::pool`): a new texture block or page heap is made
//!   on the card only while the card's use, with what is kept for buffer
//!   copies and render targets not made yet, stays under the line. A copy
//!   that fits no hole on the card then is made whole in the PC's memory
//!   ("parked"): the card's shaders read it over the bus. It is never made
//!   smaller: the picture stays sharp, slower to sample, never blurred. The
//!   parked blocks have limits of their own ([`park_room`]).
//! - Released slots: while the card is over the line, title slots that a
//!   draw's table showed once but has not for [`release_frames`] frames, and
//!   that show an idle copy no other slot shows, go back to null; the copy is
//!   then let go (`crate::resource::released_retire`). A draw that reads such
//!   a slot through its table again makes the slot, and the copy, again.
//!   Slots only shaders pick by index are never released (nothing would make
//!   them again but the pass over them; letting those go by what shaders were
//!   seen to read made foliage flicker elsewhere).
//!
//! A line every ten seconds says what it did (`dilih_gpu::governor`, info).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

const MB: u64 = 1 << 20;
const GB: u64 = 1 << 30;

/// Whether the governor is on (`DILIH_VRAM_GOVERNOR`, on by default; `=0` turns it off).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::default_on("DILIH_VRAM_GOVERNOR");
        if on {
            tracing::info!(
                keep_free_mb = keep_free() >> 20,
                ceiling_percent = ceiling_percent().unwrap_or(100),
                park_max_mb = park_max() >> 20,
                release_frames = release_frames(),
                "card-memory governor on (DILIH_VRAM_GOVERNOR): the card's line is its live budget less what is kept free; \
                 over it new texture blocks are not made on the card, textures that fit no hole there are parked whole in \
                 the PC's memory, and slots no draw has shown for a while are released"
            );
        }
        on
    })
}

/// Bytes of the card's budget the governor's line leaves free
/// (`DILIH_VRAM_KEEP_FREE_MB`, default 512, at most 4096; 768 / 1024 with
/// the low-VRAM profile's low / tight tier, `crate::lowvram`).
pub(crate) fn keep_free() -> u64 {
    static KEEP: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *KEEP.get_or_init(|| {
        std::env::var("DILIH_VRAM_KEEP_FREE_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(crate::lowvram::caps().keep_free_mb * MB, |mb| mb.min(4096) * MB)
    })
}

/// Whether frame generation is asked for (DLSS or FSR): it takes its part of
/// the card after the world's textures are placed.
fn framegen_asked() -> bool {
    let one = |name: &str| std::env::var(name).is_ok_and(|v| v.trim() == "1");
    one("DILIH_FRAMEGEN") || one("DILIH_FSR_FRAMEGEN")
}

/// The most of the budget, in percent, the line may come to:
/// `DILIH_VRAM_CEILING_PERCENT` (50 to 98) if given, else 80 with frame
/// generation asked for, else none (the budget less [`keep_free`] alone).
pub(crate) fn ceiling_percent() -> Option<u64> {
    static CEILING: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *CEILING.get_or_init(|| {
        let given = std::env::var("DILIH_VRAM_CEILING_PERCENT").ok().and_then(|v| v.trim().parse::<u64>().ok());
        ceiling_of(given, framegen_asked())
    })
}

/// [`ceiling_percent`] without the environment.
fn ceiling_of(given: Option<u64>, framegen: bool) -> Option<u64> {
    match given {
        Some(percent) => Some(percent.clamp(50, 98)),
        None if framegen => Some(80),
        None => None,
    }
}

/// The governor's line for a card with a live budget of `budget` bytes.
pub(crate) fn line(budget: u64) -> u64 {
    line_of(budget, keep_free(), ceiling_percent())
}

/// [`line`] from its parts: the budget less `keep` (at most half of it),
/// and no more than `ceiling` percent of the budget where one is given.
pub(crate) fn line_of(budget: u64, keep: u64, ceiling: Option<u64>) -> u64 {
    let by_margin = budget - keep.min(budget / 2);
    match ceiling {
        Some(percent) => by_margin.min(budget / 100 * percent),
        None => by_margin,
    }
}

/// The bytes new card blocks may take until the next look: what the line
/// leaves above the card's use (`used`) and what is kept (`kept`, for buffer
/// copies and render targets not made yet). The system's figure lags the
/// blocks just made: the use at the last look (`used_then`) with the bytes
/// made since (`made_since`) counts when it is higher.
pub(crate) fn grow_room(line: u64, used: u64, kept: u64, used_then: u64, made_since: u64) -> u64 {
    let seen = used.max(used_then.saturating_add(made_since));
    line.saturating_sub(seen.saturating_add(kept))
}

/// What the parked blocks leave free of the PC's memory shared with the card:
/// a quarter of its budget, between 1.5 and 3 GB, and no more than half.
pub(crate) fn shared_keep_free(shared_budget: u64) -> u64 {
    (shared_budget / 4).clamp(3 * GB / 2, 3 * GB).min(shared_budget / 2)
}

/// The PC's memory as the parked blocks weigh it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pc {
    /// The budget of the memory shared with the card, and its use (0, 0: not known).
    pub(crate) shared_budget: u64,
    pub(crate) shared_used: u64,
    /// Free physical memory and commit left (`None`: not known).
    pub(crate) free_physical: Option<u64>,
    pub(crate) free_commit: Option<u64>,
    /// An allocation failed for want of memory a moment ago, or commit is
    /// nearly gone (`crate::residency::critical_commit`).
    pub(crate) critical: bool,
}

/// Free physical memory under which no parked block is made.
const PARK_PHYSICAL_FLOOR: u64 = GB;
/// Commit left under which no parked block is made.
const PARK_COMMIT_FLOOR: u64 = 2 * GB;

/// The bytes new parked blocks may take until the next look, with `parked`
/// bytes of them alive and at most `most` in all.
pub(crate) fn park_room(pc: Pc, parked: u64, most: u64) -> u64 {
    if pc.critical
        || pc.free_physical.is_some_and(|free| free < PARK_PHYSICAL_FLOOR)
        || pc.free_commit.is_some_and(|free| free < PARK_COMMIT_FLOOR)
    {
        return 0;
    }
    let mut room = most.saturating_sub(parked);
    if pc.shared_budget > 0 {
        let cap = pc.shared_budget - shared_keep_free(pc.shared_budget);
        room = room.min(cap.saturating_sub(pc.shared_used));
    }
    if let Some(free) = pc.free_commit {
        room = room.min(free - PARK_COMMIT_FLOOR);
    }
    room
}

/// The most bytes of parked blocks (`DILIH_VRAM_PARK_MAX_MB`, default 4096;
/// the low-VRAM profile's tight tier 3072, a PC of 16 GB or less 2048).
pub(crate) fn park_max() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("DILIH_VRAM_PARK_MAX_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(crate::lowvram::caps().park_max_mb * MB, |mb| mb * MB)
    })
}

/// Frames a title slot must have gone without a draw's table showing it
/// before it may be released (`DILIH_SLOT_RELEASE_FRAMES`, default 900, 480
/// with the low-VRAM profile's minimal tier, `crate::lowvram`; at
/// least 240: a slot shown within the last 240 frames still counts as a
/// table's for the queue of textures picked by index).
pub(crate) fn release_frames() -> u64 {
    static FRAMES: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *FRAMES.get_or_init(|| {
        let given = std::env::var("DILIH_SLOT_RELEASE_FRAMES").ok().and_then(|v| v.trim().parse::<u64>().ok());
        release_frames_of(given, crate::lowvram::caps().slot_release_frames)
    })
}

/// [`release_frames`] for a switch `given` or not and the profile's `default`: at least 240
/// either way.
fn release_frames_of(given: Option<u64>, default: u64) -> u64 {
    given.unwrap_or(default).max(240)
}

/// Milliseconds a copy must have gone unasked for before its slots are
/// released.
pub(crate) const RELEASE_IDLE_MS: u64 = 10_000;
/// Frames likewise.
pub(crate) const RELEASE_IDLE_FRAMES: u64 = 30;

/// Whether a slot's table stamp (`frame + 1` in the bits of `mask`, 0:
/// never shown) lies more than `frames` frames before `frame`. Never shown
/// is not old: such a slot is one only shaders pick by index.
pub(crate) fn stamp_older(stamp: u32, mask: u32, frame: u64, frames: u64) -> bool {
    let stamp = stamp & mask;
    if stamp == 0 {
        return false;
    }
    let now = (frame as u32).wrapping_add(1) & mask;
    u64::from(now.wrapping_sub(stamp) & mask) > frames
}

/// What a release pass does: whether releasing goes on from here and how many
/// bytes to let go now. It starts once the counted use reaches the line, then
/// lets go of what lies above the line less `margin`, at most `cap` a pass,
/// and stops once under it (no freeing and making again at one line).
pub(crate) fn release_plan(releasing: bool, counted: u64, line: u64, margin: u64, cap: u64) -> (bool, u64) {
    if !releasing && counted < line {
        return (false, 0);
    }
    match counted.saturating_sub(line.saturating_sub(margin)) {
        0 => (false, 0),
        need => (true, need.min(cap)),
    }
}

/// Of `candidates` (copy, bytes, last use), the copies to release, the
/// longest unused first, until their bytes cover `need`.
pub(crate) fn oldest_covering(mut candidates: Vec<(usize, u64, u64)>, need: u64) -> Vec<usize> {
    candidates.sort_by_key(|&(_, _, used)| used);
    let mut sum = 0u64;
    let mut out = Vec::new();
    for (at, bytes, _) in candidates {
        if sum >= need {
            break;
        }
        sum += bytes;
        out.push(at);
    }
    out
}

/// Since the start: slots released, the copies they showed, and the copies
/// (and their bytes) let go after their slots were.
pub(crate) static RELEASED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Release passes that found nothing to release, and passes in all.
static PASSES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Releasing goes on ([`release_plan`]); a pass runs on its own thread now.
static RELEASING: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);
/// When the next pass may start (ms).
static NEXT_MS: AtomicU64 = AtomicU64::new(0);

/// Copies whose slots were released and which were not let go yet (a slot's
/// old view is held until the submissions running then have finished): the
/// title texture and until when it is tried (ms).
static PENDING: std::sync::Mutex<Vec<(usize, u64)>> = std::sync::Mutex::new(Vec::new());

/// The share of the budget released down to under the line.
const MARGIN_PERCENT: u64 = 6;
/// The most bytes one pass releases.
const PASS_CAP: u64 = 256 * MB;

/// Once a second, from the host's sweep: the copies whose slots were released
/// last time are let go, a release pass is begun when the card is over the
/// line, and every ten seconds the line is said.
pub(crate) fn tick(memory: Option<[u64; 4]>) {
    if !on() {
        return;
    }
    let now = crate::host::now_ms();
    retire_pending(now);
    let Some([budget, used, ..]) = memory else {
        return;
    };
    let line = line(budget);
    let counted = counted_use(used);
    let (line, margin, cap) = pressure_now(budget, used, line);
    let (releasing, need) = release_plan(RELEASING.load(Relaxed), counted, line, margin, cap);
    RELEASING.store(releasing, Relaxed);
    // (The stats panel's figures, F3.)
    crate::menu::panel::note_governor(line, releasing);
    if need > 0 && now >= NEXT_MS.load(Relaxed) && !BUSY.swap(true, Relaxed) {
        let spawned = std::thread::Builder::new().name("dilih-slot-release".into()).spawn(move || {
            let found = release_pass(need);
            NEXT_MS.store(crate::host::now_ms() + if found > 0 { 2_000 } else { 15_000 }, Relaxed);
            BUSY.store(false, Relaxed);
        });
        if spawned.is_err() {
            BUSY.store(false, Relaxed);
        }
    }
    say(now, budget, used, counted, line);
}

/// `DILIH_PRESSURE_MARKS=1` (off unless given; from JustCity 22f660d, its `slot_pressure_limits`):
/// slots are released from lower on the card while the PC's memory is short, so that buffers
/// and targets find room on the card before Windows moves card memory into a PC that has no
/// commit to spare.
fn pressure_marks_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("DILIH_PRESSURE_MARKS");
        if on {
            tracing::info!(
                "card-memory governor: lower release marks under the PC's memory pressure (DILIH_PRESSURE_MARKS=1):                  70 % of the budget down to 60 % when pressed, 60 % down to 50 % (at least 512 MB a pass) when commit is                  nearly gone, at least 768 MB a pass over the budget"
            );
        }
        on
    })
}

/// How hard the PC's memory is pressed (`crate::residency`): 0 not, 1 pressed, 2 critical.
static PRESSURE_SAID: AtomicU64 = AtomicU64::new(0);

/// The release pass's line, margin and cap for this look ([`pressure_marks`] with the switch).
fn pressure_now(budget: u64, used: u64, line: u64) -> (u64, u64, u64) {
    let plain = (line, budget / 100 * MARGIN_PERCENT, PASS_CAP);
    if !pressure_marks_on() {
        return plain;
    }
    let (pressured, critical) = (crate::residency::pressured(), crate::residency::critical_commit());
    let level = if critical { 2 } else { u64::from(pressured) };
    if PRESSURE_SAID.swap(level, Relaxed) != level {
        tracing::info!(level, "card-memory governor: release marks for the PC's memory pressure (DILIH_PRESSURE_MARKS; 0 none, 1 pressed, 2 critical)");
    }
    pressure_marks(budget, plain, used >= budget, pressured, critical)
}

/// The release pass's `(line, margin, cap)` under the PC's memory pressure: pressed, releasing
/// starts at 70 % of `budget` at the latest and goes down to 60 %; critical, 60 % to 50 % and
/// at least 512 MB a pass; the card `over` its budget, at least 768 MB a pass. Never higher
/// marks than without pressure.
pub(crate) fn pressure_marks(budget: u64, (line, margin, cap): (u64, u64, u64), over: bool, pressured: bool, critical: bool) -> (u64, u64, u64) {
    let marks = if critical {
        Some((60, 50))
    } else if pressured {
        Some((70, 60))
    } else {
        None
    };
    let (line, margin) = match marks {
        Some((high, low)) => {
            let high = line.min(budget / 100 * high);
            let low = line.saturating_sub(margin).min(budget / 100 * low).min(high);
            (high, high - low)
        }
        None => (line, margin),
    };
    let cap = if over {
        cap.max(768 * MB)
    } else if critical {
        cap.max(512 * MB)
    } else {
        cap
    };
    (line, margin, cap)
}

/// The card's use as the queue of textures counts it: without what lies free
/// in our texture blocks and pages, with what is kept for buffer copies and
/// render targets not made yet.
fn counted_use(used: u64) -> u64 {
    used.saturating_sub(crate::pool::texture_room())
        + crate::shadow::card_room_kept()
        + crate::resource::targets_room_kept()
}

/// Lets go of the copies [`PENDING`] holds that nothing holds any more; the
/// others are tried again until their time is up.
fn retire_pending(now: u64) {
    let pending = std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()));
    if pending.is_empty() {
        return;
    }
    let ats: Vec<usize> = pending.iter().map(|&(at, _)| at).collect();
    let (done, went, bytes) = crate::resource::released_retire(&ats);
    RELEASED[2].fetch_add(went, Relaxed);
    RELEASED[3].fetch_add(bytes, Relaxed);
    let left: Vec<(usize, u64)> = pending.into_iter().filter(|(at, until)| !done.contains(at) && *until > now).collect();
    if !left.is_empty() {
        PENDING.lock().unwrap_or_else(|e| e.into_inner()).extend(left);
    }
}

/// One release pass, for `need` bytes: idle copies, the slots that show them,
/// and of the copies that only released slots show the oldest that cover
/// `need`. Returns the slots released.
fn release_pass(need: u64) -> u64 {
    PASSES[1].fetch_add(1, Relaxed);
    let frame = crate::frame::current();
    let frames = release_frames();
    // Copy (host texture pointer) -> title texture, bytes, last use.
    let idle = crate::resource::released_candidates(RELEASE_IDLE_MS, RELEASE_IDLE_FRAMES);
    if idle.is_empty() {
        PASSES[0].fetch_add(1, Relaxed);
        return 0;
    }
    let raws: std::collections::HashSet<usize> = idle.keys().copied().collect();
    let (mut slots, blocked) = crate::descriptor::slots_to_release(&raws, frame, frames);
    slots.retain(|raw, _| !blocked.contains(raw));
    let candidates: Vec<(usize, u64, u64)> =
        slots.keys().filter_map(|raw| idle.get(raw).map(|&(_, bytes, used)| (*raw, bytes, used))).collect();
    let chosen = oldest_covering(candidates, need);
    let mut released = 0u64;
    let mut copies = Vec::new();
    for raw in &chosen {
        let Some(list) = slots.get(raw) else { continue };
        let n = crate::descriptor::release_slots(list, *raw, frame, frames);
        if n > 0 {
            released += n;
            if let Some(&(at, ..)) = idle.get(raw) {
                copies.push(at);
            }
        }
    }
    if released == 0 {
        PASSES[0].fetch_add(1, Relaxed);
        return 0;
    }
    RELEASED[0].fetch_add(released, Relaxed);
    RELEASED[1].fetch_add(copies.len() as u64, Relaxed);
    // The slots' old views are held until the submissions running now have
    // finished: the copies go at the next ticks.
    let until = crate::host::now_ms() + 10_000;
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).extend(copies.into_iter().map(|at| (at, until)));
    released
}

/// The governor's line, every ten seconds.
fn say(now: u64, budget: u64, used: u64, counted: u64, line: u64) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let last = LAST.load(Relaxed);
    if now < last + 10_000 || LAST.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let park = crate::pool::park_figures();
    let r: [u64; 4] = std::array::from_fn(|i| RELEASED[i].load(Relaxed));
    let [empty, passes] = [0, 1].map(|i| PASSES[i].load(Relaxed));
    tracing::info!(
        "card-memory governor: budget {} MB, in use {} MB ({} MB counted with free block space out and reserves in), line {} MB \
         (keep {} MB free{}); card blocks may grow: {} ({} MB left, {} refused since the start); parked now: {} textures, {} MB \
         in {} blocks ({} MB free in them), {} parked since the start ({} MB), {} parked blocks refused for the PC's memory; \
         released since the start: {} slots of {} textures, {} copies let go ({} MB); release passes {} ({} found nothing){}",
        budget / MB,
        used / MB,
        counted / MB,
        line / MB,
        keep_free() / MB,
        ceiling_percent().map_or(String::new(), |p| format!(", at most {p} % of the budget")),
        if park.card_left >= 64 * MB { "yes" } else { "no" },
        if park.card_left == u64::MAX { 0 } else { park.card_left / MB },
        park.card_refused,
        park.parked,
        park.parked_bytes / MB,
        park.blocks,
        park.free / MB,
        park.made,
        park.made_bytes / MB,
        park.refused,
        r[0],
        r[1],
        r[2],
        r[3] / MB,
        passes,
        empty,
        if RELEASING.load(Relaxed) { "; releasing" } else { "" },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_marks_come_down_with_the_pcs_memory_pressure() {
        let budget = 10_000 * MB;
        let plain = (9_488 * MB, 600 * MB, PASS_CAP);
        assert_eq!(pressure_marks(budget, plain, false, false, false), plain);
        assert_eq!(pressure_marks(budget, plain, false, true, false), (7_000 * MB, 1_000 * MB, PASS_CAP));
        assert_eq!(pressure_marks(budget, plain, false, true, true), (6_000 * MB, 1_000 * MB, 512 * MB));
        assert_eq!(pressure_marks(budget, plain, true, true, true), (6_000 * MB, 1_000 * MB, 768 * MB));
        assert_eq!(pressure_marks(budget, plain, true, false, false), (9_488 * MB, 600 * MB, 768 * MB));
        // Marks already lower stay.
        let low = (5_000 * MB, 300 * MB, 768 * MB);
        assert_eq!(pressure_marks(budget, low, false, true, true), (5_000 * MB, 300 * MB, 768 * MB));
    }

    #[test]
    fn the_line_keeps_the_margin_free_and_frame_generation_lowers_it() {
        // RTX 5070: a live budget of 10.75 GB.
        let budget = 11_008 * MB;
        assert_eq!(line_of(budget, 512 * MB, None), 10_496 * MB);
        // Frame generation: at most 80 % of the budget.
        assert_eq!(line_of(budget, 512 * MB, Some(80)), budget / 100 * 80);
        // A margin past half the budget is half.
        assert_eq!(line_of(2 * GB, 4 * GB, None), GB);
        // An explicit ceiling over what the margin leaves changes nothing.
        assert_eq!(line_of(budget, 512 * MB, Some(98)), 10_496 * MB);
    }

    /// An unshown slot is kept 900 frames, 480 on a card of the minimal low-VRAM tier, what
    /// the switch says when given, and never fewer than 240.
    #[test]
    fn slots_are_released_sooner_on_a_minimal_card() {
        assert_eq!(release_frames_of(None, 900), 900);
        assert_eq!(release_frames_of(None, crate::lowvram::caps_of(crate::lowvram::Tier::Minimal, false).slot_release_frames), 480);
        assert_eq!(release_frames_of(Some(1200), 480), 1200, "given, it wins");
        assert_eq!(release_frames_of(Some(100), 900), 240);
        assert_eq!(release_frames_of(None, 100), 240);
    }

    #[test]
    fn the_ceiling_is_given_or_follows_frame_generation() {
        assert_eq!(ceiling_of(None, false), None);
        assert_eq!(ceiling_of(None, true), Some(80));
        assert_eq!(ceiling_of(Some(70), true), Some(70));
        assert_eq!(ceiling_of(Some(20), false), Some(50));
        assert_eq!(ceiling_of(Some(120), false), Some(98));
    }

    #[test]
    fn blocks_grow_only_under_the_line_and_a_lagging_figure_counts_what_was_made() {
        let line = 10 * GB;
        assert_eq!(grow_room(line, 8 * GB, GB, 8 * GB, 0), GB);
        assert_eq!(grow_room(line, 9 * GB, GB, 9 * GB, 0), 0);
        assert_eq!(grow_room(line, 11 * GB, 0, 11 * GB, 0), 0);
        // 512 MB of blocks made since the last look that the system does not
        // count yet.
        assert_eq!(grow_room(line, 8 * GB, 0, 8 * GB, 512 * MB), GB + GB / 2);
        // Memory let go meanwhile: the lower figure is not trusted for one look.
        assert_eq!(grow_room(line, 7 * GB, 0, 8 * GB, 0), 2 * GB);
    }

    #[test]
    fn parked_blocks_stop_at_the_pcs_floors_and_ceilings() {
        let pc = Pc {
            shared_budget: 16 * GB,
            shared_used: 2 * GB,
            free_physical: Some(8 * GB),
            free_commit: Some(20 * GB),
            critical: false,
        };
        // Under the cap of parked blocks.
        assert_eq!(park_room(pc, 0, 4 * GB), 4 * GB);
        assert_eq!(park_room(pc, 3 * GB, 4 * GB), GB);
        // The shared memory keeps a quarter of its budget, 3 GB at most.
        assert_eq!(park_room(Pc { shared_used: 12 * GB, ..pc }, 0, 8 * GB), GB);
        // Commit keeps 2 GB.
        assert_eq!(park_room(Pc { free_commit: Some(3 * GB), ..pc }, 0, 8 * GB), GB);
        assert_eq!(park_room(Pc { free_commit: Some(GB), ..pc }, 0, 8 * GB), 0);
        assert_eq!(park_room(Pc { free_physical: Some(GB / 2), ..pc }, 0, 8 * GB), 0);
        assert_eq!(park_room(Pc { critical: true, ..pc }, 0, 8 * GB), 0);
        // Nothing known of the PC: the cap alone.
        assert_eq!(park_room(Pc::default(), GB, 4 * GB), 3 * GB);
    }

    #[test]
    fn the_shared_reserve_is_a_quarter_between_its_bounds() {
        assert_eq!(shared_keep_free(32 * GB), 3 * GB);
        assert_eq!(shared_keep_free(8 * GB), 2 * GB);
        assert_eq!(shared_keep_free(4 * GB), 3 * GB / 2);
        assert_eq!(shared_keep_free(2 * GB), GB);
    }

    #[test]
    fn stamps_older_than_the_frames_only_and_never_shown_is_not_old() {
        const MASK: u32 = !(1 << 31);
        // Shown in frame 99 (stamp 100), now frame 1100.
        assert!(stamp_older(100, MASK, 1100, 900));
        assert!(!stamp_older(100, MASK, 999, 900));
        assert!(!stamp_older(0, MASK, 5000, 900));
        // The read bit is no part of the frame.
        assert!(stamp_older(100 | 1 << 31, MASK, 1100, 900));
        // Across the stamps' wrap.
        let frame = u64::from(MASK) + 10;
        assert!(stamp_older(MASK - 1000, MASK, frame, 900));
    }

    #[test]
    fn releasing_starts_at_the_line_and_stops_under_it_less_the_margin() {
        let (line, margin, cap) = (10 * GB, GB / 2, 256 * MB);
        assert_eq!(release_plan(false, 9 * GB, line, margin, cap), (false, 0));
        assert_eq!(release_plan(false, 10 * GB, line, margin, cap), (true, cap));
        assert_eq!(release_plan(true, 9 * GB + 612 * MB, line, margin, cap), (true, 100 * MB));
        assert_eq!(release_plan(true, 9 * GB + 512 * MB, line, margin, cap), (false, 0));
        assert_eq!(release_plan(true, 8 * GB, line, margin, cap), (false, 0));
    }

    #[test]
    fn the_oldest_copies_go_first_until_they_cover_the_need() {
        let c = vec![(1, 100, 30), (2, 50, 10), (3, 80, 20), (4, 10, 40)];
        assert_eq!(oldest_covering(c.clone(), 120), vec![2, 3]);
        assert_eq!(oldest_covering(c.clone(), 0), Vec::<usize>::new());
        assert_eq!(oldest_covering(c, 10_000), vec![2, 3, 1, 4]);
    }
}
