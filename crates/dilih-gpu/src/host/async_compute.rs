//! `DILIH_ASYNC_COMPUTE=verify` (startup; off): what a second card queue for the title's compute
//! queue would have to do and could win, measured on the one card queue we run today. Nothing
//! the card runs changes; every 5 s a line `async compute (DILIH_ASYNC_COMPUTE)`.
//!
//! Every submission of the title's queues goes to our one direct queue in the order of our line
//! (`crate::queue::behind`), so the title's graphics and compute work never run at once on the
//! card. Before that is changed it has to be known how much card time sits in the title's
//! compute-queue submissions and how much of it had graphics work beside it, and what stands in
//! the way of sending those submissions to a compute queue:
//!
//! - waits: a fence wait of one queue for a signal of the other, and a wait for a memory value,
//!   met on the card but not landed yet (`DILIH_WAIT_SENT`, a flight's bottom-of-pipe write)
//!   becomes a wait of one card queue for the other's fence; met when landed it costs nothing;
//! - lists of ours: a submission's preludes (refreshes, texture transitions), the steps done on
//!   the card (`DILIH_CARD_STEPS`) and the compare of card copies are direct lists, which a
//!   compute queue cannot run: each is a hand-over between the two card queues;
//! - states: a compute list may not name a graphics-only state (render target, depth, pixel
//!   shader resource, resolve, index buffer); its texture states as the list leaves and finds
//!   them are looked at.
//!
//! The card time comes from `DILIH_PSO_PROF=1` (each list from its first run to its close); the
//! overlap estimate is an upper bound: the card time of compute-queue submissions that had
//! graphics work on the card or free to go in the line when they went, or that graphics work came
//! to while they were on the card, at most the graphics lists' time. Shared units make the real
//! gain smaller.
//!
//! `DILIH_ASYNC_COMPUTE=1` measures the same: this build has no compute queue yet.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// `DILIH_ASYNC_COMPUTE=verify` (or `=1`, the same in this build).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let value = std::env::var("DILIH_ASYNC_COMPUTE").unwrap_or_default();
        let on = matches!(value.trim(), "1" | "verify");
        if on {
            tracing::info!(
                value = value.trim(),
                "DILIH_ASYNC_COMPUTE: measuring what a compute card queue for the title's compute queue could overlap \
                 (one card queue as before: this build has no compute queue yet); a line every 5 s, card time with DILIH_PSO_PROF=1"
            );
        }
        on
    })
}

/// Graphics-only resource states (index buffer, render target, depth write and read, pixel
/// shader resource, stream out, resolve destination and source, shading rate source): a compute
/// list may not name them.
const GRAPHICS_ONLY: u32 = 0x2 | 0x4 | 0x10 | 0x20 | 0x80 | 0x100 | 0x1000 | 0x2000 | 0x100_0000;

fn graphics_only(state: u32) -> bool {
    state & GRAPHICS_ONLY != 0
}

/// How a queue passed a wait, for [`passed`].
pub(crate) enum Pass {
    /// A fence (its address) reached the value.
    Fence(usize, u64),
    /// A memory value: whether memory held it (else flights in the air will write it).
    Value(bool),
}

/// The places of [`WAITS`] per queue side.
const FENCE_OTHER_LANDED: usize = 0;
const FENCE_OTHER_AIR: usize = 1;
const FENCE_OWN: usize = 2;
const VALUE_MEMORY: usize = 3;
const VALUE_AIR: usize = 4;

/// Which of the places a wait passed by `queue` is: `signaller` is the title queue that last
/// signalled the fence (none: its CPU), `landed` whether the fence was set when it was passed.
fn wait_place(pass: &Pass, queue: usize, signaller: Option<usize>, landed: bool) -> usize {
    match *pass {
        Pass::Fence(..) if signaller.is_some_and(|s| s != queue) => {
            if landed {
                FENCE_OTHER_LANDED
            } else {
                FENCE_OTHER_AIR
            }
        }
        Pass::Fence(..) => FENCE_OWN,
        Pass::Value(true) => VALUE_MEMORY,
        Pass::Value(false) => VALUE_AIR,
    }
}

/// By fence (its address): the title queue that signalled it last.
/// shortcut: a signal the title's CPU makes is not seen here (the queue before it keeps the
/// fence); fine for a count, look again if the CPU signals cross-queue fences.
static SIGNALLER: Mutex<Option<HashMap<usize, usize>>> = Mutex::new(None);

