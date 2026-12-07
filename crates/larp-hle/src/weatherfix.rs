//! Story-driven weather season fix and stale weather lock/hold cleanup
//! (`larp_game::hooks::WeatherFix`, `apps/larp` `hooks.rs` `weather_fix`).
//!
//! In build 1.0.2.1 the weather system falls back to its initial WINTER season
//! cycle and saves carry whatever season was active, so saves further along in
//! the story keep mild early weather (no heavy rain, storms, or hurricanes).
//! Scripts can also leave behind expired timed weather holds or stale pinned
//! weather types in free roam.
//!
//! Ported from ZiZc3's VI-Patch Weather fix (story-flag to season/cycle mapping
//! by ZiZc3, TaPiOn- and idarius) combined with lowbit's `ps5-gta6-weather`
//! expired-hold and stale-pin safeguards.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use larp_game::hooks::WeatherFix;

const SET_COUNT: usize = 4;
const MAX_CYCLES: usize = 8;
const MAX_FLAG_SLOTS: u32 = 65_536;
/// More in-game minutes than this between two ticks indicates a save load or time skip.
const JUMP_MINUTES: i64 = 15;
/// Running in-game minutes (1 full in-game day, ~2.6 hours of play with clock running)
/// before a free-roam script pin with no active transition/hold is treated as leaked.
const STALE_PIN_MINUTES: i64 = 24 * 60;
/// Ticks (~10-20 s) to watch after a chapter/save switch in case the game's own loader
/// overwrites the active season back to the previous default/story cycle.
const WATCH_TICKS: u16 = 600;
const MAX_RETRIES: u8 = 8;

const WINTER_SET: u32 = 0x3eac_282a;
const SPRING_SET: u32 = 0x6a4f_dbc9;
const SUMMER_SET: u32 = 0x91f6_d955;
const AUTUMN_SET: u32 = 0x6c51_f409;

#[derive(Clone, Copy)]
struct StorySeason {
    flag: u32,
    set: u32,
    cycle: u32,
    name: &'static str,
}

