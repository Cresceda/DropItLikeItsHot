//! Buffers made before anyone asks, on a thread of our own (`DILIH_ALLOC_AHEAD`; on by
//! default, `0`: whoever asks makes its own, as before).
//!
//! New memory is waited for until the system has made it resident ([`resident`]) and, where
//! the card reads it, until it is mapped ([`mapped`]). Those waits fell on whichever thread
//! asked, and the ones that ask most are the threads that record and submit lists: a scratch
//! chunk when the spare ones ran out, the host copy of a small title buffer, a small buffer on
//! the card. With the card near its budget or the PC short of memory the system pages first,
//! and a wait runs long: measured on an RTX 5080 over a 240 s walk, some 31,000 waits for
//! residency, 10.6 s in all, the longest 583 ms; while the camera turned, 13 to 27 frames of
//! over 100 ms in two minutes; at a scene's start 2.8 s of 4 spent making buffers.
//!
//! So a thread below normal priority keeps a lane per kind and size: buffers made, resident
//! and (where the card reads them) mapped, ready to be handed out. A lane holds as many as
//! were asked of it in the busiest second of the last eight ([`Demand`]), never more than its
//! byte cap; a lane no one asked of holds none. What a taker gets is what it would have made:
//! new, zeroed, its memory there. A lane found empty is no failure: the taker makes its own on
//! its own thread, as before, and that is counted. The waits stay; only who waits changes.
//!
//! This thread's waits for a mapping go through a queue of their own ([`mapped`]), so no other
//! thread queues behind them. The PC's lanes are emptied and not refilled while its commit is
//! nearly gone (`crate::residency::critical_commit`); the card's lane is filled only while
//! the card has a fifth of its budget free.
//!
//! [`say`] writes one line every ten seconds, with the switch on or off: the residency and
//! mapping waits of every other thread (count, milliseconds, the longest) and of this one,
//! and what the lanes and the card's scratch pool ([`super::recycle`]) did. Two runs compare
//! on it.

use std::cell::Cell;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use super::*;

mod lanepress;

/// How many windows of asking a lane looks back over.
const WINDOWS: usize = 8;

/// One window of asking.
const WINDOW: Duration = Duration::from_secs(1);

/// The thread's sleep while no lane is short (an ask wakes it sooner).
const IDLE: Duration = Duration::from_millis(50);

/// A lane whose buffer could not be made is left alone this long.
const RETRY: Duration = Duration::from_millis(250);

/// The line's interval.
const SAY_EVERY_MS: u64 = 10_000;

/// The small buffers' size: a title buffer's host copy is rounded up to it, and it is the
/// smallest a committed buffer takes on the card anyway.
const SMALL: u64 = 1 << 16;

/// The card's lane is filled while its use stays under this share of the budget (hundredths).
const CARD_HUNDREDTHS: u64 = 80;

/// How often each of the last [`WINDOWS`] windows was asked, and the current one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Demand {
    past: [u32; WINDOWS],
    next: usize,
    now: u32,
}

impl Demand {
    pub(super) const fn new() -> Self {
        Demand {
            past: [0; WINDOWS],
            next: 0,
            now: 0,
        }
    }

    /// One more ask in the current window.
    pub(super) fn ask(&mut self) {
        self.now = self.now.saturating_add(1);
    }

    /// The current window is over: it joins the past ones, replacing the oldest.
    pub(super) fn roll(&mut self) {
        self.past[self.next] = self.now;
        self.next = (self.next + 1) % WINDOWS;
        self.now = 0;
    }

    /// The most asks of any window looked back over, the current one included.
    pub(super) fn peak(&self) -> u32 {
        self.past.iter().copied().fold(self.now, u32::max)
    }
}

/// What a lane makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// A list's scratch chunk: upload memory, mapped ([`new_chunk`]).
    Upload,
    /// A buffer in the PC's memory that the CPU maps and shaders write ([`Host::shared_buffer`]).
    Shared,
    /// A buffer in the card's memory that shaders write ([`Host::uav_buffer`]).
    Card,
}

