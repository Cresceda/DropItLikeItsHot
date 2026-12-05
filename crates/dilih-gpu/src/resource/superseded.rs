//! Placed textures superseded at their address (from JustCity bc77e1c,
//! `DARNER_TEXTURE_SUPERSEDED`): when the title places a texture of another shape where an older
//! one was, the older one's host copy stays until a rule lets it go. Its title memory is mapped
//! (the new texture lives there), so the sweep under the PC's memory pressure and the pass over
//! unmapped textures pass it by; on one 32 GB PC driving, 10.7 GB of such copies were held, some
//! for up to ten minutes.
//!
//! Always counted (marked when a texture of another shape is made at the address, the copies'
//! bytes summed for the memory line, [`line`]). `DILIH_TEXTURE_SUPERSEDED=1` (off) lets a
//! superseded copy go once nothing holds it (no list, no slot) and nothing asked for it for
//! [`IDLE_MS`] and 4 frames, whatever the memory left ([`pass`]). Its next use makes it again
//! (counted: made again within [`BACK_MS`] means let go too soon).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// A superseded copy goes once nothing asked for it this long.
pub(super) const IDLE_MS: u64 = 2_000;
/// A superseded copy made again this soon after it went was let go too soon.
pub(super) const BACK_MS: u64 = 10_000;

/// `DILIH_TEXTURE_SUPERSEDED=1` (off unless given).
pub(super) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("DILIH_TEXTURE_SUPERSEDED");
        if on {
            tracing::info!(
                "superseded texture copies let go (DILIH_TEXTURE_SUPERSEDED=1): a placed texture's host copy goes once a \
                 texture of another shape took its address and nothing used it for 2 s"
            );
        }
        on
    })
}

/// Placed textures marked superseded and not yet their own again or let go.
static MARKED: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// Since the start: textures marked, copies let go, their bytes, of those made again within
/// [`BACK_MS`], made again at all.
pub(super) static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// At the last look ([`pass`]): superseded copies held and their bytes.
static HELD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether two placed textures' descriptions (as words) are of another shape: width (words 4
/// and 5), height (6) or layers (the low half of 7). Two of one shape at one address are views
/// of one texture (another format, fewer levels), not one in the other's place.
pub(super) fn other_shape(a: &[u32; 14], b: &[u32; 14]) -> bool {
    (a[4], a[5], a[6], a[7] & 0xFFFF) != (b[4], b[5], b[6], b[7] & 0xFFFF)
}

/// Whether a texture marked at `marked` (a moment, 0: never) is still superseded: not asked for
/// since (`used`, a moment).
pub(super) fn still(marked: u64, used: u64) -> bool {
    marked != 0 && used <= marked
}

/// Marks the placed textures at `address` of another shape than `desc` superseded, all but
/// `current`. Under `PLACED_TEXTURES`' lock (`map`).
#[cfg(windows)]
pub(super) fn mark_at(map: &std::collections::BTreeMap<(u64, [u32; 14]), usize>, address: u64, desc: &[u32; 14], current: usize) {
    let now = crate::host::moment().max(1);
    let mut marked = Vec::new();
    for ((_, k), &r) in map.range((address, [0; 14])..=(address, [u32::MAX; 14])) {
        if r == current || !other_shape(k, desc) {
            continue;
        }
        // SAFETY: placed textures are kept for the run.
        let host = unsafe { &(*(r as *const super::Resource)).host };
        // Marked once until used again (then marked anew).
        if !still(host.superseded_at.load(Relaxed), host.used.load(Relaxed)) {
            host.superseded_at.store(now, Relaxed);
            marked.push(r);
        }
    }
    if !marked.is_empty() {
        COUNTS[0].fetch_add(marked.len() as u64, Relaxed);
        MARKED.lock().unwrap_or_else(|e| e.into_inner()).extend(marked);
    }
}

/// A copy made again (`gone_at`: when [`pass`] let it go, 0 if it did not): counted.
#[cfg(windows)]
pub(super) fn made_again(gone_at: u64) {
    if gone_at != 0 {
        COUNTS[4].fetch_add(1, Relaxed);
        if !crate::host::long_ago(gone_at, BACK_MS, 0) {
            COUNTS[3].fetch_add(1, Relaxed);
        }
    }
}

