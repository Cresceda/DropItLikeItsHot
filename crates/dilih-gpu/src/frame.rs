//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie
//! the clock to presentation if a title paces by them.
//!
//! `DILIH_FRAME_INTERVAL_MS=<ms>` ticks at that interval whatever the
//! title sets (16.667: 60 a second; 0: no wait at all, every wait ends at
//! once); unset, the title's interval as before. The loader gives the title
//! the matching frame rate too (`dilih_loader::frame_rate`), as the title
//! would otherwise keep to its 30 with a limiter of its own.
//! `DILIH_UNCAP=1` is the same as `0` whatever `DILIH_FRAME_INTERVAL_MS`
//! says (the launcher sets 16.667, the 60 cap). `DILIH_FRAME_RATE=30|40|60`
//! is that rate's interval, ahead of `DILIH_FRAME_INTERVAL_MS`.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);

/// `DILIH_FRAME_INTERVAL_MS`: the interval asked for in place of the
/// title's (zero: no wait). Read once.
fn asked() -> Option<Duration> {
    static ASKED: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        if uncapped(std::env::var("DILIH_UNCAP").ok().as_deref()) {
            tracing::info!("no frame interval: every frame wait ends at once, and the title's own limit is lifted (DILIH_UNCAP)");
            return Some(Duration::ZERO);
        }
        if let Ok(rate) = std::env::var("DILIH_FRAME_RATE") {
            match rate_spec(&rate).and_then(parse_ms) {
                Some(d) => {
                    tracing::info!(interval = ?d, rate, "frame interval of ours in place of the title's (DILIH_FRAME_RATE)");
                    return Some(d);
                }
                None => tracing::warn!(rate, "DILIH_FRAME_RATE: expected 30, 40 or 60; DILIH_FRAME_INTERVAL_MS or the title's interval kept"),
            }
        }
        let spec = std::env::var("DILIH_FRAME_INTERVAL_MS").ok()?;
        let ms = parse_ms(&spec);
        match ms {
            Some(d) => tracing::info!(interval = ?d, "frame interval of ours in place of the title's (DILIH_FRAME_INTERVAL_MS)"),
            None => tracing::warn!(spec, "DILIH_FRAME_INTERVAL_MS: expected milliseconds from 0 to 1000; the title's interval kept"),
        }
        ms
    })
}

/// `DILIH_UNCAP=1`: no frame cap at all, as `DILIH_FRAME_INTERVAL_MS=0`, whatever that says (the
/// launcher sets 16.667). The title's own limit follows (`dilih_loader::frame_rate`: its rate 0,
/// its "no limit").
pub(crate) fn uncapped(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// `DILIH_FRAME_RATE`'s rate as `DILIH_FRAME_INTERVAL_MS` would say it
/// (`dilih_loader::frame_rate::rate_interval_ms` gives the title the same).
fn rate_spec(rate: &str) -> Option<&'static str> {
    match rate.trim() {
        "30" => Some("33.333"),
        "40" => Some("25"),
        "60" => Some("16.667"),
        _ => None,
    }
}

/// `16.667` → 16,667 us; 0 → zero; negative, more than a second or not a
/// number → `None`.
fn parse_ms(spec: &str) -> Option<Duration> {
    let ms = spec.trim().parse::<f64>().ok().filter(|ms| ms.is_finite() && (0.0..=1000.0).contains(ms))?;
    Some(Duration::from_nanos((ms * 1e6).round() as u64))
}

