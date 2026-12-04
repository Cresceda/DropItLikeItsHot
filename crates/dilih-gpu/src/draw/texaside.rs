//! The texture pass over the heap's views on a thread beside the lists
//! (`DILIH_HEAP_TEXTURES_ASIDE=1`, `crate::host::aside::textures_switch`):
//! the pieces that thread runs, the slots handed back to the lists, and the
//! line that says where the pass's time went. After foxhound bcd8272 and
//! 250e1b7 (rewritten).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::State;
use crate::host::HostList;

/// Since the last frame line: nanoseconds of the texture pass on its thread
/// beside the lists, on the lists' threads (whole passes: switched off, early
/// ones before the thread was asked, a decoration bake's), and of that on the
/// lists' threads the slots handed back.
pub(crate) static PASS_NS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Since the last frame line: slots the pass beside the lists gave the
/// uploads ahead; handed back to the lists; served by a list in a later frame
/// than they were handed back in (late); found served or written again before
/// a list got to them.
pub(crate) static SLOTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Milliseconds of handed-back slots one list takes on; four times that for
/// all the lists of a frame.
pub(super) const HANDED_MS: u64 = 2;
/// A piece of the pass beside the lists: it holds the pass that long, and a
/// bake that runs the pass itself waits at most about that.
const PIECE: Duration = Duration::from_millis(32);
/// Handed-back slots one list takes at most.
pub(super) const HANDED_TAKE: usize = 256;

/// What [`State::texture_pass`] is to do.
#[derive(Clone, Copy, Debug)]
pub(super) enum How {
    /// The whole pass, its uploads recorded into the list.
    Whole,
    /// A piece of it on the thread beside the lists, with no list: until
    /// `until`, within the pass's time counted from `began`; the queue's own
    /// steps at the `first` piece.
    Aside { first: bool, began: Instant, until: Instant },
    /// The slots handed back to the lists until `until`, their uploads
    /// recorded into the list.
    Handed { until: Instant },
}

/// How [`State::texture_pass`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum End {
    /// All it was given was looked at.
    Done,
    /// Its bytes or time were spent, or what it needs is refused now.
    Budget,
    /// Its piece's time was over, or a list wants the pass.
    Piece,
}

/// Whether the texture pass runs beside the lists: the switch, with the
/// uploads ahead and the slots shown after their upload, which show what it
/// makes without a list of the title's.
pub(crate) fn textures_aside() -> bool {
    if !crate::host::aside::textures_switch() {
        return false;
    }
    let can = crate::texture::ahead::on() && crate::descriptor::host::show_after();
    static TOLD: std::sync::Once = std::sync::Once::new();
    TOLD.call_once(|| {
        if can {
            tracing::info!("textures picked by index are made and uploaded by a thread beside the lists (DILIH_HEAP_TEXTURES_ASIDE=1)");
        } else {
            tracing::warn!(
                "DILIH_HEAP_TEXTURES_ASIDE=1 does nothing without DILIH_UPLOAD_AHEAD=1 and DILIH_SHOW_AFTER=1: the lists' threads make the textures"
            );
        }
    });
    can
}

/// With the switch: this list takes on some of the slots handed back (at
/// most `ms`), and the thread beside the lists is asked for the pass; true,
/// the list goes on without it. False: the list runs the pass itself.
pub(super) fn beside(list: &HostList, heap: &crate::descriptor::Heap, host: &crate::descriptor::host::HostHeap, ms: u64) -> bool {
    if !textures_aside() {
        return false;
    }
    handed(list, heap, host, ms);
    crate::host::aside::texture_pass(std::ptr::from_ref(heap) as usize)
}

/// The pass over the view heap at `at` on the thread beside the lists
/// (`crate::host::aside::texture_pass`): piece by piece, each with the pass
/// held, until its bytes or time are spent or all that was due is looked
/// at. A list that runs the pass itself has it between pieces.
pub(crate) fn aside_texture_pass(at: usize) {
    use crate::host::aside::{TEXTURE_PASS, TEXTURE_PASS_WANTED};
    let began = Instant::now();
    let mut first = true;
    loop {
        // (Bounded: two seconds of bakes that run the pass themselves.)
        for _ in 0..2000 {
            if TEXTURE_PASS_WANTED.load(Ordering::SeqCst) == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let end = {
            let _held = TEXTURE_PASS.lock().unwrap_or_else(|e| e.into_inner());
            let started = Instant::now();
            let how = How::Aside { first, began, until: started + PIECE };
            let end = crate::descriptor::with_heap(at, |heap| {
                heap.host().map(|host| State::texture_pass(None, heap, host, None, how).1)
            })
            .flatten();
            PASS_NS[0].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
            end
        };
        first = false;
        if end != Some(End::Piece) {
            break;
        }
    }
}

/// Some of the slots handed back to the lists, their uploads recorded into
/// `list`: for at most `ms`, and four times [`HANDED_MS`] for all the lists
/// of a frame. Without the pass's lock (foxhound took it if free): the thread
/// holds it nearly all the time through a backlog, which left the slots
/// handed back waiting until the backlog was gone. The two never take the
/// same slot: the thread leaves those here alone ([`Handed::holds`]), and the
/// queue's write numbers settle a slot written again meanwhile, as between
/// the lists' own passes. (A bake waits for the thread's piece, not this.)
///
/// [`Handed::holds`]: crate::host::aside::Handed::holds
fn handed(list: &HostList, heap: &crate::descriptor::Heap, host: &crate::descriptor::host::HostHeap, ms: u64) {
    if ms == 0 || host.handed.lock().unwrap_or_else(|e| e.into_inner()).len() == 0 {
        return;
    }
    static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
    static SPENT_US: AtomicU64 = AtomicU64::new(0);
    let frame = crate::frame::current();
    if FRAME.swap(frame, Ordering::Relaxed) != frame {
        SPENT_US.store(0, Ordering::Relaxed);
    }
    let left = (4 * HANDED_MS * 1000).saturating_sub(SPENT_US.load(Ordering::Relaxed));
    if left == 0 {
        return;
    }
    let began = Instant::now();
    let _stage = crate::timeline::span("the heap pass: textures handed back");
    let until = began + Duration::from_micros(left.min(ms * 1000));
    State::texture_pass(Some(list), heap, host, None, How::Handed { until });
    let took = began.elapsed();
    SPENT_US.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
    PASS_NS[2].fetch_add(took.as_nanos() as u64, Ordering::Relaxed);
}

/// The frame line's companion: where the texture pass ran, per frame, and
/// what went aside (nothing when the pass did not run).
pub(crate) fn line(frames: f64) {
    let ms = PASS_NS.each_ref().map(|n| n.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames);
    let [ahead, handed, late, gone] = SLOTS.each_ref().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames);
    if ms.iter().sum::<f64>() == 0.0 {
        return;
    }
    tracing::info!(
        "the texture pass per frame (DILIH_HEAP_TEXTURES_ASIDE={}): {:.1} ms on its thread beside the lists, {:.1} ms on the lists' threads \
         ({:.1} of them the slots handed back); {ahead:.1} slots given to the uploads ahead, {handed:.1} handed back to the lists, \
         {late:.1} served by a list a frame or more late, {gone:.1} served or written again before a list got to them ({} waiting)",
        if textures_aside() { "on" } else { "off" },
        ms[0],
        ms[1] + ms[2],
        ms[2],
        crate::descriptor::with_view_heap(|h| h.handed.lock().unwrap_or_else(|e| e.into_inner()).len()).unwrap_or(0),
    );
}