/// Goes over the marked textures: those used again or without a copy leave the list; the
/// copies held are counted ([`HELD`]); with `let_go` ([`on`]), idle ones nothing holds go.
/// How many went and their bytes.
#[cfg(windows)]
pub(super) fn pass(let_go: bool) -> (u64, u64) {
    const IDLE_FRAMES: u64 = 4;
    let list = std::mem::take(&mut *MARKED.lock().unwrap_or_else(|e| e.into_inner()));
    let (mut keep, mut held, mut held_bytes, mut went, mut bytes) = (Vec::with_capacity(list.len()), 0, 0, 0, 0);
    for at in list {
        // SAFETY: placed textures are kept for the run.
        let r = unsafe { &*(at as *const super::Resource) };
        let used = r.host.used.load(Relaxed);
        if !still(r.host.superseded_at.load(Relaxed), used) {
            continue;
        }
        let mut made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
        let Some((host, _)) = made.as_ref() else {
            continue;
        };
        // (Again under the lock, which a use takes to note itself.)
        let used = r.host.used.load(Relaxed);
        let free = let_go
            && still(r.host.superseded_at.load(Relaxed), used)
            && used != 0
            && super::fills(&r.desc)
            && !crate::texture::host_wrote(at)
            && crate::host::long_ago(used, IDLE_MS, IDLE_FRAMES)
            && std::sync::Arc::strong_count(host) == 1
            && crate::host::references(&host.texture) == 1;
        if !free {
            held += 1;
            held_bytes += host.bytes;
            drop(made);
            keep.push(at);
            continue;
        }
        // As the idle sweep: the staging state goes with it; the next use makes it again.
        crate::texture::unstage(at as super::This);
        r.host.wanted.store(u32::MAX, Relaxed);
        let Some((host, _)) = made.take() else { continue };
        drop(made);
        r.host.gone.store(true, Relaxed);
        r.host.gone_by.store(super::GoneBy::Idle as u8, Relaxed);
        r.host.superseded_gone.store(crate::host::moment().max(1), Relaxed);
        super::KINDS[2].fetch_add(1, Relaxed);
        super::KINDS[3].fetch_add(host.bytes, Relaxed);
        COUNTS[1].fetch_add(1, Relaxed);
        COUNTS[2].fetch_add(host.bytes, Relaxed);
        went += 1;
        bytes += host.bytes;
        crate::host::retire(host);
    }
    HELD[0].store(held, Relaxed);
    HELD[1].store(held_bytes, Relaxed);
    if !keep.is_empty() {
        MARKED.lock().unwrap_or_else(|e| e.into_inner()).extend(keep);
    }
    (went, bytes)
}

/// The memory line's part: superseded copies held now (counted here when the switch is off)
/// and what went.
#[cfg(windows)]
pub(crate) fn line() -> String {
    if !on() {
        pass(false);
    }
    let [marked, gone, gone_bytes, back_soon, back] = COUNTS.each_ref().map(|n| n.load(Relaxed));
    format!(
        "superseded texture copies (a texture of another shape took their address): {} held now ({} MB), {marked} marked \
         since the start; let go (DILIH_TEXTURE_SUPERSEDED{}) {gone} ({} MB), {back_soon} made again within {} s ({back} in all)",
        HELD[0].load(Relaxed),
        HELD[1].load(Relaxed) >> 20,
        if on() { "=1" } else { " off" },
        gone_bytes >> 20,
        BACK_MS / 1000,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_width_height_or_layers_supersedes_another_format_does_not() {
        // Dimension, filler, alignment, width (two words), height, layers and levels, format, ...
        let bc7 = [3, 0, 0x10000, 0, 256, 0, 256, 9 << 16 | 1, 98, 1, 0, 0, 0, 0];
        let mut bc3 = bc7;
        bc3[8] = 77;
        bc3[7] = 11 << 16 | 1;
        bc3[2] = 0;
        assert!(!other_shape(&bc7, &bc3));
        for (word, value) in [(4, 512), (5, 1), (6, 128), (7, 9 << 16 | 6)] {
            let mut other = bc7;
            other[word] = value;
            assert!(other_shape(&bc7, &other), "word {word}");
        }
    }

    #[test]
    fn a_copy_used_after_its_mark_is_its_own_again() {
        assert!(!still(0, 5));
        assert!(still(10, 5));
        assert!(still(10, 10));
        assert!(!still(10, 11));
        assert_eq!((IDLE_MS, BACK_MS), (2_000, 10_000));
    }
}
