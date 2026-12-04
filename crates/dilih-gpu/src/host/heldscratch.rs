//! (`DILIH_SCRATCH_HELD_KEEP=1`, live; off by default) Scratch chunks given back past the
//! spare cap that something else still holds stay in the spare pool for the next list.
//!
//! A list's scratch chunks come back when it is reset; past the spare cap (128 MB on a PC of
//! 32 GB) they were dropped. But a descriptor slot that shows a constant buffer in a chunk
//! holds the chunk's buffer (`HostHeap::keep_ref`) until the slot shows something else, and
//! what a slot lets go waits out the bury lag: the dropped chunk's memory stays, in no pool,
//! while the next list makes a new chunk. Run AO219: the book's "list scratch" (the video
//! memory line's makers) 300-600 MB in play against 100-200 MB in lists and the pool; 2.6 GB
//! against 0.18 GB at the load. That gap is the owners line's "other" upload memory.
//!
//! Kept, such a chunk is taken again instead of a new one being made: its memory was held
//! anyway. Once a second, spare chunks past the cap that nothing else holds any more go, the
//! oldest first, at most [`A_SWEEP`]. Taking a chunk a slot still shows is what the pool does
//! under its cap, and on a PC of more than 32 GB (cap 1 GiB) with nearly every chunk.

use std::sync::atomic::AtomicU64;

use windows::core::Interface;

use super::*;

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_SCRATCH_HELD_KEEP", crate::live::one);

/// The most chunks let go by one sweep (dropped as retired objects are).
const A_SWEEP: usize = 16;

/// Since the start: chunks kept past the cap and their bytes, chunks let go past it and
/// theirs; when the line was last said (ms).
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Whether a reference other than the caller's holds `buffer`.
fn held_elsewhere(buffer: &ID3D12Resource) -> bool {
    let unknown = &buffer.vtable().base__.base__.base__.base__;
    // SAFETY: a live buffer the caller holds; the pair leaves its count as it was.
    unsafe {
        (unknown.AddRef)(buffer.as_raw());
        (unknown.Release)(buffer.as_raw()) > 1
    }
}

/// `chunk` (`size` bytes) did not fit under the cap: kept in `spare` all the same if the
/// switch is on and something else holds it (`None`), else back to be dropped.
pub(super) fn keep(spare: &mut Spare<Chunk>, chunk: Chunk, size: u64) -> Option<Chunk> {
    if !SWITCH.on() || !held_elsewhere(&chunk.buffer) {
        return Some(chunk);
    }
    COUNTS[0].fetch_add(1, Ordering::Relaxed);
    COUNTS[1].fetch_add(size, Ordering::Relaxed);
    spare.give(chunk, size, u64::MAX)
}

/// Of `kept` (each: its bytes, whether something else holds it), which go to bring `bytes`
/// down to `limit`: those held by nothing else, from the front (the oldest); at most `most`.
pub(super) fn past_the_cap(kept: &[(u64, bool)], bytes: u64, limit: u64, most: usize) -> Vec<usize> {
    let mut left = bytes;
    let mut gone = Vec::new();
    for (i, &(size, held)) in kept.iter().enumerate() {
        if left <= limit || gone.len() == most {
            break;
        }
        if !held {
            left -= size;
            gone.push(i);
        }
    }
    gone
}

