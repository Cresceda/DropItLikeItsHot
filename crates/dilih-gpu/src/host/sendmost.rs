//! (`DILIH_SEND_MOST_MB=<MiB>`, live: read per submission; off unless given, at least 8;
//! after Darner c772fc6 `DARNER_SEND_MOST_MB`, ported there from a VIctory fork, credit
//! Darner) A submission whose sends plan more than that goes in pieces through send memory
//! of at most about that size, not one buffer of all of it.
//!
//! Why: at a world load one submission's sends took 1.2 to 3.4 GB of upload memory in one
//! buffer, made while the PC had about 0.1 GB of RAM free (Darner and VIctory runs; at 256
//! the VIctory run sent 3.4 GB in 14 pieces, waited 272 ms in all, and free RAM stayed above
//! 538 MB). In play a frame sends 46-93 MB, so a most of 256 is never reached there.
//!
//! How: the dirty ranges (`shadow::card_dirty`'s, in their order) are cut into pieces whose
//! plans fit ([`cut`]: each byte once, each copy's ranges in order, a long run cut only into
//! parts of whole 64 KiB). Each piece but the last is taken (`send::take`), recorded on a list
//! of its own, sent to the host's queue and waited for until the card has copied it out; its
//! memory goes back to the spares, where the next piece finds it. The last piece stays for
//! the submission's own list (`Host::card_record`), whose hash pass hashes every range of the
//! submission again, the earlier pieces' too, behind them on the queue (their buffers are in
//! the common state again behind each list). Not cut: with `DILIH_UPCOPY_CHECK` or
//! `DILIH_TAKE_BLOCKS=verify` (they look at the sends from the submission's list), or when a
//! piece's memory cannot be had (then the whole goes as before; what went is sent again).
//!
//! With `DILIH_SUBMIT_SPLIT` the submissions published and not sent yet are waited for first
//! (`wait_sent`), so the pieces never overtake an earlier submission's sends; the pieces' lists
//! make no hashes and leave nothing in a read state.
//!
//! The wait: this thread waits for the card to reach each piece, behind everything queued.
//! Nothing queued waits on the card for this thread (the title's waits are met on the CPU by
//! the submitting thread). A wait over 1 s is said.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::{Host, send};
use crate::shadow::Shadow;

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_SEND_MOST_MB", crate::live::number);

/// The parts a long run is cut into: whole multiples of this.
const PART: u64 = 64 << 10;
/// What a copy's pairs may take beyond its words (alignment), per copy in a piece.
const OVERHEAD: u64 = 32;

/// Since the start: submissions cut, pieces sent ahead, their bytes, microseconds waited.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

type Dirty = Vec<(Arc<Shadow>, Vec<(usize, usize)>)>;

/// The most bytes a piece may plan; `None` off.
fn budget() -> Option<u64> {
    let mb = SWITCH.get();
    (mb > 0).then(|| mb.max(8) << 20)
}

/// What `send::take` plans for `[a, b)`: pairs of words for a short run, the run else.
fn cost(a: usize, b: usize, short: &impl Fn(usize, usize) -> bool) -> u64 {
    if short(a, b - a) { ((b - a) / 4 * 8) as u64 } else { ((b - a) as u64).next_multiple_of(16) }
}

/// `dirty` in pieces whose plans fit `budget` (a piece with one run too long for any piece
/// holds it alone); concatenated, the pieces hold every range in order, long runs cut at
/// whole [`PART`]s.
fn cut<T: Clone>(dirty: &[(T, Vec<(usize, usize)>)], budget: u64, short: impl Fn(usize, usize) -> bool) -> Vec<Vec<(T, Vec<(usize, usize)>)>> {
    let mut pieces = Vec::new();
    let mut cur: Vec<(T, Vec<(usize, usize)>)> = Vec::new();
    let mut used = 0u64;
    for (copy, ranges) in dirty {
        let mut mine: Vec<(usize, usize)> = Vec::new();
        let mut next = ranges.iter().copied();
        let mut pending = None;
        while let Some((a, b)) = pending.take().or_else(|| next.next()) {
            let room = budget.saturating_sub(used + OVERHEAD);
            let c = cost(a, b, &short);
            if c <= room || (mine.is_empty() && cur.is_empty()) && (short(a, b - a) || ((b - a) as u64) < 2 * PART) {
                mine.push((a, b));
                used += c;
                continue;
            }
            // A long run: as much as fits, in whole parts (at least one when the piece is empty).
            let part = if mine.is_empty() && cur.is_empty() { (room / PART * PART).max(PART) } else { room / PART * PART };
            if !short(a, b - a) && part >= PART && ((b - a) as u64) > part {
                let at = a + part as usize;
                mine.push((a, at));
                pending = Some((at, b));
            } else {
                pending = Some((a, b));
            }
            if !mine.is_empty() {
                cur.push((copy.clone(), std::mem::take(&mut mine)));
            }
            if !cur.is_empty() {
                pieces.push(std::mem::take(&mut cur));
            }
            used = 0;
        }
        if !mine.is_empty() {
            cur.push((copy.clone(), mine));
            used += OVERHEAD;
        }
    }
    if !cur.is_empty() {
        pieces.push(cur);
    }
    pieces
}

/// The list, allocator and fence the pieces go by.
struct Ahead {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    value: u64,
}

// SAFETY: free-threaded D3D12 objects, used under [`AHEAD`]'s lock.
unsafe impl Send for Ahead {}

static AHEAD: Mutex<Option<Option<Ahead>>> = Mutex::new(None);

