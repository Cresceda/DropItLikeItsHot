//! lane46: a fresh table's slots made with less work (`VICTORY_SLOT_FAST=1|check`, off by default;
//! `VICTORY_SLOT_FAST_PARTS=placed,views,ready`, all by default, for bisecting).
//!
//! Moving open-world frames make ~12,500 fresh tables a frame, ~105,000 slots
//! at ~1 µs each: about half the translating threads' CPU (lane45, g5-move).
//! The bulk of a slot's microsecond is not its copy (`VICTORY_TABLE_BATCH`) but
//! the work around it. Three parts take some of it away, each exact:
//!
//! - **placed** (P): the resource made for a texture the title placed in its
//!   memory, looked up for a view of it ([`super::placed_at`]), is kept per
//!   thread by address and description. The global table of placed textures
//!   keeps every resource it made for the run, so an answer once found stays
//!   the answer (`crate::resource::texture_at`). Its levels are still asked
//!   for at every resolve (`want_level`).
//! - **views** (V): a shader view of a host copy, made in the list's views
//!   ([`super::HostHeap::make_listed`]), is a function of the copy (its
//!   `serial`, never used again by another), the title's view words, and the
//!   copy's `prefilled` and `base`. A per-thread cache in a heap the card does
//!   not see keeps the descriptor made for that key, and a later make of the
//!   same key copies it. It holds no reference: a hit needs the copy alive
//!   (the make asks for it first), so the descriptor names a live texture.
//! - **ready** (R): `readable()` of a texture a slot shows (`crate::draw`)
//!   is proven a no-op by values captured when it last ran (see
//!   `crate::draw::slot_fast`), and only stamps the copy's use then.
//!
//! `=check`: every hit also does the work the old way and compares (P: the
//! global table's answer; V: the descriptor's bytes; R: the list's epoch,
//! steps, first uses and the copy's state and generation). The old way's
//! result is the one used, so `=check` gives what the switch off gives. BAD
//! is counted (0 expected), the first 30 warned.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(crate) const OFF: u8 = 0;
pub(crate) const ON: u8 = 1;
pub(crate) const CHECK: u8 = 2;

/// The parts ([`parts`]): placed textures looked up, views kept, readable
/// proven.
pub(crate) const PLACED: u8 = 1;
pub(crate) const VIEWS: u8 = 2;
pub(crate) const READY: u8 = 4;
const ALL: u8 = PLACED | VIEWS | READY;

fn parse(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("1") => ON,
        Some("check") => CHECK,
        _ => OFF,
    }
}

/// `VICTORY_SLOT_FAST_PARTS`: names separated by commas (`placed`, `views`,
/// `ready`); unset or empty: all. Names it does not know are left out.
fn parse_parts(value: Option<&str>) -> u8 {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return ALL;
    };
    value.split(',').fold(0, |parts, name| {
        parts
            | match name.trim() {
                "placed" => PLACED,
                "views" => VIEWS,
                "ready" => READY,
                _ => 0,
            }
    })
}

#[cfg(test)]
thread_local! {
    /// Tests: the switch on this thread (`None`: the environment).
    pub(crate) static MODE_IN_TEST: Cell<Option<u8>> = const { Cell::new(None) };
    /// Tests: the parts on this thread (`None`: the environment).
    pub(crate) static PARTS_IN_TEST: Cell<Option<u8>> = const { Cell::new(None) };
    /// Tests: this thread's counts since it began (never taken by the line).
    static SEEN_IN_TEST: [Cell<u64>; COUNTERS] = const { [const { Cell::new(0) }; COUNTERS] };
}

/// `VICTORY_SLOT_FAST` (read once).
pub(crate) fn mode() -> u8 {
    #[cfg(test)]
    if let Some(mode) = MODE_IN_TEST.get() {
        return mode;
    }
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse(std::env::var("VICTORY_SLOT_FAST").ok().as_deref());
        if mode != OFF {
            tracing::info!(
                mode = ["0", "1", "check"][mode as usize],
                parts = %parts_text(parts()),
                "lane46: a fresh table's slots made with less work (VICTORY_SLOT_FAST)"
            );
        }
        mode
    })
}

