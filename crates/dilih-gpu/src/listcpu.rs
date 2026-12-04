//! Less processor time in list translation (`dilih-list` threads): the
//! lookups every draw repeats, answered from what the thread found before
//! while a cheap stamp says nothing changed, and locks and reference counts
//! that the four threads took on the same cache lines (AO136's CPU sample,
//! README "List translation, less CPU").
//!
//! Every switch here is live (`crate::live`), off unless `1`; each says in
//! its reader why a draw translated half under the old value and half under
//! the new is no harm:
//!
//! - `DILIH_KEEP_LEAN`: a heap slot's hold of what it views
//!   (`descriptor::host::HostHeap::keep`) is compared before its resource is
//!   cloned, and what it lets go is retired a batch at a time.
//! - `DILIH_PLACED_CACHE`: the resource of a placed texture
//!   (`resource::texture_at`) from the thread's own table; entries of the
//!   shared map never change once made.
//! - `DILIH_VIEW_CACHE`: the view a record names (`descriptor::view_at`) from
//!   the thread's own table, while no view of that entry was forgotten.
//! - `DILIH_HOSTED_LEAN`: whether a texture has a colour twin, and which
//!   host copy a list's state is kept under, from the thread's own table
//!   while no host copy changed (`resource::made::changes`).
//! - `DILIH_FOUND_LOOSE`: windows of title memory outside buffers are
//!   remembered by the thread as buffers' copies are (`shadow::found`).

use std::sync::atomic::{AtomicU64, Ordering};

use crate::live::{Switch, one};

/// Read per slot made (each call stands alone: a slot made the old way holds
/// the same resource; a batch of retirements is pushed whole whatever the
/// switch says next).
pub(crate) static KEEP_LEAN: Switch = Switch::new("DILIH_KEEP_LEAN", one);
/// Read per placed view looked up (the thread's table is only filled while
/// on and holds what the shared map holds).
pub(crate) static PLACED_CACHE: Switch = Switch::new("DILIH_PLACED_CACHE", one);
/// Read per view looked up (the thread's table is checked against the
/// entry's forget stamp at every hit, on or off before).
pub(crate) static VIEW_CACHE: Switch = Switch::new("DILIH_VIEW_CACHE", one);
/// Read per texture asked about (a hit is checked against the count of
/// host-copy changes; off, every ask takes the lock as before).
pub(crate) static HOSTED_LEAN: Switch = Switch::new("DILIH_HOSTED_LEAN", one);
/// Read per ask of a window (a remembered window is handed out only after
/// the same checks as a remembered buffer copy).
pub(crate) static FOUND_LOOSE: Switch = Switch::new("DILIH_FOUND_LOOSE", one);

/// Counters, all threads: per switch (keep, placed, view, hosted, loose)
/// asks answered from the thread's table and asks that went the old way.
pub(crate) mod c {
    pub(crate) const KEEP_SAME: usize = 0;
    pub(crate) const KEEP_CHANGED: usize = 1;
    pub(crate) const PLACED_HIT: usize = 2;
    pub(crate) const PLACED_MISS: usize = 3;
    pub(crate) const VIEW_HIT: usize = 4;
    pub(crate) const VIEW_MISS: usize = 5;
    pub(crate) const HOSTED_HIT: usize = 6;
    pub(crate) const HOSTED_MISS: usize = 7;
    pub(crate) const LOOSE_HIT: usize = 8;
    pub(crate) const LOOSE_MISS: usize = 9;
    pub(crate) const RETIRE_BATCHES: usize = 10;
    pub(crate) const N: usize = 11;
}

static COUNTS: [AtomicU64; c::N] = [const { AtomicU64::new(0) }; c::N];

thread_local! {
    /// This thread's counts, flushed into [`COUNTS`] every 4,096.
    static LOCAL: ([std::cell::Cell<u32>; c::N], std::cell::Cell<u32>) =
        const { ([const { std::cell::Cell::new(0) }; c::N], std::cell::Cell::new(0)) };
}

/// One more of counter `i` (on this thread; summed at the line).
#[inline]
pub(crate) fn count(i: usize) {
    let _ = LOCAL.try_with(|(v, n)| {
        v[i].set(v[i].get() + 1);
        let k = n.get() + 1;
        n.set(k);
        if k >= 4096 {
            n.set(0);
            for (x, total) in v.iter().zip(&COUNTS) {
                total.fetch_add(u64::from(x.replace(0)), Ordering::Relaxed);
            }
        }
    });
}

/// For the frame lines: hit rates of the switches that are on.
pub(crate) fn line(frames: f64) {
    let on = [KEEP_LEAN.on(), PLACED_CACHE.on(), VIEW_CACHE.on(), HOSTED_LEAN.on(), FOUND_LOOSE.on()];
    let v: [u64; c::N] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    if !on.iter().any(|&o| o) {
        return;
    }
    let f = frames.max(1.0);
    let pair = |hit: usize, miss: usize| {
        let (h, m) = (v[hit] as f64 / f, v[miss] as f64 / f);
        format!("{h:.0} / {m:.0}")
    };
    tracing::info!(
        target: "dilih_gpu::host",
        "list cpu switches per frame (from the table / the old way; counted by thread, in steps of 4,096): \
         keep lean {} [slots held the same / changed: {}], retirement batches {:.0}; placed cache {} [{}]; \
         view cache {} [{}]; hosted lean {} [{}]; found loose {} [{}]",
        u8::from(on[0]),
        pair(c::KEEP_SAME, c::KEEP_CHANGED),
        v[c::RETIRE_BATCHES] as f64 / f,
        u8::from(on[1]),
        pair(c::PLACED_HIT, c::PLACED_MISS),
        u8::from(on[2]),
        pair(c::VIEW_HIT, c::VIEW_MISS),
        u8::from(on[3]),
        pair(c::HOSTED_HIT, c::HOSTED_MISS),
        u8::from(on[4]),
        pair(c::LOOSE_HIT, c::LOOSE_MISS),
    );
}
