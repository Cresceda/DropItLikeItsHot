//! `DILIH_PLACED_FILLS=1` (off by default; with `DILIH_CARD_STEPS`): a fill of a constant buffer
//! behind a copy at its place in a list (`DILIH_COPIES_IN_PLACE`, [`super::place`]) that reads
//! only bytes that copy writes is shown them directly in the copy's destination host copy on the
//! card: its own descriptor slot is pointed there. The list reads the slot behind the copy and its
//! barrier (`place::wait_for_all`), so it finds what the copy put there.
//!
//! Without it, while flights in the air may write the copy's source or destination, such a fill
//! held the whole submission until they had landed (`blocked_by`, `place::Waits::ForReaders`), or
//! the plan of the steps on the card refused for it (`BEHIND_PLACED`). `DILIH_FILL_FROM_PLACED`
//! covers the case where the copy takes its source on the CPU; this one also covers a copy out of
//! a host copy shaders write, and adds no copy of its own. Taking such fills makes the plan keep
//! to the order (as `DILIH_PLACED_ORDER=1`), and a submission whose other steps stand in the way
//! is cut behind the copy's list (`card_steps::cut_for`).
//!
//! Left to the old wait: a fill into a buffer (not a slot of its own), one that reads more than
//! the copy wrote, one whose bytes something behind the copy reads on the CPU, one behind a copy
//! that takes a source on the CPU flights may write (`place::Waits::Yes`), and one whose place is
//! not where a constant buffer view may start (256 bytes) or whose view would pass the buffer.
//!
//! Ported from OP-lite's `VICTORY_PLACED_FILLS` (`crates/victory-gpu/src/host/card_steps.rs`,
//! `served_fills`, `show_placed`). There, RTX 3060 12 GB, 1440p: refusals of the steps on the card
//! 0.8-1.0 -> 0.00 a frame, waiting for flights 72 -> 0.1 ms, median frame 192.6 -> 100.8 ms.

use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use super::card_steps::{Does, FillTo, fill_to, meet, reads_writes};
use super::{HostList, Step, place};
use crate::shadow::Shadow;

/// Whether fills behind a copy at its place are shown its bytes on the card. Read once.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("DILIH_PLACED_FILLS"))
}

/// The fills of `does` that are `taken` and read only bytes that the last copy at its place ahead
/// of them writes, as `(fill, copy)`, in `served`. Not by a copy whose bytes something behind it
/// that stays on the CPU reads (including another copy at its place that may take its source on
/// the CPU): that reads title memory, where the copy's bytes are only once the flights have landed.
pub(super) fn served(does: &[Does], taken: &[bool], served: &mut Vec<(usize, usize)>) {
    // Each copy at its place: where it stands, what it writes, and whether it can serve. (One or
    // two a submission, against thousands of fills.)
    let placed: Vec<(usize, (usize, usize), bool)> = does
        .iter()
        .enumerate()
        .filter_map(|(p, d)| match *d {
            Does::Placed { dst, len, .. } => Some((p, (dst, dst + len))),
            _ => None,
        })
        .map(|(p, to)| {
            let read_on_cpu = does.iter().enumerate().skip(p + 1).any(|(i, d)| {
                !taken[i]
                    && match *d {
                        Does::Read { from, to: end, .. } => meet((from, end), to),
                        Does::Placed { src, len: n, .. } => meet((src, src + n), to),
                        _ => reads_writes(d).is_some_and(|(r, _)| meet(r, to)),
                    }
            });
            (p, to, !read_on_cpu)
        })
        .collect();
    if !placed.iter().any(|&(.., can)| can) {
        return;
    }
    for (i, d) in does.iter().enumerate() {
        let Does::Fill { src, len, slot: true, .. } = *d else {
            continue;
        };
        let reads = (src, src + len);
        if !taken[i] || len == 0 {
            continue;
        }
        // The last copy at its place ahead of it that writes any of its bytes; one that cannot
        // serve leaves it where it was.
        let last = placed.iter().rev().find(|&&(p, to, _)| p < i && meet(to, reads));
        if let Some(&(p, to, true)) = last
            && to.0 <= reads.0
            && reads.1 <= to.1
        {
            served.push((i, p));
        }
    }
}

/// A fill's slot made to show a copy at its place's bytes: the slot (title heap, slot), the host
/// copy the copy writes, and the card address and bytes of the fill's part of it.
pub(super) struct Shown {
    slot: (usize, u32),
    shadow: Arc<Shadow>,
    gpu: u64,
    len: u32,
}

/// Since the last frame-rate line: fills shown a copy at its place's bytes.
static SERVED: AtomicU64 = AtomicU64::new(0);

/// Where each fill of `served` (fill, copy at its place, by place in `does` and `steps`) is shown
/// its bytes. Refused unless every one can be (see the file).
pub(super) fn show(
    written: &[(usize, usize)],
    runs: &[&HostList],
    does: &[Does],
    steps: &[(usize, usize)],
    served: &[(usize, usize)],
) -> Result<Vec<Shown>, &'static str> {
    // A constant buffer view starts at a multiple of 256 bytes and covers a multiple of 256
    // bytes, 64 KiB at most (`descriptor/host.rs` `constant_bytes`).
    const ALIGN: u64 = 256;
    let mut shown = Vec::with_capacity(served.len());
    for &(i, p) in served {
        let Does::Fill { src, len, .. } = does[i] else {
            continue;
        };
        let slot = match fill_to(runs, steps[i]) {
            Some(FillTo::Slot(heap, index)) => Some((heap, index)),
            _ => None,
        };
        let placed = runs.iter().find(|l| std::ptr::from_ref::<HostList>(l) as usize == steps[p].0).and_then(|list| {
            match list.deferred().copies.get(steps[p].1) {
                Some(Step::Placed(placed)) => Some((placed.shadow.clone(), matches!(placed.waits(written), place::Waits::Yes))),
                _ => None,
            }
        });
        let view = (len as u64).min(64 << 10).next_multiple_of(ALIGN);
        match (slot, placed) {
            (Some(slot), Some((shadow, false)))
                if !shadow.in_place()
                    && !shadow.tiled()
                    && shadow.gpu(src as u64).is_multiple_of(ALIGN)
                    && shadow.offset(src as u64) + view <= shadow.width() =>
            {
                let gpu = shadow.gpu(src as u64);
                shown.push(Shown { slot, shadow, gpu, len: len as u32 });
            }
            _ => return Err("a fill behind a copy at its place cannot be shown that copy's bytes (DILIH_PLACED_FILLS)"),
        }
    }
    Ok(shown)
}

/// Points each slot of `shown` at its bytes in the copy's host copy.
pub(super) fn write(shown: Vec<Shown>) {
    SERVED.fetch_add(shown.len() as u64, Ordering::Relaxed);
    for s in shown {
        // (A heap that is gone: nothing can read the slot.)
        crate::descriptor::constant_slot(s.slot.0, s.slot.1, &s.shadow.buffer, s.gpu, s.len);
    }
}

/// For the frame-rate line (with `DILIH_CARD_STEPS`).
pub(super) fn line(frames: f64) {
    if !on() {
        return;
    }
    let served = SERVED.swap(0, Ordering::Relaxed) as f64 / frames.max(1.0);
    tracing::info!("fills behind a copy at its place shown that copy's bytes on the card, per frame (DILIH_PLACED_FILLS=1): {served:.2}");
}