/// `VICTORY_SLOT_FAST_PARTS` (read once).
pub(crate) fn parts() -> u8 {
    #[cfg(test)]
    if let Some(parts) = PARTS_IN_TEST.get() {
        return parts;
    }
    static PARTS: OnceLock<u8> = OnceLock::new();
    *PARTS.get_or_init(|| parse_parts(std::env::var("VICTORY_SLOT_FAST_PARTS").ok().as_deref()))
}

fn parts_text(parts: u8) -> String {
    let names: Vec<&str> =
        [(PLACED, "placed"), (VIEWS, "views"), (READY, "ready")].iter().filter(|(p, _)| parts & p != 0).map(|(_, n)| *n).collect();
    if names.is_empty() { String::from("none") } else { names.join(",") }
}

/// Whether part `part` is on (the switch on or `=check`, and the part asked).
#[inline]
pub(crate) fn on(part: u8) -> bool {
    mode() != OFF && parts() & part != 0
}

/// Whether the switch is `=check`.
#[inline]
pub(crate) fn checking() -> bool {
    mode() == CHECK
}

// ---- counters ----

/// The counters of the frame line. Each thread adds to its own and gives
/// them to the shared ones every [`FLUSH_EVERY`] adds: a slot's counts are
/// ~100,000 a frame over 12 threads, which a shared word each would bounce.
pub(crate) mod c {
    // placed
    pub(crate) const P_HITS: usize = 0;
    pub(crate) const P_MISSES: usize = 1;
    pub(crate) const P_CLEARS: usize = 2;
    pub(crate) const P_BAD: usize = 3;
    // views
    pub(crate) const V_HITS: usize = 4;
    pub(crate) const V_MISSES: usize = 5;
    pub(crate) const V_ENTRIES: usize = 6;
    pub(crate) const V_CLEARS: usize = 7;
    pub(crate) const V_BY_TILES: usize = 8;
    pub(crate) const V_BY_E5: usize = 9;
    pub(crate) const V_BY_TILED: usize = 10;
    pub(crate) const V_BY_SERIAL0: usize = 11;
    pub(crate) const V_BY_OTHER: usize = 12;
    pub(crate) const V_BAD: usize = 13;
    pub(crate) const V_RACED: usize = 14;
    // ready: hits by the record's proof and by another record's (shared)
    pub(crate) const R_HIT_PROOF: usize = 15;
    pub(crate) const R_HIT_SHARE: usize = 16;
    // ready: full calls by cause
    pub(crate) const R_FULL_NONE: usize = 17;
    pub(crate) const R_FULL_SPAN: usize = 18;
    pub(crate) const R_FULL_MADE: usize = 19;
    pub(crate) const R_FULL_TOUCHED: usize = 20;
    pub(crate) const R_FULL_ALIAS: usize = 21;
    pub(crate) const R_FULL_LEVEL: usize = 22;
    pub(crate) const R_FULL_TESTED: usize = 23;
    pub(crate) const R_FULL_DEBUG: usize = 24;
    // ready: proofs written, and calls that wrote none by cause
    pub(crate) const R_CAPTURES: usize = 25;
    pub(crate) const R_NOT_UAV: usize = 26;
    pub(crate) const R_NOT_BUFFER: usize = 27;
    pub(crate) const R_NOT_TWIN: usize = 28;
    pub(crate) const R_NOT_ALIAS: usize = 29;
    pub(crate) const R_NOT_UNSETTLED: usize = 30;
    pub(crate) const R_NOT_RACED: usize = 31;
    pub(crate) const R_LOCKED_STAMPS: usize = 32;
    pub(crate) const R_BAD: usize = 33;
    pub(crate) const R_CHECK_RACED: usize = 34;
    // timing, 1 in 64 of each: nanoseconds and how many
    pub(crate) const T_FULL_NS: usize = 35;
    pub(crate) const T_FULL_N: usize = 36;
    pub(crate) const T_CHEAP_NS: usize = 37;
    pub(crate) const T_CHEAP_N: usize = 38;
    pub(crate) const T_MADE_NS: usize = 39;
    pub(crate) const T_MADE_N: usize = 40;
    pub(crate) const T_HIT_NS: usize = 41;
    pub(crate) const T_HIT_N: usize = 42;
    pub(crate) const T_LOOK_NS: usize = 43;
    pub(crate) const T_LOOK_N: usize = 44;
    pub(crate) const T_MAP_NS: usize = 45;
    pub(crate) const T_MAP_N: usize = 46;
    pub(crate) const COUNTERS: usize = 47;
}
use c::COUNTERS;