/// The lanes: kind, size, and the most bytes a lane keeps ready.
const LANES: [(Kind, u64, u64); 4] = [
    (Kind::Upload, SCRATCH_FIRST, 4 << 20),
    (Kind::Upload, SCRATCH_CHUNK, 32 << 20),
    (Kind::Shared, SMALL, 32 << 20),
    (Kind::Card, SMALL, 16 << 20),
];

/// Something made ahead.
enum Made {
    Chunk(Chunk),
    /// The buffer and its mapping.
    Mapped(ID3D12Resource, usize),
    Card(ID3D12Resource),
}

/// Buffers of one kind and size made ahead, and how often they were asked for lately.
pub(super) struct Lane<T> {
    size: u64,
    /// The most kept ready.
    cap: usize,
    /// Ready, the newest last.
    ready: Vec<T>,
    demand: Demand,
}

impl<T> Lane<T> {
    /// A lane of `size`-byte buffers keeping at most `cap_bytes` of them ready.
    pub(super) const fn new(size: u64, cap_bytes: u64) -> Self {
        Lane {
            size,
            cap: (cap_bytes / size) as usize,
            ready: Vec::new(),
            demand: Demand::new(),
        }
    }

    /// Half the cap (a PC with little memory).
    fn halve(&mut self) {
        self.cap = (self.cap / 2).max(1);
    }

    /// Someone asks: the newest ready one, if any. The ask counts either way.
    pub(super) fn take(&mut self) -> Option<T> {
        self.demand.ask();
        self.ready.pop()
    }

    /// How many to keep ready: the busiest recent window's asks, within the cap.
    pub(super) fn want(&self) -> usize {
        (self.demand.peak() as usize).min(self.cap)
    }

    /// How many more to make now.
    pub(super) fn short(&self) -> usize {
        self.want().saturating_sub(self.ready.len())
    }

    /// How many more to make now when the lane may hold at most `limit` ([`lanepress::limit`]).
    pub(super) fn short_within(&self, limit: usize) -> usize {
        self.want().min(limit).saturating_sub(self.ready.len())
    }

    /// What is ready past `limit`, the oldest first, to be let go.
    pub(super) fn trim_to(&mut self, limit: usize) -> Vec<T> {
        let past = self.ready.len().saturating_sub(limit);
        self.ready.drain(..past).collect()
    }

    /// Keeps `made` unless the lane already holds what it wants (asking fell while it was
    /// made): then it comes back, to be let go.
    pub(super) fn keep(&mut self, made: T) -> Option<T> {
        if self.ready.len() >= self.want() {
            return Some(made);
        }
        self.ready.push(made);
        None
    }

    /// The window is over; what is ready past the new want comes back, the oldest first.
    pub(super) fn roll(&mut self) -> Vec<T> {
        self.demand.roll();
        let past = self.ready.len().saturating_sub(self.want());
        self.ready.drain(..past).collect()
    }

    /// Everything ready, to be let go.
    pub(super) fn clear(&mut self) -> Vec<T> {
        std::mem::take(&mut self.ready)
    }

    /// Bytes ready.
    pub(super) fn bytes(&self) -> u64 {
        self.ready.len() as u64 * self.size
    }
}

/// The lanes' contents, in [`LANES`]' order.
static READY: [Mutex<Lane<Made>>; 4] = [
    Mutex::new(Lane::new(LANES[0].1, LANES[0].2)),
    Mutex::new(Lane::new(LANES[1].1, LANES[1].2)),
    Mutex::new(Lane::new(LANES[2].1, LANES[2].2)),
    Mutex::new(Lane::new(LANES[3].1, LANES[3].2)),
];

fn lane(i: usize) -> std::sync::MutexGuard<'static, Lane<Made>> {
    READY[i].lock().unwrap_or_else(|e| e.into_inner())
}

