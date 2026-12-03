//! For the commit guard (`DILIH_COMMIT_ROOM_MB`, `crate::lowvram::guard`): the host copies of
//! textures it may ask to be let go, with where the title memory each was filled from lies,
//! and for the memory-by-owner line what the host-written textures hold.
//!
//! A copy is offered under the conditions the governor's release offers one
//! ([`released_candidates`]): the title fills the texture and the host never copied into it,
//! nothing asked for it for the idle time, no list holds it and no descriptor slot shows it
//! (a slot keeps what it shows: its host texture then has more than our one reference). It is
//! let go by [`released_retire`], which asks all of that again under the copy's lock.

use super::*;

/// A host copy the guard may let go.
pub(crate) struct Idle {
    /// The title texture.
    pub(crate) at: usize,
    /// The copy's bytes of the card.
    pub(crate) bytes: u64,
    /// The title memory it was filled from (its levels from the copy's first on): address
    /// and bytes. `None`: a texture without a console layout, whose memory is not asked about.
    pub(crate) memory: Option<(u64, u64)>,
}

/// The host copies of textures the title fills that nothing asked for in `idle_ms` and
/// `frames` frames, that no list holds and no slot shows, the longest idle first, at most
/// `most` of them; those `skip` names (by title texture) are left out. Copies made level by
/// level are left out too.
///
/// The table of textures is looked through a part at a time, its lock let go between parts
/// (making and freeing a texture wait for it), and the layouts are worked out after it.
pub(crate) fn idle_copies(idle_ms: u64, frames: u64, most: usize, skip: &dyn Fn(usize) -> bool) -> Vec<Idle> {
    use std::sync::atomic::Ordering::Relaxed;
    const PART: usize = 8192;
    // Last use, bytes, then the title texture, its memory, its description and the copy's
    // first level.
    let mut idle: Vec<(u64, u64, (usize, u64, ResourceDesc, u32))> = Vec::new();
    let mut from = 0usize;
    loop {
        let all = textures();
        let mut looked = 0;
        for &at in all.range(from..).take(PART) {
            looked += 1;
            from = at.saturating_add(1);
            // SAFETY: a texture leaves the table before it is freed, under the lock held here.
            let r = unsafe { &*(at as *const Resource) };
            let used = r.host.used.load(Relaxed);
            if used == 0
                || !fills(&r.desc)
                || !crate::host::long_ago(used, idle_ms, frames)
                || skip(at)
                || crate::texture::host_wrote(at)
            {
                continue;
            }
            let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((host, _)) = made.as_ref()
                && host.tiled.is_none()
                && host.bytes > 0
                && std::sync::Arc::strong_count(host) == 1
                && crate::host::references(&host.texture) == 1
            {
                idle.push((used & 0xffff_ffff, host.bytes, (at, r.data() as u64, r.desc, host.base)));
            }
        }
        drop(all);
        if looked < PART {
            break;
        }
    }
    crate::lowvram::guard::oldest_first(idle, most)
        .into_iter()
        .map(|(_, bytes, (at, memory, desc, base))| Idle { at, bytes, memory: span(memory, &desc, base) })
        .collect()
}

/// Where the levels from `base` on of a texture of description `desc` at `memory` lie: its
/// address and their bytes (as `crate::texture::title_span`, from a copy of the description).
fn span(memory: u64, desc: &ResourceDesc, base: u32) -> Option<(u64, u64)> {
    let layout = texture_layout(desc)?;
    let layout = &layout.planes.first()?.layout;
    Some((memory, layout.bytes_from(read_from(layout, base))))
}

/// For the memory-by-owner line: the textures the host renders to or writes that have a host
/// copy and its bytes, and of them the bytes past the largest copy at each title address
/// where several lie (the console holds one memory there; here each is a texture of its own).
pub(crate) fn written_copies() -> [u64; 3] {
    let groups: Vec<Vec<usize>> = TARGETS_AT.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
    let all = textures();
    let (mut n, mut bytes, mut shared) = (0u64, 0u64, 0u64);
    for group in groups {
        let sizes: Vec<u64> = group
            .iter()
            .filter(|&at| all.contains(at))
            .filter_map(|&at| {
                // SAFETY: in the table, under its lock: alive.
                let r = unsafe { &*(at as *const Resource) };
                r.host.made.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(host, _)| host.bytes)
            })
            .collect();
        n += sizes.len() as u64;
        bytes += sizes.iter().sum::<u64>();
        shared += crate::lowvram::owners::past_the_largest(&sizes);
    }
    [n, bytes, shared]
}

/// For the memory-by-owner line: placed textures made at the address of another with
/// another description, made inside an earlier one, and the bytes of title memory placed
/// again that way, since the start ([`note_placed_overlap`]).
pub(crate) fn placed_overlaps() -> [u64; 3] {
    std::array::from_fn(|i| PLACED_OVERLAPS[i].load(std::sync::atomic::Ordering::Relaxed))
}