fn make_ahead(host: &Host) -> Option<Ahead> {
    // SAFETY: plain object creation.
    unsafe {
        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
        let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).ok()?;
        list.Close().ok()?;
        let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
        Some(Ahead { allocator, list, fence, value: 0 })
    }
}

/// `send::take` of `dirty`, in pieces past the most: what is taken for the submission's own
/// list, and the ranges it was taken for when that is not all of `dirty` (the last piece).
pub(super) fn take(host: &Host, dirty: &Dirty) -> (Option<send::Own>, Option<Dirty>) {
    let whole = || (send::take(host, dirty), None);
    let Some(budget) = budget() else { return whole() };
    if super::upcheck::on() || crate::shadow::blocks::verify() {
        return whole();
    }
    let total: u64 = dirty.iter().map(|(_, r)| r.iter().map(|&(a, b)| cost(a, b, &send::short)).sum::<u64>() + OVERHEAD).sum();
    if total <= budget {
        return whole();
    }
    let mut pieces = cut(dirty, budget, send::short);
    let Some(last) = pieces.pop().filter(|_| !pieces.is_empty()) else { return whole() };
    // (`DILIH_SUBMIT_SPLIT`) Submissions published and not sent yet go to the queue first: the
    // pieces must not overtake their sends. (The caller holds the submission lock.)
    super::wait_sent();
    let mut guard = AHEAD.lock().unwrap_or_else(|e| e.into_inner());
    let Some(ahead) = guard.get_or_insert_with(|| make_ahead(host)).as_mut() else { return whole() };
    let mut waited = std::time::Duration::ZERO;
    let mut bytes = 0u64;
    for piece in &pieces {
        let Some(own) = send::take(host, piece) else { return whole() };
        // SAFETY: our list, whose last run finished (each is waited for); the memory holds
        // this piece, the copies are live and the ranges inside them.
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                ahead.allocator.Reset()?;
                ahead.list.Reset(&ahead.allocator, None)?;
                own.record(host, &ahead.list, piece, |_| false, |_| false);
                ahead.list.Close()?;
                host.queue.ExecuteCommandLists(&[Some(ahead.list.cast()?)]);
                ahead.value += 1;
                host.queue.Signal(&ahead.fence, ahead.value)?;
                let at = std::time::Instant::now();
                // (No event: returns once the card is there.)
                ahead.fence.SetEventOnCompletion(ahead.value, HANDLE::default())?;
                waited += at.elapsed();
                Ok(())
            })()
        };
        if let Err(e) = sent {
            super::fail(format_args!("a piece of a submission's sends could not go to the card ({e}) (DILIH_SEND_MOST_MB)"));
        }
        bytes += piece.iter().map(|(_, r)| r.iter().map(|&(a, b)| (b - a) as u64).sum::<u64>()).sum::<u64>();
        // The card is done with it: the next piece takes it.
        send::give_back(own.memory());
    }
    drop(guard);
    if waited.as_millis() > 1000 {
        tracing::warn!(ms = waited.as_millis() as u64, pieces = pieces.len(), "DILIH_SEND_MOST_MB: a long wait for the card to take a submission's sends");
    }
    for (count, n) in COUNTS.iter().zip([1, pieces.len() as u64, bytes, waited.as_micros() as u64]) {
        count.fetch_add(n, Relaxed);
    }
    let [cuts, n, b, us] = [0, 1, 2, 3].map(|i| COUNTS[i].load(Relaxed));
    tracing::info!(
        "submission sends in pieces (DILIH_SEND_MOST_MB={}), since the start: {cuts} submissions cut, {n} pieces sent ahead, \
         {} MB, {} ms waited for the card",
        SWITCH.get(),
        b >> 20,
        us / 1000
    );
    let own = send::take(host, &last);
    (own, Some(last))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short(a: usize, n: usize) -> bool {
        n <= 64 && a.is_multiple_of(4) && n.is_multiple_of(4)
    }

    /// The pieces hold every byte once, in order, each within the budget but for a lone run.
    #[test]
    fn the_cut_keeps_bytes_order_and_budget() {
        const K: usize = 1 << 10;
        let dirty: Vec<(u32, Vec<(usize, usize)>)> = vec![
            (1, vec![(0, 16), (64, 128), (4 * K, 600 * K)]),
            (2, vec![(0, 8)]),
            (3, vec![(0, 3000 * K), (4000 * K, 4000 * K + 40)]),
        ];
        let budget = 1 << 20;
        let pieces = cut(&dirty, budget, short);
        assert!(pieces.len() > 3, "{}", pieces.len());
        // Concatenated and joined where a run was cut, the ranges are `dirty`'s.
        let mut flat: Vec<(u32, usize, usize)> = Vec::new();
        for piece in &pieces {
            let planned: u64 = piece.iter().map(|(_, r)| r.iter().map(|&(a, b)| cost(a, b, &short)).sum::<u64>() + OVERHEAD).sum();
            assert!(planned <= budget + OVERHEAD, "planned {planned}");
            for (copy, ranges) in piece {
                for &(a, b) in ranges {
                    match flat.last_mut() {
                        Some(last) if last.0 == *copy && last.2 == a && !short(a, b - a) && ((a - last.1) as u64).is_multiple_of(PART) && (a as u64 - last.1 as u64) >= PART => last.2 = b,
                        _ => flat.push((*copy, a, b)),
                    }
                }
            }
        }
        let want: Vec<(u32, usize, usize)> = dirty.iter().flat_map(|(c, r)| r.iter().map(move |&(a, b)| (*c, a, b))).collect();
        assert_eq!(flat, want);
        // Under the budget: one piece, as it was.
        assert_eq!(cut(&dirty, 1 << 30, short).len(), 1);
    }
}