/// A thread's adds between two gives to the shared counters.
const FLUSH_EVERY: u32 = 4096;

static N: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];

thread_local! {
    static LOCAL: [Cell<u64>; COUNTERS] = const { [const { Cell::new(0) }; COUNTERS] };
    static PENDING: Cell<u32> = const { Cell::new(0) };
    /// The sampling ticks: of the full `readable`, the cheap path, a view
    /// made, a view hit, a placed texture looked up, one found in the map.
    static TICKS: [Cell<u32>; 6] = const { [const { Cell::new(0) }; 6] };
}

/// Adds `n` to counter `i` (this thread's, given on every [`FLUSH_EVERY`]).
#[inline]
pub(crate) fn add(i: usize, n: u64) {
    #[cfg(test)]
    SEEN_IN_TEST.with(|s| s[i].set(s[i].get() + n));
    LOCAL.with(|l| l[i].set(l[i].get() + n));
    let pending = PENDING.get() + 1;
    if pending >= FLUSH_EVERY {
        flush_here();
    } else {
        PENDING.set(pending);
    }
}

/// Gives this thread's counts to the shared counters.
pub(crate) fn flush_here() {
    PENDING.set(0);
    LOCAL.with(|l| {
        for (i, cell) in l.iter().enumerate() {
            let v = cell.replace(0);
            if v != 0 {
                N[i].fetch_add(v, Relaxed);
            }
        }
    });
}

/// Tests: this thread's count of `i` since it began.
#[cfg(test)]
pub(crate) fn seen(i: usize) -> u64 {
    SEEN_IN_TEST.with(|s| s[i].get())
}

/// The sampling arms ([`sampled`]).
pub(crate) const T_FULL: usize = 0;
pub(crate) const T_CHEAP: usize = 1;
pub(crate) const T_MADE: usize = 2;
pub(crate) const T_HIT: usize = 3;
pub(crate) const T_LOOK: usize = 4;
pub(crate) const T_MAP: usize = 5;

/// Whether this one of arm `arm` is timed: 1 in 64 of each, on this thread
/// (no shared word a slot).
#[inline]
pub(crate) fn sampled(arm: usize) -> bool {
    TICKS.with(|t| {
        let n = t[arm].get().wrapping_add(1);
        t[arm].set(n);
        n & 63 == 0
    })
}

/// Notes the time of one sampled event of arm `arm` begun at `began`.
pub(crate) fn timed(arm: usize, began: std::time::Instant) {
    let ns = began.elapsed().as_nanos() as u64;
    let (sum, count) = match arm {
        T_FULL => (c::T_FULL_NS, c::T_FULL_N),
        T_CHEAP => (c::T_CHEAP_NS, c::T_CHEAP_N),
        T_MADE => (c::T_MADE_NS, c::T_MADE_N),
        T_HIT => (c::T_HIT_NS, c::T_HIT_N),
        T_LOOK => (c::T_LOOK_NS, c::T_LOOK_N),
        _ => (c::T_MAP_NS, c::T_MAP_N),
    };
    add(sum, ns);
    add(count, 1);
}

/// A `=check` mismatch of `what` (counter `i`): counted, the first 30 said.
pub(crate) fn bad(i: usize, what: std::fmt::Arguments<'_>) {
    add(i, 1);
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) < 30 {
        tracing::warn!("VICTORY_SLOT_FAST=check: {what} (BAD: the fast way would differ from the old)");
    }
}