/// Counters since the start, by [`at`].
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
mod at {
    /// Handed out ready.
    pub(super) const SERVED: usize = 0;
    /// Asks a lane had none ready for, made by the asker; their microseconds, the longest.
    pub(super) const MISSED: usize = 1;
    pub(super) const MISSED_US: usize = 2;
    pub(super) const MISSED_LONGEST: usize = 3;
    /// Made here, and their microseconds.
    pub(super) const MADE: usize = 4;
    pub(super) const MADE_US: usize = 5;
    /// Made here and let go unused.
    pub(super) const RELEASED: usize = 6;
}

/// Waits for new memory, by row: other threads' for residency, other threads' for a mapping,
/// this thread's for residency, this thread's for a mapping. Each: count, microseconds, the
/// longest, the longest since the last line.
static WAITS: [[AtomicU64; 4]; 4] = [const { [const { AtomicU64::new(0) }; 4] }; 4];

thread_local! {
    /// Whether this is the thread that fills the lanes.
    static FILLING: Cell<bool> = const { Cell::new(false) };
}

/// Whether the calling thread is the one that fills the lanes.
pub(super) fn on_standby() -> bool {
    FILLING.get()
}

/// A wait for new memory of `us` microseconds ([`resident`], or with `mapping` [`mapped`]),
/// counted for [`say`].
pub(super) fn waited(mapping: bool, us: u64) {
    let row = usize::from(mapping) + if on_standby() { 2 } else { 0 };
    let w = &WAITS[row];
    w[0].fetch_add(1, Ordering::Relaxed);
    w[1].fetch_add(us, Ordering::Relaxed);
    w[2].fetch_max(us, Ordering::Relaxed);
    w[3].fetch_max(us, Ordering::Relaxed);
}

/// Whether lanes serve (off in unit tests, which start no thread).
fn on() -> bool {
    if cfg!(test) {
        return false;
    }
    crate::toggled!("DILIH_ALLOC_AHEAD")
}

/// The lane of `kind` and `size`, if one serves the calling thread.
fn lane_of(kind: Kind, size: u64) -> Option<usize> {
    if !on() || on_standby() {
        return None;
    }
    LANES.iter().position(|&(k, s, _)| k == kind && s == size)
}

/// A buffer of `kind` and `size`: one made ahead if its lane has one ready, else `make()` on
/// the calling thread (counted, when a lane exists).
fn serve(kind: Kind, size: u64, make: impl FnOnce() -> Option<Made>) -> Option<Made> {
    let Some(i) = lane_of(kind, size) else {
        return make();
    };
    let ready = lane(i).take();
    wake();
    if ready.is_some() {
        COUNTS[at::SERVED].fetch_add(1, Ordering::Relaxed);
        lanepress::asked(i, true, 0);
        return ready;
    }
    let started = Instant::now();
    let made = make();
    let us = started.elapsed().as_micros() as u64;
    lanepress::asked(i, false, us);
    COUNTS[at::MISSED].fetch_add(1, Ordering::Relaxed);
    COUNTS[at::MISSED_US].fetch_add(us, Ordering::Relaxed);
    COUNTS[at::MISSED_LONGEST].fetch_max(us, Ordering::Relaxed);
    // (The smoothness line: a frame's thread made a buffer itself.)
    crate::smooth::held(crate::smooth::Stall::Alloc, us);
    made
}

/// A scratch chunk of `size` bytes: made ahead, or by `make`.
pub(super) fn chunk(size: u64, make: impl FnOnce() -> Option<Chunk>) -> Option<Chunk> {
    match serve(Kind::Upload, size, || make().map(Made::Chunk))? {
        Made::Chunk(chunk) => Some(chunk),
        // (A lane holds its own kind only.)
        Made::Mapped(..) | Made::Card(_) => None,
    }
}

/// A buffer the CPU maps, of `size` bytes ([`Host::shared_buffer`]): made ahead, or by `make`.
pub(super) fn shared(
    size: u64,
    make: impl FnOnce() -> Option<(ID3D12Resource, *mut u8)>,
) -> Option<(ID3D12Resource, *mut u8)> {
    match serve(Kind::Shared, size, || make().map(|(buffer, data)| Made::Mapped(buffer, data as usize)))? {
        Made::Mapped(buffer, data) => Some((buffer, data as *mut u8)),
        Made::Chunk(_) | Made::Card(_) => None,
    }
}