struct Clock {
    start: Instant,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HRESULT {
    let asked_by_title = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    let interval = asked().unwrap_or(asked_by_title);
    tracing::info!(?interval, title = ?asked_by_title, "frame interval");
    // A new interval starts from now, after the last tick handed out.
    let first = LAST
        .iter()
        .map(|t| t.load(Ordering::Relaxed))
        .max()
        .unwrap_or(0);
    *clock() = Some(Clock {
        start: Instant::now(),
        interval,
        first,
    });
    S_OK
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub static PRESENTED_DRAWS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// Microseconds from the first call ([`ms_into_frame`]'s clock).
fn clock_us() -> u64 {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64 + 1
}

/// When the title's current frame began (its frame wait ended), on [`clock_us`]; 0 before the first.
static BEGUN_US: AtomicU64 = AtomicU64::new(0);

/// Milliseconds since the title's current frame began (its last frame wait
/// ended); 0 before the first frame. The storage workers hold back while a
/// frame runs late (`DILIH_DSTORAGE_LATE_DECODERS`).
pub fn ms_into_frame() -> u64 {
    match BEGUN_US.load(Ordering::Relaxed) {
        0 => 0,
        begun => clock_us().saturating_sub(begun) / 1000,
    }
}

/// At the first frame wait after the gameplay clock started ([`gameplay_ms`]), the title's
/// thread is held, once, until no host pipeline has been waiting to be made for 1 s, at most
/// `DILIH_HOLD_FOR_PIPELINES_S` seconds (180 unless given). Held, the screen stays on that
/// first frame, and the world shows with its pipelines made. (Pipelines that are never made, "0
/// being made" on the frame-rate line, are another matter.)
fn hold_at_first_world_frame() {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !*ON.get_or_init(|| std::env::var("DILIH_HOLD_FOR_PIPELINES").is_ok_and(|v| v.trim() == "1"))
        || gameplay_ms().is_none()
        || HELD.swap(true, Ordering::Relaxed)
    {
        return;
    }
    let cap = std::env::var("DILIH_HOLD_FOR_PIPELINES_S").ok().and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(180.0);
    let started = std::time::Instant::now();
    let first = crate::pipeline::making();
    tracing::info!(waiting = first, at_most_s = cap, "holding the title at its first world frame until the pipeline queue is empty (DILIH_HOLD_FOR_PIPELINES)");
    let mut empty_since: Option<std::time::Instant> = None;
    // (For the hang watch: no frame begins meanwhile, by this switch's wish.)
    let _site = crate::hangwatch::at(&"held at the first world frame until its pipelines are made (DILIH_HOLD_FOR_PIPELINES)");
    loop {
        let waiting = crate::pipeline::making();
        if waiting == 0 {
            if empty_since.get_or_insert_with(std::time::Instant::now).elapsed().as_secs_f64() >= 1.0 {
                break;
            }
        } else {
            empty_since = None;
        }
        if started.elapsed().as_secs_f64() >= cap {
            tracing::warn!(waiting, "DILIH_HOLD_FOR_PIPELINES: the pipeline queue did not empty in time; the title goes on");
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    tracing::info!(
        held_s = format_args!("{:.1}", started.elapsed().as_secs_f64()),
        waiting_at_start = first,
        "released the title: the world's pipelines are made (DILIH_HOLD_FOR_PIPELINES)"
    );
}

/// Until the gameplay clock starts ([`gameplay_ms`]: boot, logos, menus, loading screens) the
/// title's frame waits end at once, so those frames are not held to its interval.
fn load_unpaced() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_LOAD_UNPACED").is_ok_and(|v| v.trim() == "1"))
}

/// When the first frame of 500 draws or more was presented: the gameplay clock's zero
/// ([`gameplay_ms`]).
static GAMEPLAY_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// The draws run on the host between the last two presents ([`gameplay_drew`]).
static FRAME_DRAWS: AtomicU64 = AtomicU64::new(0);

/// How many draws ran on the host between the last two presents: a few for a
/// menu or a loading screen, hundreds and more for the world.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn last_frame_draws() -> u64 {
    FRAME_DRAWS.load(Ordering::Relaxed)
}

/// At a present: the draws run on the host so far ([`gameplay_ms`]).
pub(crate) fn gameplay_drew(drawn: u64) {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let before = LAST.swap(drawn, Ordering::Relaxed);
    FRAME_DRAWS.store(drawn.saturating_sub(before), Ordering::Relaxed);
    if GAMEPLAY_START.get().is_none() && drawn.saturating_sub(before) >= 500 {
        let _ = GAMEPLAY_START.set(std::time::Instant::now());
        tracing::info!(frame = current(), "gameplay clock started (the first frame of 500 draws or more)");
    }
}

/// Milliseconds since the first frame of 500 draws or more, `None` before it: what
/// `DILIH_INPUT_RECORD` and `DILIH_INPUT_PLAY` time the world's inputs by, so a replay follows
/// the scene, not the frame rate.
pub fn gameplay_ms() -> Option<u64> {
    GAMEPLAY_START.get().map(|t| t.elapsed().as_millis() as u64)
}

/// For tests of what is done once a frame.
#[cfg(test)]
pub(crate) fn test_advance() {
    FRAME.fetch_add(1, Ordering::Relaxed);
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

/// The next tick after now and after the last one a wait for `kind` ended
/// on (an event happens once per tick: a wait woken a little early must not
/// let the next one end on the same tick), and how long until it.
fn next_tick(kind: u32) -> (u64, Duration) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval: asked().unwrap_or(SIXTIETH),
        first: 0,
    });
    if c.interval.is_zero() {
        // No wait: every wait ends at once, on a tick of its own.
        let tick = last(kind).load(Ordering::Relaxed) + 1;
        return (tick, Duration::ZERO);
    }
    let elapsed = c.start.elapsed().as_nanos();
    let interval = c.interval.as_nanos().max(1);
    let tick =
        (c.first + (elapsed / interval + 1) as u64).max(last(kind).load(Ordering::Relaxed) + 1);
    let at = u128::from(tick - c.first) * interval;
    (
        tick,
        Duration::from_nanos(at.saturating_sub(elapsed) as u64),
    )
}