// ---- P: the placed textures a thread found ----

/// A placed texture's address and description, hashed in one pass (the
/// description is 14 words; hashed a byte at a time it would cost more than
/// the map saves).
#[derive(Clone, Copy, PartialEq, Eq)]
struct PlacedKey(u64, [u32; 14]);

impl std::hash::Hash for PlacedKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let mut h = self.0;
        for &w in &self.1 {
            h = (h.rotate_left(7) ^ u64::from(w)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
        state.write_u64(h ^ (h >> 29));
    }
}

/// The most answers a thread's map keeps: past that it is cleared.
const PLACED_MOST: usize = 4096;

thread_local! {
    /// The resources `crate::resource::texture_at` answered on this thread, by
    /// address and description (answers that were one alone: `None` is not
    /// kept). The table of placed textures keeps each resource it made for
    /// the run and finds it again for the same key, so an answer kept stays
    /// its answer.
    static PLACED_MAP: std::cell::RefCell<
        std::collections::HashMap<PlacedKey, usize, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    > = std::cell::RefCell::new(std::collections::HashMap::default());
}

/// The resource the thread's map has for a placed texture at `address`
/// with description `resource` (counted, and 1 in 64 timed). `=check`: the
/// table is asked too, and its answer must be the map's (BAD otherwise: the
/// entry is dropped and `None` answered, so the caller asks the table).
pub(crate) fn placed_found(address: u64, resource: &[u32; 14]) -> Option<crate::object::This> {
    let began = sampled(T_MAP).then(std::time::Instant::now);
    let key = PlacedKey(address, *resource);
    let found = PLACED_MAP.with_borrow(|m| m.get(&key).copied());
    if let Some(began) = began {
        timed(T_MAP, began);
    }
    let Some(found) = found else {
        add(c::P_MISSES, 1);
        return None;
    };
    if checking() {
        let table = crate::resource::texture_at(address, resource);
        if table.map(|t| t as usize) != Some(found) {
            bad(c::P_BAD, format_args!("the placed texture at {address:#x}: the map has {found:#x}, the table {table:?}"));
            PLACED_MAP.with_borrow_mut(|m| m.remove(&key));
            return None;
        }
    }
    add(c::P_HITS, 1);
    Some(found as crate::object::This)
}

/// Keeps the table's answer `texture` for a placed texture at `address` with
/// description `resource` (the map cleared first if full).
pub(crate) fn placed_keep(address: u64, resource: &[u32; 14], texture: crate::object::This) {
    PLACED_MAP.with_borrow_mut(|m| {
        if m.len() >= PLACED_MOST {
            m.clear();
            add(c::P_CLEARS, 1);
        }
        m.insert(PlacedKey(address, *resource), texture as usize);
    });
}

/// The map's answer without counting or checking it (a look that makes
/// nothing: `super::placed_known`).
// (Ported with SLOT_FAST; its caller, the card accounting of the fork it came from, is not here.)
#[allow(dead_code)]
pub(crate) fn placed_peek(address: u64, resource: &[u32; 14]) -> Option<crate::object::This> {
    PLACED_MAP.with_borrow(|m| m.get(&PlacedKey(address, *resource)).map(|&t| t as crate::object::This))
}

/// The mean of a sampled time (ns), 0 with no sample.
fn mean(t: &[u64; COUNTERS], ns: usize, n: usize) -> f64 {
    if t[n] == 0 { 0.0 } else { t[ns] as f64 / t[n] as f64 }
}

