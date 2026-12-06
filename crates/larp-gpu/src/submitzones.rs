//! The submit path's zones in the profiler (builds that are its client,
//! `larp_tracy::ON`; nothing otherwise): the title's queue calls and
//! present, the frame event wait, the layer's places around a submission
//! ([`enter`]), the stages of a submission one after another inside it
//! ([`submission`], [`to`]), and the waits and host calls inside those
//! ([`within`], [`host`]).
//!
//! A place entered is a zone until its guard goes; a stage is a zone from
//! its [`to`] until the next one or the end of the place it is in. A place
//! entered inside a stage is a zone inside the stage's, its own stages end
//! with it, and the stage goes on after it: zones end in the order they
//! began.
//! A reader of the trace finds the frames by "the title's present".

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use larp_tracy::Zone;

/// A place or stage that has a zone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Place {
    // `Host::submit`, stage by stage.
    /// Waiting for the submission lock.
    Lock,
    /// `plan_card_order`.
    Plan,
    /// `late_blocked` and the settle or wait it asks for.
    Blocked,
    /// The sweep, with the settle made for it.
    Sweep,
    /// `make_waiting`, `shadow::preparing`.
    Begin,
    /// The one write-watch asking, its rechecks and the settles they ask for.
    AskOnce,
    /// `run_deferred` of each list (with its planned fills' wait).
    Steps,
    /// `prelude` of each list.
    Preludes,
    /// `Batch::flush`.
    Flush,
    /// `ask_once_end`, `take_snapshots`, the settle for card results.
    Snapshots,
    PiecesSend,
    TextureSend,
    SmallSend,
    CardBefore,
    /// The host's `ExecuteCommandLists` of the lists, its `Signal`, the
    /// card clock's signal.
    Execute,
    /// After the send: the ranges the flight declares, until the return.
    After,
    /// A submission that is waited for: from its execute to the return.
    Sync,
    // Outside `Host::submit`.
    /// The title's `ExecuteCommandLists`, outside what is below.
    Queue,
    /// `execute_late` around its submission: joining the line of flights.
    Join,
    /// `execute_late` after the join: the settle or wait it asks for
    /// (fewer than 256 lists in the air; bottom-of-pipe writes).
    Most,
    /// `land`: landed flights' lists reset and kept.
    Land,
    /// `queue::release_held`, outside the submissions it makes.
    Release,
    /// The title's present, outside the above.
    Present,
    /// The title's queue `Signal`.
    Signal,
    /// The title's queue `Wait`.
    Wait,
    /// The frame event wait (`frame::wait`, sleeping to the tick).
    FrameWait,
    // Parts of `TextureSend` and `SmallSend` (with `LARP_SUBMIT_TIMES`).
    /// `mips_send`.
    TexMips,
    /// `texture_drain`.
    TexDrain,
    /// The due handles' mirrors.
    TexDue,
    /// The lingered slots.
    TexLinger,
    /// `small_and_heap_send`: taking the pieces, owned sends and heap copies.
    SmallTake,
    /// `small_and_heap_send`: `sparse::send` and the copies behind tiles.
    SmallTiles,
    /// `small_and_heap_send`: `copy_send_refs`.
    SmallCopies,
    /// `small_and_heap_send`: the heap's copies made apart (`LARP_COPY_SCATTER`).
    SmallPaint,
    /// `small_and_heap_send`: `scatter_send` (`LARP_COPY_SCATTER`).
    SmallScatter,
    /// `small_and_heap_send`: retiring, the readback objects' list.
    SmallRest,
}

/// A wait or host call inside a place ([`within`]).
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Waiting for flights to land, or for the card.
    Landings,
    /// Waiting for the submission lock outside a submission.
    Lock,
    /// A host call of the layer's own: list resets and closes,
    /// `ExecuteCommandLists`, `UpdateTileMappings`, signals.
    Host,
}

thread_local! {
    /// The zone of the stage this thread is in.
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
    /// With [`timed`]: the place or stage this thread is in and since when.
    static CLOCK: std::cell::Cell<(Option<Place>, Option<std::time::Instant>)> = const { std::cell::Cell::new((None, None)) };
}

/// How many [`Place`]s there are.
const PLACES: usize = Place::SmallRest as usize + 1;

/// Since the last [`times_line`]: microseconds in each place or stage,
/// threads added up, the time in a place inside another going to the inner.
static US: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];

/// `LARP_SUBMIT_TIMES=1`: the submit path's time by place and stage, a line
/// with each frame line ([`times_line`]); without the profiler.
pub(crate) fn timed() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_SUBMIT_TIMES").is_ok_and(|v| !v.is_empty() && v != "0"))
}

/// The time since this thread's last mark goes to the place it was in; it
/// is in `next` from now.
fn mark(next: Option<Place>) {
    let now = std::time::Instant::now();
    let (was, since) = CLOCK.get();
    if let (Some(place), Some(since)) = (was, since) {
        US[place as usize].fetch_add((now - since).as_micros() as u64, Relaxed);
    }
    CLOCK.set((next, Some(now)));
}

/// Since the last [`times_line`], title submissions sent ahead by their
/// host lists (up to 4, 16, 64, more): how many, and their microseconds in
/// `execute_late`; then the longest one's microseconds and its lists.
static SIZES: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

/// With [`timed`]: a title submission of `lists` host lists took `us` in
/// `execute_late`.
pub(crate) fn sized(lists: usize, us: u64) {
    let bucket = match lists {
        0..=4 => 0,
        5..=16 => 1,
        17..=64 => 2,
        _ => 3,
    };
    SIZES[2 * bucket].fetch_add(1, Relaxed);
    SIZES[2 * bucket + 1].fetch_add(us, Relaxed);
    if SIZES[8].fetch_max(us, Relaxed) < us {
        SIZES[9].store(lists as u64, Relaxed);
    }
}