/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    let origin = kind == ORIGIN;
    // (`DILIH_HOLD_FOR_PIPELINES=1`) Once, at the first world frame, until its pipelines are made.
    if origin {
        hold_at_first_world_frame();
    }
    #[cfg(windows)]
    let began = Instant::now();
    let (mut tick, mut wait) = next_tick(kind);
    let limit = Duration::from_millis(u64::from(timeout_ms));
    // A blocking wait for an event that has happened since the last wait
    // for it ended (a frame took longer than a tick) ends at once, on the
    // tick that passed: sleeping on to the next one cost 17 ms of every
    // 730 ms frame (run 58: "2.0 frame waits sleeping 16.8 ms"). Polls (a
    // time-out shorter than a tick) answer as before.
    // `DILIH_LATE_WAITS=1` sleeps to the next tick, as before.
    static SLEEP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*SLEEP.get_or_init(|| std::env::var_os("DILIH_LATE_WAITS").is_some_and(|v| v == "1"))
        && limit >= wait
        && tick > last(kind).load(Ordering::Relaxed) + 1
    {
        tick -= 1;
        wait = Duration::ZERO;
    }
    let _called = crate::timeline::span("the title's frame wait");
    // (`DILIH_LOAD_UNPACED=1`) Before the world: no wait, and no tick taken, so pacing goes
    // on from the clock when the world shows.
    let unpaced = load_unpaced() && gameplay_ms().is_none();
    if unpaced {
        wait = Duration::ZERO;
    }
    let hr = if unpaced {
        S_OK
    } else if wait > limit {
        std::thread::sleep(limit);
        TIMEOUT
    } else {
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        last(kind).fetch_max(tick, Ordering::Relaxed);
        S_OK
    };
    #[cfg(all(windows, feature = "diagnostics"))]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, wait.min(limit).as_micros() as u64);
    }
    // (#75) For the frame-rate line in every build.
    #[cfg(windows)]
    crate::framelog::add(crate::framelog::T::PaceUs, wait.min(limit).as_micros() as u64);
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        BEGUN_US.store(clock_us(), Ordering::Relaxed);
        pace::begun();
        // Frame generation's latency markers: the simulation begins.
        #[cfg(windows)]
        crate::streamline::title_frame_begins(crate::queue::presents_so_far());
        // (#75) The frame log's frame ends here, as its doc says (it was
        // never called: `DILIH_FRAME_LOG=1` printed nothing).
        #[cfg(windows)]
        crate::framelog::frame();
        #[cfg(windows)]
        crate::threadcpu::note_frame_thread();
        // (`DILIH_STREAM_LINE`) The streaming line, once a second.
        #[cfg(windows)]
        crate::streamlog::frame();
        // (`DILIH_BAKE_TRACE`) The bakes whose fence is set, and a census
        // frame that is over.
        #[cfg(windows)]
        crate::baketrace::frame();
        // The smoothness line counts the same frames (`DILIH_SMOOTH_LINE`).
        #[cfg(windows)]
        crate::smooth::frame();
        // (`DILIH_WS_FLOOR`) The working-set floor steered, its line every 5 s.
        #[cfg(windows)]
        crate::wsfloor::frame();
        // From the first frame on, a stall of the frames is reported (`DILIH_HANG_WATCH_S`).
        crate::hangwatch::start();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::debug!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait"
    );
    // (`DILIH_TITLE_WAITS`) By thread, for the line "title threads": the title's pacing.
    #[cfg(windows)]
    crate::titlewait::add(crate::titlewait::Kind::Frame, began.elapsed().as_nanos() as u64);
    hr
}