/// What the parts saved, in ns, over the counts `t`: ready hits at the full
/// call's mean less the cheap path's, view hits at a made view's mean less a
/// hit's, map hits at a lookup's mean less the map's (all sampled in the same
/// run; 0 where a mean has no sample).
fn saved_ns(t: &[u64; COUNTERS]) -> f64 {
    let full = mean(t, c::T_FULL_NS, c::T_FULL_N);
    let cheap = mean(t, c::T_CHEAP_NS, c::T_CHEAP_N);
    let made = mean(t, c::T_MADE_NS, c::T_MADE_N);
    let hit = mean(t, c::T_HIT_NS, c::T_HIT_N);
    let look = mean(t, c::T_LOOK_NS, c::T_LOOK_N);
    let map = mean(t, c::T_MAP_NS, c::T_MAP_N);
    let gain = |a: f64, b: f64| if a > 0.0 && b > 0.0 { a - b } else { 0.0 };
    (t[c::R_HIT_PROOF] + t[c::R_HIT_SHARE]) as f64 * gain(full, cheap)
        + t[c::V_HITS] as f64 * gain(made, hit)
        + t[c::P_HITS] as f64 * gain(look, map)
}

/// With the frame lines (`frames` presented since the last): the counters
/// per frame, also with the switch off (zeros and the sampled times, so that
/// a run without it compares like for like).
pub(crate) fn line(frames: f64) {
    // (The calling thread's own first: the others give theirs as they go.)
    flush_here();
    let t: [u64; COUNTERS] = N.each_ref().map(|c| c.swap(0, Relaxed));
    if frames <= 0.0 {
        return;
    }
    let per = |i: usize| t[i] as f64 / frames;
    tracing::info!(
        "slot fast per frame (VICTORY_SLOT_FAST={}, parts {}): placed {:.0} hits {:.0} misses {:.2} clears BAD {:.2}; \
         views {:.0} hits {:.0} misses ({:.0} entries, {:.2} clears), bypassed {:.0} tiles {:.0} e5 {:.0} tiled {:.0} serial 0 {:.0} other, \
         BAD {:.2} raced {:.2}; ready {:.0} hits by proof {:.0} by share, full {:.0} none {:.0} span {:.0} made {:.0} touched {:.0} alias \
         {:.0} level {:.0} tested {:.0} debug, {:.0} captures, not eligible {:.0} uav {:.0} buffer {:.0} twin {:.0} alias {:.0} unsettled \
         {:.0} raced, {:.0} locked stamps, BAD {:.2} (check raced {:.2}); 1 in 64 timed: full readable {:.0} ns, cheap {:.0} ns, view made \
         {:.0} ns, view hit {:.0} ns, placed look {:.0} ns, map {:.0} ns; saved ~{:.3} ms a frame (all threads)",
        ["0", "1", "check"][mode().min(2) as usize],
        parts_text(parts()),
        per(c::P_HITS),
        per(c::P_MISSES),
        per(c::P_CLEARS),
        per(c::P_BAD),
        per(c::V_HITS),
        per(c::V_MISSES),
        per(c::V_ENTRIES),
        per(c::V_CLEARS),
        per(c::V_BY_TILES),
        per(c::V_BY_E5),
        per(c::V_BY_TILED),
        per(c::V_BY_SERIAL0),
        per(c::V_BY_OTHER),
        per(c::V_BAD),
        per(c::V_RACED),
        per(c::R_HIT_PROOF),
        per(c::R_HIT_SHARE),
        per(c::R_FULL_NONE),
        per(c::R_FULL_SPAN),
        per(c::R_FULL_MADE),
        per(c::R_FULL_TOUCHED),
        per(c::R_FULL_ALIAS),
        per(c::R_FULL_LEVEL),
        per(c::R_FULL_TESTED),
        per(c::R_FULL_DEBUG),
        per(c::R_CAPTURES),
        per(c::R_NOT_UAV),
        per(c::R_NOT_BUFFER),
        per(c::R_NOT_TWIN),
        per(c::R_NOT_ALIAS),
        per(c::R_NOT_UNSETTLED),
        per(c::R_NOT_RACED),
        per(c::R_LOCKED_STAMPS),
        per(c::R_BAD),
        per(c::R_CHECK_RACED),
        mean(&t, c::T_FULL_NS, c::T_FULL_N),
        mean(&t, c::T_CHEAP_NS, c::T_CHEAP_N),
        mean(&t, c::T_MADE_NS, c::T_MADE_N),
        mean(&t, c::T_HIT_NS, c::T_HIT_N),
        mean(&t, c::T_LOOK_NS, c::T_LOOK_N),
        mean(&t, c::T_MAP_NS, c::T_MAP_N),
        saved_ns(&t) / 1e6 / frames,
    );
    let bad = t[c::P_BAD] + t[c::V_BAD] + t[c::R_BAD];
    if bad != 0 {
        tracing::warn!(bad, "lane46 slot fast: BAD in =check (a fast answer differed from the old way's)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_off_unless_one_or_check_and_the_parts_parse() {
        for (value, want) in [(None, OFF), (Some("0"), OFF), (Some("2"), OFF), (Some("on"), OFF), (Some("1"), ON), (Some(" check "), CHECK)] {
            assert_eq!(parse(value), want, "{value:?}");
        }
        for (value, want) in [
            (None, ALL),
            (Some(""), ALL),
            (Some("  "), ALL),
            (Some("placed"), PLACED),
            (Some("views"), VIEWS),
            (Some("ready"), READY),
            (Some("placed, ready"), PLACED | READY),
            (Some("views,placed,ready"), ALL),
            (Some("nothing"), 0),
            (Some("views,nothing"), VIEWS),
        ] {
            assert_eq!(parse_parts(value), want, "{value:?}");
        }
        assert_eq!(parts_text(ALL), "placed,views,ready");
        assert_eq!(parts_text(0), "none");
        // A part is on only with the switch.
        std::thread::spawn(|| {
            PARTS_IN_TEST.set(Some(PLACED | READY));
            MODE_IN_TEST.set(Some(OFF));
            assert!(!on(PLACED) && !on(VIEWS) && !on(READY) && !checking());
            MODE_IN_TEST.set(Some(ON));
            assert!(on(PLACED) && !on(VIEWS) && on(READY) && !checking());
            MODE_IN_TEST.set(Some(CHECK));
            assert!(on(PLACED) && !on(VIEWS) && on(READY) && checking());
        })
        .join()
        .unwrap();
    }

    /// A thread's counts reach the shared counters when it gives them, and
    /// the line takes them (and prints with nothing counted too).
    #[test]
    fn counts_are_given_and_taken() {
        std::thread::spawn(|| {
            let before = seen(c::V_CLEARS);
            add(c::V_CLEARS, 3);
            assert_eq!(seen(c::V_CLEARS), before + 3);
            flush_here();
            assert!(LOCAL.with(|l| l.iter().all(|c| c.get() == 0)));
            // 1 in 64 of an arm is timed.
            let timed = (0..640).filter(|_| sampled(T_MADE)).count();
            assert_eq!(timed, 10);
        })
        .join()
        .unwrap();
        line(1.0);
    }

    /// The resource description of a 64x64 BC7 texture, one level (as
    /// `super::super`'s tests).
    pub(crate) const PLACED_BC7: [u32; 14] = [3, 0, 0, 0, 64, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0];

    /// Memory of our own for a texture of description `resource` (it stays).
    pub(crate) fn placed_memory(resource: &[u32; 14]) -> u64 {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let len = crate::resource::placed_bytes(resource).unwrap() as usize;
        // SAFETY: memory of our own that stays.
        let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        assert_ne!(at, 0);
        at
    }

    /// The part `placed`: past the thread's last answer, the map answers as
    /// the table of placed textures does (`=check` asks the table at every
    /// hit: BAD 0), for two memories and two descriptions; a full map is
    /// cleared, and an answer it lost is asked of the table again and kept.
    #[test]
    fn the_placed_map_answers_as_the_table_of_placed_textures() {
        if crate::host::host().is_none() {
            assert!(std::env::var_os("VICTORY_WARP").is_none(), "WARP was asked for: a host device");
            return;
        }
        std::thread::spawn(|| {
            for mode in [ON, CHECK] {
                MODE_IN_TEST.set(Some(mode));
                PARTS_IN_TEST.set(Some(PLACED));
                PLACED_MAP.with_borrow_mut(|m| m.clear());
                let (at, other) = (placed_memory(&PLACED_BC7), placed_memory(&PLACED_BC7));
                let mut srgb = PLACED_BC7;
                srgb[8] = 99;
                let (hits, misses, bad) = (seen(c::P_HITS), seen(c::P_MISSES), seen(c::P_BAD));
                // Asked of the table once each, then kept.
                let a = super::super::placed_at(at, &PLACED_BC7).expect("a texture made");
                let b = super::super::placed_at(other, &PLACED_BC7).expect("a texture made");
                let s = super::super::placed_at(at, &srgb).expect("a texture made");
                assert_eq!(seen(c::P_MISSES), misses + 3, "{mode}: three looked up in the table");
                assert!(a != b && a != s && b != s, "{mode}: three textures");
                // Past the last answer: the map's, as the table's.
                for (address, desc, want) in [(at, PLACED_BC7, a), (other, PLACED_BC7, b), (at, srgb, s), (at, srgb, s)] {
                    assert_eq!(super::super::placed_at(address, &desc), Some(want), "{mode}");
                    assert_eq!(crate::resource::texture_at(address, &desc), Some(want), "{mode}: the table's answer");
                    assert_eq!(placed_peek(address, &desc), Some(want), "{mode}: kept");
                }
                // (The fourth is the last answer: not the map's.)
                assert_eq!(seen(c::P_HITS), hits + 3, "{mode}: found in the map");
                assert_eq!(seen(c::P_BAD), bad, "{mode}: BAD 0");
                // Filled up: cleared, and asked of the table again.
                let clears = seen(c::P_CLEARS);
                for k in 0..PLACED_MOST as u64 {
                    placed_keep(0x7000_0000_0000 + k * 0x1_0000, &PLACED_BC7, (0x1000 + k as usize * 8) as crate::object::This);
                }
                assert_eq!(seen(c::P_CLEARS), clears + 1, "{mode}: cleared once full");
                assert_eq!(placed_peek(at, &PLACED_BC7), None, "{mode}: gone with the clear");
                let misses = seen(c::P_MISSES);
                assert_eq!(super::super::placed_at(at, &PLACED_BC7), Some(a), "{mode}: the table's answer again");
                assert_eq!(seen(c::P_MISSES), misses + 1, "{mode}");
                assert_eq!(placed_peek(at, &PLACED_BC7), Some(a), "{mode}: kept again");
                PLACED_MAP.with_borrow_mut(|m| m.clear());
            }
            // Off: nothing kept.
            MODE_IN_TEST.set(Some(OFF));
            let at = placed_memory(&PLACED_BC7);
            let t = super::super::placed_at(at, &PLACED_BC7).expect("a texture made");
            let elsewhere = placed_memory(&PLACED_BC7);
            assert!(super::super::placed_at(elsewhere, &PLACED_BC7).is_some());
            assert_eq!(super::super::placed_at(at, &PLACED_BC7), Some(t));
            assert_eq!(placed_peek(at, &PLACED_BC7), None, "off: no map");
        })
        .join()
        .unwrap();
    }

    #[test]
    fn the_saving_is_hits_at_the_difference_of_the_means() {
        let mut t = [0u64; COUNTERS];
        t[c::R_HIT_PROOF] = 10;
        t[c::R_HIT_SHARE] = 10;
        (t[c::T_FULL_NS], t[c::T_FULL_N]) = (1000, 1);
        (t[c::T_CHEAP_NS], t[c::T_CHEAP_N]) = (200, 2);
        t[c::V_HITS] = 5;
        (t[c::T_MADE_NS], t[c::T_MADE_N]) = (900, 1);
        (t[c::T_HIT_NS], t[c::T_HIT_N]) = (100, 1);
        // No map sample: placed hits count nothing.
        t[c::P_HITS] = 1000;
        (t[c::T_LOOK_NS], t[c::T_LOOK_N]) = (300, 1);
        assert_eq!(saved_ns(&t), 20.0 * 900.0 + 5.0 * 800.0);
    }
}