/// Since the last line. Per side (0 graphics, 1 compute): the [`wait_place`] counts; title
/// submissions that went; host submissions prepared.
static WAITS: [[AtomicU64; 5]; 2] = [const { [const { AtomicU64::new(0) }; 5] }; 2];
static WENT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Of the compute side: that went with graphics on the card or free to go; that graphics came to
/// while on the card; host submissions prepared, with lists of ours around the title's, with the
/// steps on the card, with a compare of card copies; lists of ours in them; title lists with a
/// graphics-only state, textures so.
static C: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const BESIDE_AT_GO: usize = 0;
const BESIDE_LATER: usize = 1;
const PREPARED: usize = 2;
const WITH_OURS: usize = 3;
const WITH_STEPS: usize = 4;
const WITH_COMPARE: usize = 5;
const OURS: usize = 6;
const STATE_LISTS: usize = 7;
const STATE_TEXTURES: usize = 8;
/// Card microseconds of title lists (`DILIH_PSO_PROF`): graphics, compute alone, compute beside.
static CARD_US: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A queue's signal of `fence` was put in the line.
pub(crate) fn signalled(fence: usize, queue: usize) {
    SIGNALLER.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(fence, queue);
}

/// `queue` (`compute`: the title's compute queue) passed a wait, not forced.
pub(crate) fn passed(queue: usize, compute: bool, pass: Pass) {
    let (signaller, landed) = match pass {
        Pass::Fence(fence, value) => (
            SIGNALLER.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&fence).copied()),
            crate::fence::completed(fence as crate::object::This) >= value,
        ),
        Pass::Value(_) => (None, true),
    };
    WAITS[usize::from(compute)][wait_place(&pass, queue, signaller, landed)].fetch_add(1, Relaxed);
}

/// The compute submissions whose title lists are tagged for the card time, by number: whether
/// graphics work was beside them.
static BESIDE: Mutex<Option<HashMap<u64, bool>>> = Mutex::new(None);
/// The number the next submission gets; per side, the last one's number and the host's number
/// of its last flight.
static NEXT: AtomicU64 = AtomicU64::new(1);
static LAST: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];

thread_local! {
    /// The side of the title submission our line's thread is sending (0: none, 1 graphics,
    /// 2 compute), for [`prepared`].
    static SENDING: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Whether the host's flight `number` is in the line and the card has not run it.
fn on_card(number: u64) -> bool {
    let Some(host) = super::host() else {
        return false;
    };
    if number == 0 {
        return false;
    }
    // SAFETY: a plain query.
    let completed = unsafe { host.fence.GetCompletedValue() };
    super::line().line.iter().any(|l| matches!(l, super::Late::Run(f) if f.number == number && f.fence > completed))
}

/// A title submission is being sent (until the guard goes): `compute`, whether it is the title's
/// compute queue's; `free_beside`, whether the other side had a submission free to go in the
/// line too; `lists`, its title lists.
pub(crate) fn going<'a>(compute: bool, free_beside: bool, lists: impl Iterator<Item = &'a super::HostList>) -> Going {
    let number = NEXT.fetch_add(1, Relaxed);
    let side = usize::from(compute);
    WENT[side].fetch_add(1, Relaxed);
    let other_on_card = on_card(LAST[1 - side][1].load(Relaxed));
    // (Let go before the lists' profile slots are taken: their reset takes it under theirs.)
    let mut held = BESIDE.lock().unwrap_or_else(|e| e.into_inner());
    let beside = held.get_or_insert_with(HashMap::new);
    if compute {
        let at_go = free_beside || other_on_card;
        C[BESIDE_AT_GO].fetch_add(u64::from(at_go), Relaxed);
        if beside.len() > 8192 {
            beside.retain(|&n, _| n + 4096 > number);
        }
        beside.insert(number, at_go);
    } else if other_on_card
        && let Some(was) = beside.get_mut(&LAST[1][0].load(Relaxed))
        && !*was
    {
        // Graphics came to the compute submission still on the card.
        *was = true;
        C[BESIDE_LATER].fetch_add(1, Relaxed);
    }
    drop(held);
    for list in lists {
        if compute {
            let states = list.states.lock().unwrap_or_else(|e| e.into_inner());
            let textures = states.values().filter(|s| graphics_only(s.0) || graphics_only(s.1)).count() as u64;
            C[STATE_LISTS].fetch_add(u64::from(textures > 0), Relaxed);
            C[STATE_TEXTURES].fetch_add(textures, Relaxed);
        }
        super::psoprof::tag(&list.prof, compute, number);
    }
    SENDING.set(1 + u8::from(compute));
    Going { side, number }
}

/// See [`going`].
pub(crate) struct Going {
    side: usize,
    number: u64,
}

impl Drop for Going {
    fn drop(&mut self) {
        SENDING.set(0);
        LAST[self.side][0].store(self.number, Relaxed);
        LAST[self.side][1].store(super::STARTED.load(Relaxed), Relaxed);
    }
}

/// `Host::submit` prepared a host submission of `lists` lists, `runs` of them title lists and
/// with `own` the steps on the card; `compare` with copies in the card's memory to compare.
pub(super) fn prepared(own: bool, compare: bool, lists: usize, runs: usize) {
    if SENDING.get() != 2 {
        return;
    }
    let ours = lists.saturating_sub(runs) + usize::from(own);
    C[PREPARED].fetch_add(1, Relaxed);
    C[WITH_OURS].fetch_add(u64::from(ours > 0), Relaxed);
    C[WITH_STEPS].fetch_add(u64::from(own), Relaxed);
    C[WITH_COMPARE].fetch_add(u64::from(compare), Relaxed);
    C[OURS].fetch_add(ours as u64, Relaxed);
}