/// How even the frames are (`DILIH_TIMER_LOG=1`): the times between frame
/// beginnings, logged every 5 s by bands, with the pairs of a short frame
/// next to a long one (a 16/33 alternation shows as many of them).
mod pace {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// Upper edges of the bands, in milliseconds (the last band is open).
    const BANDS: [f64; 6] = [12.0, 20.0, 28.0, 38.0, 55.0, 70.0];

    struct Stats {
        since: Instant,
        last: Option<Instant>,
        last_ms: f64,
        bands: [u32; 7],
        sum_ms: f64,
        max_ms: f64,
        n: u32,
        alternations: u32,
    }

    static STATS: Mutex<Option<Stats>> = Mutex::new(None);

    fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var("DILIH_TIMER_LOG").is_ok_and(|v| v.trim() == "1"))
    }

    pub(super) fn begun() {
        if !on() {
            return;
        }
        let now = Instant::now();
        let mut stats = STATS.lock().unwrap_or_else(|e| e.into_inner());
        let s = stats.get_or_insert_with(|| Stats {
            since: now,
            last: None,
            last_ms: 0.0,
            bands: [0; 7],
            sum_ms: 0.0,
            max_ms: 0.0,
            n: 0,
            alternations: 0,
        });
        if let Some(last) = s.last.replace(now) {
            let ms = (now - last).as_secs_f64() * 1e3;
            let band = BANDS.iter().position(|&edge| ms < edge).unwrap_or(BANDS.len());
            s.bands[band] += 1;
            s.sum_ms += ms;
            s.max_ms = s.max_ms.max(ms);
            if s.n > 0 && (ms < 20.0 && s.last_ms > 28.0 || ms > 28.0 && s.last_ms < 20.0) {
                s.alternations += 1;
            }
            s.last_ms = ms;
            s.n += 1;
        }
        if now - s.since >= Duration::from_secs(5) && s.n > 0 {
            tracing::info!(
                frames = s.n,
                mean_ms = format_args!("{:.2}", s.sum_ms / f64::from(s.n)),
                max_ms = format_args!("{:.1}", s.max_ms),
                bands = ?s.bands,
                alternations = s.alternations,
                "frame pacing: times between frame beginnings (bands <12, <20, <28, <38, <55, <70, more ms)"
            );
            s.since = now;
            s.bands = [0; 7];
            s.sum_ms = 0.0;
            s.max_ms = 0.0;
            s.n = 0;
            s.alternations = 0;
        }
    }
}