/// The line of [`US`] over `frames` frames (with [`timed`]): ms a frame by
/// place, the heaviest first.
pub(crate) fn times_line(frames: f64) {
    if !timed() {
        return;
    }
    let mut by: Vec<(f64, Place)> = ALL.iter().map(|&p| (US[p as usize].swap(0, Relaxed) as f64 / 1e3 / frames, p)).collect();
    by.sort_by(|a, b| b.0.total_cmp(&a.0));
    let text: Vec<String> = by.iter().filter(|b| b.0 >= 0.005).map(|(ms, p)| format!("{p:?} {ms:.2}")).collect();
    tracing::info!(
        "submit path by place (LARP_SUBMIT_TIMES), ms a frame over {frames:.0} frames, threads added up (Land is the lander's, FrameWait the title's sleep): {}",
        text.join(", ")
    );
    let z: Vec<f64> = SIZES.iter().map(|s| s.swap(0, Relaxed) as f64).collect();
    tracing::info!(
        "title submissions sent ahead by host lists (LARP_SUBMIT_TIMES), a frame: up to 4 lists {:.1} ({:.2} ms), 5-16 {:.1} ({:.2} ms), 17-64 {:.1} ({:.2} ms), more {:.1} ({:.2} ms); the longest {:.2} ms with {} lists",
        z[0] / frames,
        z[1] / 1e3 / frames,
        z[2] / frames,
        z[3] / 1e3 / frames,
        z[4] / frames,
        z[5] / 1e3 / frames,
        z[6] / frames,
        z[7] / 1e3 / frames,
        z[8] / 1e3,
        z[9],
    );
}

/// Every [`Place`], for [`times_line`].
const ALL: [Place; PLACES] = [
    Place::Lock,
    Place::Plan,
    Place::Blocked,
    Place::Sweep,
    Place::Begin,
    Place::AskOnce,
    Place::Steps,
    Place::Preludes,
    Place::Flush,
    Place::Snapshots,
    Place::PiecesSend,
    Place::TextureSend,
    Place::SmallSend,
    Place::CardBefore,
    Place::Execute,
    Place::After,
    Place::Sync,
    Place::Queue,
    Place::Join,
    Place::Most,
    Place::Land,
    Place::Release,
    Place::Present,
    Place::Signal,
    Place::Wait,
    Place::FrameWait,
    Place::TexMips,
    Place::TexDrain,
    Place::TexDue,
    Place::TexLinger,
    Place::SmallTake,
    Place::SmallTiles,
    Place::SmallCopies,
    Place::SmallPaint,
    Place::SmallScatter,
    Place::SmallRest,
];

fn of(place: Place) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::TextureSend => at!("submit: texture_send"),
        Place::SmallSend => at!("submit: small_send"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::Most => at!("execute_late: the wait under 256 lists"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
        Place::TexMips => at!("texture_send: mips"),
        Place::TexDrain => at!("texture_send: drain"),
        Place::TexDue => at!("texture_send: due mirrors"),
        Place::TexLinger => at!("texture_send: lingered"),
        Place::SmallTake => at!("small_and_heap_send: take"),
        Place::SmallTiles => at!("small_and_heap_send: tiles"),
        Place::SmallCopies => at!("small_and_heap_send: copies"),
        Place::SmallPaint => at!("small_and_heap_send: paint"),
        Place::SmallScatter => at!("small_and_heap_send: scatter"),
        Place::SmallRest => at!("small_and_heap_send: rest"),
    })
}

/// A place's zone and the stage it interrupts, until the guard goes.
#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
    /// With [`timed`]: the place this one interrupted, `Some` either way.
    was: Option<Option<Place>>,
}

/// In `place` until the guard goes.
pub(crate) fn enter(place: Place) -> Opened {
    let was = timed().then(|| {
        let was = CLOCK.get().0;
        mark(Some(place));
        was
    });
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, was };
    }
    let zone = of(place);
    let outer = STAGE.with(|s| s.take());
    Opened { zone: Some(zone), outer, was }
}

/// `Host::submit` until the guard goes: its first stage is the lock.
pub(crate) fn submission() -> Opened {
    let was = timed().then(|| {
        let was = CLOCK.get().0;
        mark(Some(Place::Lock));
        was
    });
    if !larp_tracy::ON {
        return Opened { zone: None, outer: None, was };
    }
    let zone = larp_tracy::zone!("submission");
    let outer = STAGE.with(|s| s.replace(Some(of(Place::Lock))));
    Opened { zone: Some(zone), outer, was }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if let Some(was) = self.was {
            mark(was);
        }
        if !larp_tracy::ON {
            return;
        }
        // Its last stage, then itself, then the stage it interrupted
        // goes on: zones end in the order they began.
        drop(STAGE.with(|s| s.take()));
        drop(self.zone.take());
        let outer = self.outer.take();
        STAGE.with(|s| *s.borrow_mut() = outer);
    }
}

/// The next stage of a submission (or the next part of a place).
pub(crate) fn to(place: Place) {
    if timed() {
        mark(Some(place));
    }
    if !larp_tracy::ON {
        return;
    }
    drop(STAGE.with(|s| s.take()));
    let next = of(place);
    STAGE.with(|s| *s.borrow_mut() = Some(next));
}

/// A wait or host call, a zone until it goes.
pub(crate) fn within(kind: Kind) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match kind {
        Kind::Landings => at!("wait: landings or the card"),
        Kind::Lock => at!("wait: the submission lock"),
        Kind::Host => at!("host call"),
    })
}

/// `f`, a host call of the layer's own ([`Kind::Host`]).
pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    f()
}