/// A buffer on the card of `size` bytes ([`Host::uav_buffer`]): made ahead, or by `make`.
pub(super) fn card(size: u64, make: impl FnOnce() -> Option<ID3D12Resource>) -> Option<ID3D12Resource> {
    match serve(Kind::Card, size, || make().map(Made::Card))? {
        Made::Card(buffer) => Some(buffer),
        Made::Chunk(_) | Made::Mapped(..) => None,
    }
}

/// The filling thread, once started.
static FILLER: OnceLock<std::thread::Thread> = OnceLock::new();

/// Starts the filling thread at the first ask, and wakes it.
fn wake() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        match std::thread::Builder::new().name("dilih-standby".into()).spawn(run) {
            Ok(handle) => {
                let _ = FILLER.set(handle.thread().clone());
                tracing::info!("buffers are made ahead of need on a thread of their own (DILIH_ALLOC_AHEAD=0: not)");
            }
            Err(_) => tracing::warn!("no thread to make buffers ahead: each is made when asked for"),
        }
    });
    if let Some(filler) = FILLER.get() {
        filler.unpark();
    }
}

fn run() {
    {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        // (`DILIH_LANES_PRESSED=1`) At normal priority: under load a thread below it is the
        // last to run, and what it does not fill the askers make.
        if !lanepress::on() {
            // SAFETY: this thread's own priority.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        }
    }
    FILLING.set(true);
    // (The first ask may come while the host is still being set up.)
    let mut tries = 0;
    let host = loop {
        if let Some(host) = host() {
            break host;
        }
        tries += 1;
        if tries > 1200 {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if crate::residency::limited_host_ram() {
        for i in 0..LANES.len() {
            lane(i).halve();
        }
    }
    let mut window = Instant::now();
    let mut retry = [None::<Instant>; LANES.len()];
    loop {
        if window.elapsed() >= WINDOW {
            window = Instant::now();
            roll();
        }
        if !fill(host, &mut retry) {
            std::thread::park_timeout(IDLE);
        }
    }
}

/// A window is over for every lane; what is ready past a lane's want is let go.
fn roll() {
    let mut gone = Vec::new();
    for i in 0..LANES.len() {
        gone.extend(lane(i).roll());
    }
    COUNTS[at::RELEASED].fetch_add(gone.len() as u64, Ordering::Relaxed);
    // Let go outside the locks.
    drop(gone);
}

/// Empties the lanes of the PC's memory.
fn release_pc_lanes() {
    let mut gone = Vec::new();
    for (i, &(kind, _, _)) in LANES.iter().enumerate() {
        if kind != Kind::Card {
            gone.extend(lane(i).clear());
        }
    }
    COUNTS[at::RELEASED].fetch_add(gone.len() as u64, Ordering::Relaxed);
    drop(gone);
}

/// Lets go of what the PC's lanes hold past their limit in `room` ([`lanepress::limit`]).
fn trim_pc_lanes(room: lanepress::Room) {
    let mut gone = Vec::new();
    for (i, &(kind, _, _)) in LANES.iter().enumerate() {
        if kind != Kind::Card {
            let mut l = lane(i);
            let limit = lanepress::limit(room, l.cap);
            gone.extend(l.trim_to(limit));
        }
    }
    COUNTS[at::RELEASED].fetch_add(gone.len() as u64, Ordering::Relaxed);
    drop(gone);
}

/// Makes one buffer for each lane that is short, outside the lanes' locks. Whether anything
/// was made.
fn fill(host: &Host, retry: &mut [Option<Instant>; LANES.len()]) -> bool {
    let critical = crate::residency::critical_commit();
    // (`DILIH_LANES_PRESSED=1`) Short commit empties the PC's lanes only under the floor; above
    // it they keep a quarter of their caps. Off: emptied while commit is short, as before.
    let pressed = lanepress::on();
    let room = if critical && pressed {
        lanepress::pc_room(true, true, crate::residency::upload_refused(), crate::residency::commit_left_now())
    } else {
        lanepress::pc_room(false, critical, false, 0)
    };
    lanepress::pc_held(room);
    match room {
        lanepress::Room::None => release_pc_lanes(),
        lanepress::Room::Quarter => trim_pc_lanes(room),
        lanepress::Room::All => {}
    }
    let mut made_any = false;
    for (i, &(kind, size, _)) in LANES.iter().enumerate() {
        let short = {
            let l = lane(i);
            match kind {
                Kind::Card => l.short(),
                Kind::Upload | Kind::Shared => l.short_within(lanepress::limit(room, l.cap)),
            }
        };
        if retry[i].is_some_and(|until| Instant::now() < until) || short == 0 {
            continue;
        }
        let allowed = match kind {
            // (Asked of the system only for a lane that is short.)
            Kind::Card => {
                let ready = lane(i).bytes();
                let room = host.video_memory().is_none_or(|[budget, used, ..]| {
                    lanepress::card_room(pressed, [budget, used], ready, SMALL, CARD_HUNDREDTHS)
                });
                if !room {
                    lanepress::card_held();
                }
                room
            }
            Kind::Upload | Kind::Shared => room != lanepress::Room::None,
        };
        if !allowed {
            continue;
        }
        let started = Instant::now();
        let made = match kind {
            Kind::Upload => new_chunk(host, size).map(Made::Chunk),
            Kind::Shared => host.shared_buffer_now(size).map(|(buffer, data)| Made::Mapped(buffer, data as usize)),
            Kind::Card => host.uav_buffer_now(size).map(Made::Card),
        };
        let Some(made) = made else {
            retry[i] = Some(Instant::now() + RETRY);
            continue;
        };
        retry[i] = None;
        let us = started.elapsed().as_micros() as u64;
        lanepress::made(i, us);
        COUNTS[at::MADE].fetch_add(1, Ordering::Relaxed);
        COUNTS[at::MADE_US].fetch_add(us, Ordering::Relaxed);
        let back = lane(i).keep(made);
        if back.is_some() {
            COUNTS[at::RELEASED].fetch_add(1, Ordering::Relaxed);
        }
        drop(back);
        made_any = true;
    }
    made_any
}

/// The line of waits for new memory, at most every [`SAY_EVERY_MS`] and only when something
/// happened since the last (called from the sweep, once a second).
pub(super) fn say() {
    // (`DILIH_LANES_PRESSED`, with it on or off) The lanes' 5 s line.
    lanepress::say(
        || {
            (0..LANES.len()).fold((0usize, 0u64), |(n, b), i| {
                let l = lane(i);
                (n + l.ready.len(), b + l.bytes())
            })
        },
        host().and_then(|h| h.video_memory()).map(|[budget, used, ..]| [budget, used]),
    );
    static LAST: AtomicU64 = AtomicU64::new(0);
    static SAID: AtomicU64 = AtomicU64::new(0);
    let now = now_ms();
    let last = LAST.load(Ordering::Relaxed);
    if now < last + SAY_EVERY_MS || LAST.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let w: [[u64; 4]; 4] = std::array::from_fn(|r| {
        std::array::from_fn(|k| {
            if k == 3 {
                WAITS[r][3].swap(0, Ordering::Relaxed)
            } else {
                WAITS[r][k].load(Ordering::Relaxed)
            }
        })
    });
    let c: [u64; 7] = std::array::from_fn(|k| COUNTS[k].load(Ordering::Relaxed));
    let pool = super::recycle::stats();
    let activity = w.iter().map(|r| r[0]).sum::<u64>() + c[at::SERVED] + c[at::MISSED] + pool[0] + pool[1];
    if activity == SAID.swap(activity, Ordering::Relaxed) {
        return;
    }
    let (ready, ready_bytes) = (0..LANES.len()).fold((0usize, 0u64), |(n, b), i| {
        let l = lane(i);
        (n + l.ready.len(), b + l.bytes())
    });
    let ms = |us: u64| us as f64 / 1000.0;
    let switch = |on: bool| if on { "on" } else { "off" };
    tracing::info!(
        "waits for new memory since the start (DILIH_ALLOC_AHEAD {}, DILIH_UAV_POOL {}): other threads {} for residency \
         ({:.1} ms, the longest {:.1} ms; {:.1} ms in the last 10 s) and {} for a mapping ({:.1} ms, the longest {:.1} ms; \
         {:.1} ms in the last 10 s); the standby thread {} and {} ({:.1} and {:.1} ms). Lanes: {} served ready, {} made by \
         the asker ({:.1} ms, the longest {:.1} ms), {} made ahead ({:.1} ms), {} let go unused, {} ready now ({} MB). \
         Scratch buffers on the card: {} reused, {} made, {} kept ({} MB), {} MB let go by trims",
        switch(on()),
        switch(super::recycle::on()),
        w[0][0],
        ms(w[0][1]),
        ms(w[0][2]),
        ms(w[0][3]),
        w[1][0],
        ms(w[1][1]),
        ms(w[1][2]),
        ms(w[1][3]),
        w[2][0],
        w[3][0],
        ms(w[2][1]),
        ms(w[3][1]),
        c[at::SERVED],
        c[at::MISSED],
        ms(c[at::MISSED_US]),
        ms(c[at::MISSED_LONGEST]),
        c[at::MADE],
        ms(c[at::MADE_US]),
        c[at::RELEASED],
        ready,
        ready_bytes >> 20,
        pool[0],
        pool[1],
        pool[2],
        pool[3] >> 20,
        pool[4] >> 20,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The peak is the busiest of the last eight windows and the current one; a window
    /// rolled out nine windows ago no longer counts.
    #[test]
    fn demand_peaks_over_the_last_eight_windows() {
        let mut d = Demand::new();
        assert_eq!(d.peak(), 0);
        for _ in 0..5 {
            d.ask();
        }
        assert_eq!(d.peak(), 5, "the current window counts as it goes");
        d.roll();
        d.ask();
        assert_eq!(d.peak(), 5);
        for _ in 0..WINDOWS - 1 {
            d.roll();
            assert_eq!(d.peak(), 5, "still one of the last eight");
        }
        d.roll();
        assert_eq!(d.peak(), 1, "the busy window is gone, the one after it is not");
        d.roll();
        assert_eq!(d.peak(), 0);
    }

    /// A lane keeps as many ready as the busiest recent window asked for, and none for a
    /// lane no one asked of; the newest ready one is handed out first.
    #[test]
    fn a_lane_keeps_what_its_busiest_window_asked() {
        let mut lane: Lane<u32> = Lane::new(4 << 20, 32 << 20);
        assert_eq!((lane.want(), lane.short()), (0, 0));
        assert_eq!(lane.keep(1), Some(1), "nothing is kept that no one asked for");
        for _ in 0..3 {
            assert_eq!(lane.take(), None);
        }
        assert_eq!((lane.want(), lane.short()), (3, 3));
        assert!(lane.roll().is_empty());
        assert_eq!(lane.want(), 3, "a quiet window does not forget the busy one");
        for made in 10..13 {
            assert_eq!(lane.keep(made), None);
        }
        assert_eq!((lane.short(), lane.bytes()), (0, 12 << 20));
        assert_eq!(lane.keep(13), Some(13), "a full lane gives the extra one back");
        assert_eq!(lane.take(), Some(12));
        assert_eq!(lane.short(), 1);
    }

    /// Once asking falls, what is ready past the want goes at the window's end, the oldest
    /// first; a lane asked of no more keeps nothing.
    #[test]
    fn a_lane_lets_go_once_asking_falls() {
        let mut lane: Lane<u32> = Lane::new(1 << 16, 16 << 20);
        for _ in 0..4 {
            lane.take();
        }
        assert!(lane.roll().is_empty());
        for made in 0..4 {
            assert_eq!(lane.keep(made), None);
        }
        // One ask a window from now on, each made good again.
        for _ in 0..WINDOWS - 1 {
            assert!(lane.take().is_some());
            assert!(lane.roll().is_empty());
            assert_eq!(lane.want(), 4);
            assert_eq!(lane.keep(9), None);
        }
        // The eighth window after the busy one ends: one ask a window is all that is left.
        assert_eq!(lane.take(), Some(9));
        assert_eq!(lane.roll(), vec![0, 1], "the busy window rolled out: the oldest go");
        assert_eq!(lane.want(), 1);
        for _ in 0..WINDOWS - 1 {
            assert!(lane.roll().is_empty());
        }
        // The last window with an ask rolls out.
        assert_eq!(lane.roll(), vec![2]);
        assert_eq!(lane.want(), 0);
        assert!(lane.clear().is_empty());
    }

    /// However busy, a lane keeps no more than its byte cap; halved, half of it.
    #[test]
    fn a_lane_stays_within_its_cap() {
        let mut lane: Lane<u32> = Lane::new(SCRATCH_CHUNK, 32 << 20);
        for _ in 0..1000 {
            lane.take();
        }
        assert_eq!((lane.want(), lane.short()), (8, 8));
        for made in 0..8 {
            assert_eq!(lane.keep(made), None);
        }
        assert_eq!(lane.keep(8), Some(8));
        assert_eq!(lane.bytes(), 32 << 20);
        lane.halve();
        assert_eq!(lane.want(), 4);
        assert_eq!(lane.roll().len(), 4);
    }

    /// The lanes are the sizes asked for: a list's two chunk sizes, and the small buffers on
    /// each side; together they keep at most 84 MiB ready.
    #[test]
    fn the_lanes_are_the_sizes_asked_for() {
        let sizes: Vec<(Kind, u64)> = LANES.iter().map(|&(k, s, _)| (k, s)).collect();
        assert_eq!(
            sizes,
            vec![(Kind::Upload, 256 << 10), (Kind::Upload, 4 << 20), (Kind::Shared, 64 << 10), (Kind::Card, 64 << 10)]
        );
        let caps: Vec<usize> = LANES.iter().map(|&(_, s, b)| Lane::<()>::new(s, b).cap).collect();
        assert_eq!(caps, vec![16, 8, 512, 256]);
        assert!(LANES.iter().map(|&(_, _, b)| b).sum::<u64>() <= 84 << 20);
    }

    /// (`DILIH_LANES_PRESSED`) Held to a limit, a lane makes only up to it and lets go of the
    /// oldest past it; the want it keeps for when the limit is lifted.
    #[test]
    fn a_lane_held_to_a_limit() {
        let mut lane: Lane<u32> = Lane::new(1 << 16, 32 << 20);
        for _ in 0..100 {
            lane.take();
        }
        assert_eq!(lane.short_within(lane.cap), lane.short(), "the cap is no limit");
        assert_eq!(lane.short_within(25), 25);
        for made in 0..25 {
            assert_eq!(lane.keep(made), None);
        }
        assert_eq!(lane.short_within(25), 0);
        assert_eq!(lane.short(), 75, "the want stands");
        assert_eq!(lane.trim_to(20), vec![0, 1, 2, 3, 4], "the oldest go");
        assert_eq!(lane.take(), Some(24), "the newest is handed out");
        assert!(lane.trim_to(0).len() == 19 && lane.bytes() == 0);
    }

    /// Off in unit tests: every ask is made by the asker, and nothing is counted.
    #[test]
    fn off_the_asker_makes_its_own() {
        assert_eq!(lane_of(Kind::Card, SMALL), None);
        let served = COUNTS[at::SERVED].load(Ordering::Relaxed);
        assert_eq!(chunk(SCRATCH_FIRST, || None).map(|_| ()), None);
        assert_eq!(COUNTS[at::SERVED].load(Ordering::Relaxed), served);
    }
}