/// Device method: no statistics are kept, so none are returned.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncap_is_one_only() {
        assert!(uncapped(Some("1")));
        assert!(uncapped(Some(" 1 ")));
        assert!(!uncapped(Some("0")));
        assert!(!uncapped(Some("")));
        assert!(!uncapped(None));
    }

    #[test]
    fn frame_rates_are_their_intervals() {
        assert_eq!(rate_spec("40").and_then(parse_ms), Some(Duration::from_millis(25)));
        assert_eq!(rate_spec(" 60").and_then(parse_ms), Some(Duration::from_micros(16_667)));
        assert_eq!(rate_spec("30").and_then(parse_ms), Some(Duration::from_micros(33_333)));
        assert_eq!(rate_spec("120"), None);
    }

    #[test]
    fn the_switch_reads_milliseconds() {
        assert_eq!(parse_ms("16.667"), Some(Duration::from_micros(16_667)));
        assert_eq!(parse_ms(" 8.333 "), Some(Duration::from_micros(8_333)));
        assert_eq!(parse_ms("0"), Some(Duration::ZERO));
        assert_eq!(parse_ms("-1"), None);
        assert_eq!(parse_ms("1001"), None);
        assert_eq!(parse_ms("NaN"), None);
        assert_eq!(parse_ms("fast"), None);
    }

    #[test]
    fn waits_end_on_ticks_and_count_frames() {
        let null = std::ptr::null();
        assert_eq!(set_interval(null, null, 2_000, 1, 0), S_OK);
        let mut first = 0;
        assert_eq!(wait(null, 0, 1_000, std::ptr::null(), 0, &mut first), S_OK);
        let before = Instant::now();
        let mut second = 0;
        assert_eq!(wait(null, 0, 1_000, std::ptr::null(), 0, &mut second), S_OK);
        assert!(second > first);
        // At the tick, not at the time-out (a busy PC may wake it late).
        assert!(before.elapsed() <= Duration::from_millis(500));
        assert_eq!(wait(null, 0, 0, std::ptr::null(), 0, &mut second), TIMEOUT);
        // Tokens count frames, a frame started early on a time-out too.
        let mut early = 0;
        let flags = TOKEN_ON_TIMEOUT;
        assert_eq!(
            wait(null, 0, 0, std::ptr::null(), flags, &mut early),
            TIMEOUT
        );
        let mut next = 0;
        assert_eq!(wait(null, 0, 1_000, std::ptr::null(), 0, &mut next), S_OK);
        assert!(early == second + 1 && next == early + 1);
        assert!(LAST[0].load(Ordering::Relaxed) >= 2);

        // The title's loop (the clock is global, so in the same test): an
        // origin poll that times out (and starts the frame), then a
        // blocking flip wait. Each flip takes its own tick.
        const FLIP: u32 = 2;
        // (The ticks are far apart, and it may take a few tries: a busy PC
        // wakes a wait tens of milliseconds late at times.)
        assert_eq!(set_interval(null, null, 60_000, 3, 0), S_OK);
        let mut token = 0;
        let mut four = || -> Vec<u64> {
            (0..4)
                .map(|_| {
                    let _ = wait(null, 0, 0, std::ptr::null(), TOKEN_ON_TIMEOUT, &mut token);
                    assert_eq!(
                        wait(null, FLIP, u32::MAX, std::ptr::null(), 0, &mut token),
                        S_OK
                    );
                    LAST[2].load(Ordering::Relaxed)
                })
                .collect()
        };
        let mut flips = four();
        for _ in 0..10 {
            if flips.windows(2).all(|w| w[1] == w[0] + 1) {
                break;
            }
            flips = four();
        }
        assert!(flips.windows(2).all(|w| w[1] == w[0] + 1), "{flips:?}");
        // Even when a flip wait begins on the tick another just ended on.
        let (tick, _) = next_tick(FLIP);
        assert!(tick > flips[3]);
    }
}