/// Story flag -> season and cycle JOAAT hashes, furthest in the story first.
const STORY: [StorySeason; 5] = [
    StorySeason { flag: 0x9817_5b29, set: AUTUMN_SET, cycle: 0xb0f3_4e0c, name: "AUTUMN cycle 0" },
    StorySeason { flag: 0x47b0_3a5c, set: SUMMER_SET, cycle: 0xe402_eeea, name: "SUMMER cycle 0" },
    StorySeason { flag: 0x35c1_167e, set: SPRING_SET, cycle: 0x6f9d_6d8a, name: "SPRING cycle 1" },
    StorySeason { flag: 0x63f7_f2eb, set: SPRING_SET, cycle: 0x011c_fbc6, name: "SPRING cycle 0" },
    StorySeason { flag: 0x0161_2dbb, set: WINTER_SET, cycle: 0xd74c_17e3, name: "WINTER cycle 1" },
];

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct GameClock {
    pub weekday: i32,
    pub day: i32,
    pub month: i32,
    pub year: i32,
    pub hour: i32,
    pub minute: i32,
    pub second: i32,
    pub ms: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SetEntry {
    pub hash: u32,
    pub _pad: u32,
    pub cycles: *const CycleEntry,
    pub count: u16,
    pub capacity: u16,
    pub _pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CycleEntry {
    pub hash: u32,
    pub start: i32,
    pub days: *const u32,
    pub count: u16,
    pub capacity: u16,
    pub _rest: [u8; 20],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FlagEntry {
    pub hash: u32,
    pub value: u32,
    pub extra: u32,
}

const _: () = {
    assert!(std::mem::size_of::<GameClock>() == 0x20);
    assert!(std::mem::size_of::<SetEntry>() == 0x18);
    assert!(std::mem::size_of::<CycleEntry>() == 0x28);
    assert!(std::mem::size_of::<FlagEntry>() == 12);
};

/// Whether the weather fix is enabled (default on; toggled live via settings / F10 / env).
static ON: AtomicBool = AtomicBool::new(true);

pub fn set(on: bool) {
    let prev = ON.swap(on, Ordering::AcqRel);
    if !prev && on {
        // Re-evaluate on the next tick when re-enabled live.
        if let Ok(mut s) = STATE.lock() {
            s.reset_season_tracking();
        }
    }
}

pub fn on() -> bool {
    ON.load(Ordering::Acquire)
}

#[derive(Default)]
struct State {
    /// Low byte of the last applied story cycle hash (0 = none applied yet).
    key: u8,
    retries: u8,
    watch_ticks: u16,
    prev_cycle: u32,
    have_clock: bool,
    last_minutes: i64,
    pin_type: i32,
    pin_since: i64,
    table_mismatch_logged: bool,
}

impl State {
    const fn new() -> Self {
        Self {
            key: 0,
            retries: 0,
            watch_ticks: 0,
            prev_cycle: 0,
            have_clock: false,
            last_minutes: 0,
            pin_type: -1,
            pin_since: 0,
            table_mismatch_logged: false,
        }
    }

    fn reset_season_tracking(&mut self) {
        self.key = 0;
        self.retries = 0;
        self.watch_ticks = 0;
        self.prev_cycle = 0;
    }
}

static STATE: Mutex<State> = Mutex::new(State::new());

#[inline]
fn known_season(hash: u32) -> bool {
    matches!(hash, WINTER_SET | SPRING_SET | SUMMER_SET | AUTUMN_SET)
}

#[inline]
fn is_story_cycle(cycle: u32) -> bool {
    STORY.iter().any(|s| s.cycle == cycle)
}

#[inline]
fn clock_valid(c: &GameClock) -> bool {
    (0..12).contains(&c.month)
        && (1..=31).contains(&c.day)
        && (0..24).contains(&c.hour)
        && (0..60).contains(&c.minute)
        && (1901..2600).contains(&c.year)
}

/// Monotonic minute stamp for relative elapsed-time checks (31-day months).
#[inline]
fn clock_minutes(c: &GameClock) -> i64 {
    ((((c.year as i64) * 12 + c.month as i64) * 31 + c.day as i64) * 1440)
        + (c.hour as i64) * 60
        + c.minute as i64
}

/// In-game time in seconds since 1970-01-01 (matches the title's timed-hold end timestamp).
fn clock_seconds(c: &GameClock, day_offset: i32) -> i64 {
    let y = c.year as i64 - i64::from(c.month < 2);
    let m = c.month as i64 + 1;
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * if m > 2 { m - 3 } else { m + 9 } + 2) / 5 + c.day as i64 - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468 + day_offset as i64;
    days * 86_400 + c.hour as i64 * 3_600 + c.minute as i64 * 60 + c.second as i64
}

/// Looks up `flag` in the title's power-of-2 open-addressed story flag table.
///
/// # Safety
/// `table` must point to `slots` readable [`FlagEntry`] records.
unsafe fn has_story_flag(slots: u32, table: *const FlagEntry, flag: u32) -> bool {
    if slots == 0 || slots > MAX_FLAG_SLOTS || !slots.is_power_of_two() || table.is_null() {
        return false;
    }
    let mask = slots - 1;
    let mut idx = flag & mask;
    for _ in 0..slots {
        // SAFETY: `idx < slots` and caller guarantees `table` has `slots` entries.
        let h = unsafe { (*table.add(idx as usize)).hash };
        if h == 0 {
            return false;
        }
        if h == flag {
            return true;
        }
        idx = (idx + 1) & mask;
    }
    false
}

/// Finds the furthest story season whose flag is set.
///
/// # Safety
/// `table` must point to `slots` readable [`FlagEntry`] records when non-null.
unsafe fn active_story_season(slots: u32, table: *const FlagEntry) -> Option<&'static StorySeason> {
    if slots == 0 || slots > MAX_FLAG_SLOTS || !slots.is_power_of_two() || table.is_null() {
        return None;
    }
    for entry in &STORY {
        // SAFETY: validated above.
        if unsafe { has_story_flag(slots, table, entry.flag) } {
            return Some(entry);
        }
    }
    None
}

enum CycleRead {
    NotLoaded,
    Mismatch,
    Ok { set_hash: u32, cycle_hash: u32 },
}

/// Validates the title's season/cycle tables and reads the currently active `(set_hash, cycle_hash)`.
///
/// # Safety
/// `sets_ptr` must be null or point to `set_count` readable [`SetEntry`] records whose
/// `cycles` pointers are valid for `entry.count` [`CycleEntry`] records.
unsafe fn read_active_cycle(sets_ptr: *const SetEntry, set_count: u16, active: [u32; 2]) -> CycleRead {
    if set_count == 0 || sets_ptr.is_null() {
        return CycleRead::NotLoaded;
    }
    if set_count as usize != SET_COUNT || (active[0] as usize) >= SET_COUNT {
        return CycleRead::Mismatch;
    }
    for s in 0..SET_COUNT {
        // SAFETY: `set_count == SET_COUNT` and `sets_ptr` is non-null.
        let entry = unsafe { &*sets_ptr.add(s) };
        if !known_season(entry.hash) || entry.count == 0 || (entry.count as usize) > MAX_CYCLES || entry.cycles.is_null() {
            return CycleRead::Mismatch;
        }
    }
    // SAFETY: `active[0] < SET_COUNT`.
    let active_set = unsafe { &*sets_ptr.add(active[0] as usize) };
    if (active[1] as usize) >= (active_set.count as usize) {
        return CycleRead::Mismatch;
    }
    // SAFETY: `active[1] < active_set.count` and `active_set.cycles` is non-null.
    let active_cycle = unsafe { &*active_set.cycles.add(active[1] as usize) };
    CycleRead::Ok { set_hash: active_set.hash, cycle_hash: active_cycle.hash }
}

/// Runs one tick of the weather fix against the live title globals.
///
/// Called at the entry of `CWeather::Update` on the title's main update thread.
///
/// # Safety
/// `base` must be the mapped base address of the build described by `table`, and
/// this function must only be invoked on the title's weather update thread.
pub unsafe fn tick(base: usize, table: &'static WeatherFix) {
    if !on() {
        return;
    }
    let Ok(mut state) = STATE.try_lock() else {
        return;
    };
    let apply = |set_hash: u32, cycle_hash: u32| {
        // SAFETY: verified function & reentrant mutex RVAs for this exact build.
        unsafe {
            let lock: extern "C" fn(*mut u8) = std::mem::transmute(base + table.mutex_lock);
            let set_cycle: extern "C" fn(u32, u32) = std::mem::transmute(base + table.set_season_cycle);
            let unlock: extern "C" fn(*mut u8) = std::mem::transmute(base + table.mutex_unlock);
            let mtx = (base + table.mutex) as *mut u8;
            lock(mtx);
            set_cycle(set_hash, cycle_hash);
            unlock(mtx);
        }
    };
    // SAFETY: `base + table.*` are live globals of the matched title build.
    unsafe {
        tick_with(
            &mut state,
            (base + table.clock) as *const GameClock,
            (base + table.day_offset) as *const i32,
            (base + table.target) as *const i32,
            (base + table.hold_until) as *mut i32,
            (base + table.pinned) as *mut i32,
            (base + table.weather_paused) as *const u8,
            (base + table.forced_weather) as *const i32,
            (base + table.sets) as *const *const SetEntry,
            (base + table.set_count) as *const u16,
            (base + table.active) as *const [u32; 2],
            (base + table.flag_count) as *const u32,
            (base + table.flag_table) as *const *const FlagEntry,
            apply,
        );
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn tick_with<F>(
    state: &mut State,
    clock_ptr: *const GameClock,
    day_offset_ptr: *const i32,
    target_ptr: *const i32,
    hold_until_ptr: *mut i32,
    pinned_ptr: *mut i32,
    paused_ptr: *const u8,
    forced_ptr: *const i32,
    sets_ptr_addr: *const *const SetEntry,
    set_count_ptr: *const u16,
    active_ptr: *const [u32; 2],
    flag_count_ptr: *const u32,
    flag_table_ptr: *const *const FlagEntry,
    mut apply_season: F,
) where
    F: FnMut(u32, u32),
{
    // SAFETY: all pointers are valid globals or test storage provided by the caller.
    let clock = unsafe { clock_ptr.read_unaligned() };
    let day_offset = unsafe { day_offset_ptr.read_unaligned() };
    let target = unsafe { target_ptr.read_unaligned() };
    let mut hold_until = unsafe { hold_until_ptr.read_unaligned() };
    let mut pinned = unsafe { pinned_ptr.read_unaligned() };
    let paused = unsafe { paused_ptr.read_unaligned() };
    let forced = unsafe { forced_ptr.read_unaligned() };

    let mut jumped = false;
    if clock_valid(&clock) {
        // 1. Clear an expired timed weather hold that the title's own clean-up missed.
        if hold_until > 0 && (hold_until as i64) < clock_seconds(&clock, day_offset) {
            unsafe { hold_until_ptr.write_unaligned(0) };
            hold_until = 0;
            tracing::info!(
                "weather fix: cleared expired timed weather hold at {:04}-{:02}-{:02} {:02}:{:02}",
                clock.year,
                clock.month + 1,
                clock.day,
                clock.hour,
                clock.minute
            );
        }

        // 2. Track running game time to detect save loads / skips and leaked free-roam pins.
        let minutes = clock_minutes(&clock);
        jumped = state.have_clock && (minutes < state.last_minutes || minutes - state.last_minutes > JUMP_MINUTES);
        state.have_clock = true;
        state.last_minutes = minutes;

        let held = target >= 0 || hold_until != 0 || forced != -1 || paused != 0;
        if pinned < 0 || held {
            state.pin_type = -1;
        } else if pinned != state.pin_type || jumped {
            state.pin_type = pinned;
            state.pin_since = minutes;
        } else if minutes - state.pin_since >= STALE_PIN_MINUTES {
            unsafe { pinned_ptr.write_unaligned(-1) };
            tracing::info!(
                "weather fix: released stale pinned weather type {} after {} in-game minutes",
                pinned,
                minutes - state.pin_since
            );
            pinned = -1;
            state.pin_type = -1;
        }
    }

    // 3. Respect active scripted weather overrides, transitions, pauses, and pins.
    if paused != 0 || forced != -1 || pinned >= 0 || target >= 0 || hold_until != 0 {
        return;
    }

    // 4. Determine the story's target season/cycle from the story flag hash set.
    let flag_count = unsafe { flag_count_ptr.read_unaligned() };
    let flag_table = unsafe { flag_table_ptr.read_unaligned() };
    let Some(want) = (unsafe { active_story_season(flag_count, flag_table) }) else {
        state.reset_season_tracking();
        return;
    };

    let want_key = (want.cycle as u8).max(1);
    if !jumped && state.key == want_key && state.watch_ticks == 0 {
        return;
    }

    // 5. Validate season tables and inspect the current active cycle.
    let sets_ptr = unsafe { sets_ptr_addr.read_unaligned() };
    let set_count = unsafe { set_count_ptr.read_unaligned() };
    let active = unsafe { active_ptr.read_unaligned() };
    let (cur_set, cur_cycle) = match unsafe { read_active_cycle(sets_ptr, set_count, active) } {
        CycleRead::NotLoaded => return,
        CycleRead::Mismatch => {
            if !state.table_mismatch_logged {
                state.table_mismatch_logged = true;
                tracing::warn!("weather fix: season tables did not match expected layout; leaving weather untouched");
            }
            return;
        }
        CycleRead::Ok { set_hash, cycle_hash } => (set_hash, cycle_hash),
    };

    if jumped || state.key != want_key {
        state.prev_cycle = cur_cycle;
        if cur_cycle != want.cycle {
            apply_season(want.set, want.cycle);
            let after = unsafe {
                read_active_cycle(
                    sets_ptr_addr.read_unaligned(),
                    set_count_ptr.read_unaligned(),
                    active_ptr.read_unaligned(),
                )
            };
            let applied = matches!(after, CycleRead::Ok { cycle_hash, .. } if cycle_hash == want.cycle);
            if !applied {
                state.retries = state.retries.saturating_add(1);
                if state.retries < MAX_RETRIES {
                    return;
                }
                // Give up retrying this key so we don't spam the switch every frame.
                state.key = want_key;
                state.retries = 0;
                state.watch_ticks = 0;
                return;
            }
            tracing::info!(
                "weather fix: switched to {} (story flag {:#010x}, was cycle {:#010x})",
                want.name,
                want.flag,
                cur_cycle
            );
        } else {
            tracing::debug!(
                "weather fix: already on {} (story flag {:#010x})",
                want.name,
                want.flag
            );
        }
        state.key = want_key;
        state.retries = 0;
        state.watch_ticks = WATCH_TICKS;
    } else if state.watch_ticks > 0 {
        state.watch_ticks -= 1;
        // If the save loader or default fallback reverted the season back to the previous
        // story/winter cycle during the post-load window, re-apply once and shrink the watch.
        if cur_cycle != want.cycle
            && cur_cycle == state.prev_cycle
            && (is_story_cycle(cur_cycle) || cur_set == WINTER_SET)
        {
            state.watch_ticks >>= 2;
            apply_season(want.set, want.cycle);
            tracing::info!(
                "weather fix: re-applied {} after game reset cycle to {:#010x}",
                want.name,
                cur_cycle
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        clock: GameClock,
        day_offset: i32,
        target: i32,
        hold_until: i32,
        pinned: i32,
        paused: u8,
        forced: i32,
        winter_cycles: [CycleEntry; 2],
        spring_cycles: [CycleEntry; 2],
        summer_cycles: [CycleEntry; 2],
        autumn_cycles: [CycleEntry; 2],
        sets: [SetEntry; 4],
        active: [u32; 2],
        flags: Vec<FlagEntry>,
        state: State,
    }

    fn cycle(hash: u32) -> CycleEntry {
        CycleEntry {
            hash,
            start: 0,
            days: std::ptr::null(),
            count: 181,
            capacity: 181,
            _rest: [0; 20],
        }
    }

    impl Fixture {
        fn new() -> Box<Self> {
            let mut f = Box::new(Self {
                clock: GameClock {
                    weekday: 1,
                    day: 15,
                    month: 5,
                    year: 2026,
                    hour: 12,
                    minute: 0,
                    second: 0,
                    ms: 0,
                },
                day_offset: 0,
                target: -1,
                hold_until: 0,
                pinned: -1,
                paused: 0,
                forced: -1,
                winter_cycles: [cycle(0x1111_0000), cycle(0xd74c_17e3)],
                spring_cycles: [cycle(0x011c_fbc6), cycle(0x6f9d_6d8a)],
                summer_cycles: [cycle(0xe402_eeea), cycle(0x2222_0000)],
                autumn_cycles: [cycle(0xb0f3_4e0c), cycle(0x3333_0000)],
                sets: [SetEntry {
                    hash: 0,
                    _pad: 0,
                    cycles: std::ptr::null(),
                    count: 2,
                    capacity: 2,
                    _pad2: 0,
                }; 4],
                active: [0, 0], // WINTER cycle 0 (the buggy default)
                flags: vec![FlagEntry { hash: 0, value: 0, extra: 0 }; 16],
                state: State::new(),
            });
            f.sets[0] = SetEntry { hash: WINTER_SET, _pad: 0, cycles: f.winter_cycles.as_ptr(), count: 2, capacity: 2, _pad2: 0 };
            f.sets[1] = SetEntry { hash: SPRING_SET, _pad: 0, cycles: f.spring_cycles.as_ptr(), count: 2, capacity: 2, _pad2: 0 };
            f.sets[2] = SetEntry { hash: SUMMER_SET, _pad: 0, cycles: f.summer_cycles.as_ptr(), count: 2, capacity: 2, _pad2: 0 };
            f.sets[3] = SetEntry { hash: AUTUMN_SET, _pad: 0, cycles: f.autumn_cycles.as_ptr(), count: 2, capacity: 2, _pad2: 0 };
            f
        }

        fn insert_flag(&mut self, hash: u32) {
            let mask = self.flags.len() - 1;
            let mut idx = (hash as usize) & mask;
            while self.flags[idx].hash != 0 && self.flags[idx].hash != hash {
                idx = (idx + 1) & mask;
            }
            self.flags[idx] = FlagEntry { hash, value: 1, extra: 0 };
        }

        fn tick(&mut self) -> Vec<(u32, u32)> {
            let mut calls = Vec::new();
            let sets_ptr = self.sets.as_ptr();
            let set_count = self.sets.len() as u16;
            let flag_count = self.flags.len() as u32;
            let flag_table = self.flags.as_ptr();
            let active_ptr = &mut self.active as *mut [u32; 2];
            // SAFETY: all pointers belong to `self` and remain valid for this call.
            unsafe {
                tick_with(
                    &mut self.state,
                    &self.clock,
                    &self.day_offset,
                    &self.target,
                    &mut self.hold_until,
                    &mut self.pinned,
                    &self.paused,
                    &self.forced,
                    &sets_ptr,
                    &set_count,
                    active_ptr,
                    &flag_count,
                    &flag_table,
                    |set_hash, cycle_hash| {
                        calls.push((set_hash, cycle_hash));
                        for (si, s) in self.sets.iter().enumerate() {
                            if s.hash == set_hash {
                                let cycles = std::slice::from_raw_parts(s.cycles, s.count as usize);
                                for (ci, c) in cycles.iter().enumerate() {
                                    if c.hash == cycle_hash {
                                        *active_ptr = [si as u32, ci as u32];
                                    }
                                }
                            }
                        }
                    },
                );
            }
            calls
        }
    }

    #[test]
    fn switches_to_furthest_story_season_and_stays_quiet_after() {
        let mut f = Fixture::new();
        f.insert_flag(0x0161_2dbb); // WINTER cycle 1
        f.insert_flag(0x47b0_3a5c); // SUMMER cycle 0 (further)

        let calls = f.tick();
        assert_eq!(calls, vec![(SUMMER_SET, 0xe402_eeea)]);
        assert_eq!(f.active, [2, 0]);

        // Subsequent ticks do not re-call once already on SUMMER cycle 0.
        assert!(f.tick().is_empty());

        // Advancing story to AUTUMN switches immediately.
        f.insert_flag(0x9817_5b29);
        assert_eq!(f.tick(), vec![(AUTUMN_SET, 0xb0f3_4e0c)]);
        assert_eq!(f.active, [3, 0]);
    }

    #[test]
    fn watch_window_recovers_from_default_revert_but_respects_custom_cycle() {
        let mut f = Fixture::new();
        f.insert_flag(0x35c1_167e); // SPRING cycle 1
        assert_eq!(f.tick(), vec![(SPRING_SET, 0x6f9d_6d8a)]);
        assert_eq!(f.active, [1, 1]);

        // Simulate save loader reverting back to WINTER cycle 0 during the watch window.
        f.active = [0, 0];
        assert_eq!(f.tick(), vec![(SPRING_SET, 0x6f9d_6d8a)]);
        assert_eq!(f.active, [1, 1]);

        // Simulate a script deliberately selecting a non-previous cycle (SUMMER cycle 1).
        f.active = [2, 1];
        assert!(f.tick().is_empty());
        assert_eq!(f.active, [2, 1]);
    }

    #[test]
    fn respects_script_locks_and_releases_expired_holds_and_stale_pins() {
        let mut f = Fixture::new();
        f.insert_flag(0x63f7_f2eb); // SPRING cycle 0

        // Active future hold blocks season switch.
        let now_sec = clock_seconds(&f.clock, f.day_offset);
        f.hold_until = (now_sec + 3600) as i32;
        assert!(f.tick().is_empty());
        assert_eq!(f.active, [0, 0]);

        // Once expired, hold is cleared and season switch proceeds.
        f.hold_until = (now_sec - 60) as i32;
        assert_eq!(f.tick(), vec![(SPRING_SET, 0x011c_fbc6)]);
        assert_eq!(f.hold_until, 0);
        assert_eq!(f.active, [1, 0]);

        // Active pin is left alone for short durations (e.g., missions),
        // then released after 24 in-game hours of running game time.
        f.pinned = 0x15;
        assert!(f.tick().is_empty());
        assert_eq!(f.pinned, 0x15);

        // Advance in 10-minute increments (<= JUMP_MINUTES) for 24 in-game hours.
        for _ in 0..144 {
            f.clock.minute += 10;
            if f.clock.minute >= 60 {
                f.clock.minute -= 60;
                f.clock.hour += 1;
                if f.clock.hour >= 24 {
                    f.clock.hour -= 24;
                    f.clock.day += 1;
                }
            }
            f.tick();
        }
        assert_eq!(f.pinned, -1);
    }

    #[test]
    fn non_power_of_two_or_full_flag_table_never_loops() {
        let full = [FlagEntry { hash: 1, value: 0, extra: 0 }; 4];
        // SAFETY: valid 4-entry slice.
        assert!(!unsafe { has_story_flag(4, full.as_ptr(), 0x9817_5b29) });
        assert!(!unsafe { has_story_flag(3, full.as_ptr(), 1) });
        assert!(!unsafe { has_story_flag(0, std::ptr::null(), 1) });
    }
}
