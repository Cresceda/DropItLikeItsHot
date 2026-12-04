//! (`DILIH_FOUND_LOOSE`) Windows of title memory outside buffers, remembered
//! by the thread that found them, as [`super::FOUND`] remembers buffers'
//! copies.
//!
//! An ask outside every title buffer went, each time, through the thread's
//! memo of buffers (a miss: windows were never kept there), the buffers' lock
//! and index (to find none), then the windows' lock, tree and the window's
//! reference count (AO136: `shadow::loose` 1.9 ms a frame of the list
//! threads, beside the memo's 1.5 and the index's 1.6, much of them such
//! asks).
//!
//! An answer is kept with the counts of changes of both maps read before the
//! buffers' map was looked at ([`counts`]): while neither changed, no buffer
//! came over the range and the windows are the same, so the same window is
//! the answer. Handing it out follows [`super::found`]: the window is taken
//! (its count raised) and only then are both counts read again. Whoever lets a
//! window go takes the windows' lock to be changed (counted) and only then
//! looks whether anyone holds the window: it finds it held, or it counted
//! before the second read, and the remembered answer is not handed out. The
//! ask is noted on the window as `loose` notes it.
//!
//! `find` and `find_any` may take different windows for one range: the kind
//! of ask is part of the key.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use super::Shadow;

/// How often [`super::LOOSE`] was taken to be changed.
pub(super) static LOOSE_CHANGED: AtomicU64 = AtomicU64::new(1);

/// Answers a thread remembers.
const MOST: usize = 1024;

struct Remembered {
    address: u64,
    len: u64,
    any: bool,
    counts: (u64, u64),
    window: Weak<Shadow>,
}

thread_local! {
    static FOUND: std::cell::RefCell<Vec<Remembered>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn place(address: u64, len: u64, any: bool) -> usize {
    let h = (address ^ len.rotate_left(32) ^ u64::from(any)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (h >> 54) as usize % MOST
}

/// The counts of changes of the buffers' map and the windows'.
pub(super) fn counts() -> (u64, u64) {
    (super::BUFFERS_CHANGED.load(Ordering::SeqCst), LOOSE_CHANGED.load(Ordering::SeqCst))
}

/// The window this thread found for the ask, if neither map changed since.
pub(super) fn found(address: u64, len: u64, any: bool) -> Option<Arc<Shadow>> {
    let now = counts();
    let window = FOUND.with_borrow(|f| {
        let r = f.get(place(address, len, any))?;
        (r.address == address && r.len == len && r.any == any && r.counts == now).then(|| r.window.upgrade()).flatten()
    });
    let Some(window) = window else {
        crate::listcpu::count(crate::listcpu::c::LOOSE_MISS);
        return None;
    };
    std::sync::atomic::fence(Ordering::SeqCst);
    if counts() != now {
        crate::listcpu::count(crate::listcpu::c::LOOSE_MISS);
        return None;
    }
    crate::listcpu::count(crate::listcpu::c::LOOSE_HIT);
    let end = address.saturating_add(len.max(1));
    super::note_window_ask(&window, address, end, len <= 1);
    Some(window)
}

/// Remembers `window`, the answer to the ask found while the maps' counts
/// were `counts` ([`counts`], read before the buffers' map was looked at).
pub(super) fn remember(address: u64, len: u64, any: bool, counts: (u64, u64), window: &Arc<Shadow>) {
    FOUND.with_borrow_mut(|f| {
        if f.is_empty() {
            f.resize_with(MOST, || Remembered { address: 0, len: 0, any: false, counts: (0, 0), window: Weak::new() });
        }
        f[place(address, len, any)] = Remembered { address, len, any, counts, window: Arc::downgrade(window) };
    });
}