/// The sweep's turn, once a second: spare chunks past the cap that nothing else holds now go
/// (with the switch off too: what it kept is let go once free).
pub(super) fn sweep() {
    let limit = spare_limit();
    let mut chunks: Vec<(Chunk, u64)> = Vec::new();
    let now_bytes = {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        if spare.bytes > limit {
            let kept: Vec<(u64, bool)> = spare.kept.iter().map(|(c, s)| (*s, held_elsewhere(&c.buffer))).collect();
            for i in past_the_cap(&kept, spare.bytes, limit, A_SWEEP).into_iter().rev() {
                let (chunk, size) = spare.kept.remove(i);
                spare.bytes -= size;
                spare.settled -= usize::from(i < spare.settled);
                chunks.push((chunk, size));
            }
            spare.low = spare.low.min(spare.kept.len());
        }
        spare.bytes
    };
    if !chunks.is_empty() {
        let (n, bytes) = (chunks.len() as u64, chunks.iter().map(|c| c.1).sum::<u64>());
        for (alive, by) in [(1, n), (2, bytes), (3, n), (4, bytes)] {
            ALIVE[alive].fetch_sub(by, Ordering::Relaxed);
        }
        COUNTS[2].fetch_add(n, Ordering::Relaxed);
        COUNTS[3].fetch_add(bytes, Ordering::Relaxed);
        retire(chunks);
    }
    let now = now_ms();
    let said = COUNTS[4].load(Ordering::Relaxed);
    if SWITCH.on() && now >= said + 10_000 && COUNTS[4].compare_exchange(said, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        let c: [u64; 4] = std::array::from_fn(|i| COUNTS[i].load(Ordering::Relaxed));
        tracing::info!("{}", line(c, now_bytes, limit));
    }
}

/// The line every 10 s while on. What was kept, less what went and what lies past the cap
/// now, was taken again: new chunks not made.
fn line([kept, kept_bytes, gone, gone_bytes]: [u64; 4], spare: u64, limit: u64) -> String {
    let past = spare.saturating_sub(limit);
    let saved = kept_bytes.saturating_sub(gone_bytes + past);
    format!(
        "scratch chunks still held kept (DILIH_SCRATCH_HELD_KEEP=1): since the start {kept} chunks ({} MB) given back past the spare \
         cap while a descriptor slot or a retirement still held them were kept for the next list, {gone} ({} MB) let go once \
         nothing else held them; {} MB saved (taken again instead of new chunks made); spare now {} MB of a cap of {} MB ({} MB past it)",
        kept_bytes >> 20,
        gone_bytes >> 20,
        saved >> 20,
        spare >> 20,
        limit >> 20,
        past >> 20,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn past_the_cap_only_chunks_nothing_else_holds_go_the_oldest_first() {
        // 5 chunks of 4 MB, 20 MB spare, a cap of 8 MB: 12 MB to go, the held ones stay.
        let kept = [(4 * MB, true), (4 * MB, false), (4 * MB, false), (4 * MB, true), (4 * MB, false)];
        assert_eq!(past_the_cap(&kept, 20 * MB, 8 * MB, 16), vec![1, 2, 4]);
        assert_eq!(past_the_cap(&kept, 20 * MB, 12 * MB, 16), vec![1, 2], "down to the cap, no further");
        assert_eq!(past_the_cap(&kept, 20 * MB, 8 * MB, 1), vec![1], "at most so many a sweep");
        assert!(past_the_cap(&kept, 8 * MB, 8 * MB, 16).is_empty(), "under the cap: none");
        assert!(past_the_cap(&[(4 * MB, true); 3], 12 * MB, 0, 16).is_empty(), "all held: none");
    }

    #[test]
    fn the_line_says_what_was_kept_and_saved() {
        assert_eq!(
            line([100, 400 * MB, 20, 80 * MB], 168 * MB, 128 * MB),
            "scratch chunks still held kept (DILIH_SCRATCH_HELD_KEEP=1): since the start 100 chunks (400 MB) given back past the spare \
             cap while a descriptor slot or a retirement still held them were kept for the next list, 20 (80 MB) let go once nothing \
             else held them; 280 MB saved (taken again instead of new chunks made); spare now 168 MB of a cap of 128 MB (40 MB past it)"
        );
    }

    /// (GPU) The reference count tells a chunk's buffer that a slot also holds from one only
    /// the chunk holds, and the look leaves the count as it was.
    #[test]
    fn a_buffer_held_by_a_slot_is_told_from_one_held_only_by_its_chunk() {
        let Some(host) = host() else {
            return; // no host GPU
        };
        let (buffer, _) = host.upload_buffer(SCRATCH_FIRST).expect("an upload buffer");
        assert!(!held_elsewhere(&buffer));
        let slot = buffer.clone();
        assert!(held_elsewhere(&buffer));
        assert!(held_elsewhere(&buffer), "the look leaves the count");
        drop(slot);
        assert!(!held_elsewhere(&buffer));
    }
}