/// (`DILIH_PSO_PROF`) A tagged title list's card time, from its first run to its close.
pub(super) fn card(compute: bool, number: u64, us: u64) {
    let place = if !compute {
        0
    } else if BESIDE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&number).copied()) == Some(true) {
        2
    } else {
        1
    };
    CARD_US[place].fetch_add(us, Relaxed);
}

/// Frames since the last line, and when it was.
static WINDOW: Mutex<(Option<Instant>, f64)> = Mutex::new((None, 0.0));

/// For the frame lines (every second, `frames` since the last call): every 5 s, the line.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let frames = {
        let mut w = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        let since = *w.0.get_or_insert_with(Instant::now);
        w.1 += frames;
        if since.elapsed() < Duration::from_secs(5) {
            return;
        }
        w.0 = Some(Instant::now());
        std::mem::take(&mut w.1).max(1.0)
    };
    let take = |a: &AtomicU64| a.swap(0, Relaxed) as f64 / frames;
    let w = WAITS.each_ref().map(|side| side.each_ref().map(take));
    let went = WENT.each_ref().map(take);
    let c = C.each_ref().map(take);
    let [graphics, alone, beside] = CARD_US.each_ref().map(|a| take(a) / 1000.0);
    let card = if super::psoprof::on() {
        format!(
            "card time of title lists: the compute queue's {:.2} ms ({beside:.2} of it with graphics beside), the graphics \
             queues' {graphics:.2} ms; overlap at most {:.2} ms a frame",
            alone + beside,
            beside.min(graphics)
        )
    } else {
        "card time: needs DILIH_PSO_PROF=1".to_owned()
    };
    tracing::info!(
        "async compute (DILIH_ASYNC_COMPUTE, measuring on one card queue), per frame: the title's compute queue sent {:.1} \
         submissions ({:.1} with graphics work on the card or free to go in our line, {:.1} more that graphics work came to while \
         on the card), its graphics queues {:.1}; waits the compute queue passed: fence waits for a graphics signal {:.1} landed \
         and {:.1} still on the card (a compute card queue waits for those on the card), {:.1} for its own queue or the CPU, \
         memory values {:.1} in memory and {:.1} met by flights on the card; the graphics queues: for a compute signal {:.1} \
         landed and {:.1} on the card, {:.1} own or CPU, memory values {:.1} and {:.1}; compute host submissions {:.1}, {:.1} of \
         them with direct lists of ours around the title's ({:.1} lists: preludes, {:.1} with the steps on the card, {:.1} with \
         a compare of card copies), each a hand-over between two card queues; {:.1} compute lists with a graphics-only texture \
         state ({:.1} textures); {card}",
        went[1],
        c[BESIDE_AT_GO],
        c[BESIDE_LATER],
        went[0],
        w[1][FENCE_OTHER_LANDED],
        w[1][FENCE_OTHER_AIR],
        w[1][FENCE_OWN],
        w[1][VALUE_MEMORY],
        w[1][VALUE_AIR],
        w[0][FENCE_OTHER_LANDED],
        w[0][FENCE_OTHER_AIR],
        w[0][FENCE_OWN],
        w[0][VALUE_MEMORY],
        w[0][VALUE_AIR],
        c[PREPARED],
        c[WITH_OURS],
        c[OURS],
        c[WITH_STEPS],
        c[WITH_COMPARE],
        c[STATE_LISTS],
        c[STATE_TEXTURES],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_legal_states_are_told_from_graphics_only_ones() {
        // Common, unordered access, non-pixel shader resource, copies, indirect arguments,
        // acceleration structures: legal on a compute list.
        for legal in [0, 0x1, 0x8, 0x40, 0x200, 0x400, 0x800, 0x40_0000] {
            assert!(!graphics_only(legal), "{legal:#x}");
        }
        // Render target, depth, pixel shader resource (alone or with non-pixel), resolve.
        for graphics in [0x4, 0x10, 0x20, 0x80, 0xc0, 0x1000, 0x2000] {
            assert!(graphics_only(graphics), "{graphics:#x}");
        }
    }

    #[test]
    fn waits_are_placed_by_who_signalled_and_whether_it_landed() {
        let fence = Pass::Fence(0x1000, 3);
        // Signalled by the other queue: landed, or still on the card.
        assert_eq!(wait_place(&fence, 1, Some(2), true), FENCE_OTHER_LANDED);
        assert_eq!(wait_place(&fence, 1, Some(2), false), FENCE_OTHER_AIR);
        // By the same queue, or by no queue (the CPU).
        assert_eq!(wait_place(&fence, 1, Some(1), false), FENCE_OWN);
        assert_eq!(wait_place(&fence, 1, None, true), FENCE_OWN);
        assert_eq!(wait_place(&Pass::Value(true), 1, None, true), VALUE_MEMORY);
        assert_eq!(wait_place(&Pass::Value(false), 1, None, true), VALUE_AIR);
    }
}
