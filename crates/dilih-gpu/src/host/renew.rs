//! (`DILIH_LIST_REUSE`, `crate::listreuse`) A host list's submission-time
//! work reset with the memory of its steps and its sets kept.
//!
//! As in `crate::draw`'s part: each container kept is emptied first, and
//! everything else is a new [`Deferred`]'s. The steps are walked in the
//! order they were pushed, the sets and maps are only looked up, so emptied
//! ones do what new ones do.

use super::Deferred;
use crate::listreuse::{empty_map, empty_set, empty_vec};

/// Entries past which a container is let go of at a reset.
const MOST: usize = 4096;

/// (`DILIH_LIST_SHRINK=1`, live; off unless given) The refresh digest's room is let go of
/// past the same most, as the other containers' is.
static SHRINK: crate::live::Switch = crate::live::Switch::new("DILIH_LIST_SHRINK", crate::live::one);

impl Deferred {
    /// As `*self = Deferred::default()`, with the memory of the steps, of
    /// what is held and of the sets of ranges kept.
    pub(super) fn renew(&mut self) {
        // The old one whole (its `Drop` hands its chunks and scratch buffers
        // on and takes its uploads out of the count, as before), a new one in
        // its place; then the emptied containers back.
        let mut old = std::mem::take(self);
        // (`DILIH_LIST_REUSE_MOST`, live: read here, between recordings.)
        let most = crate::listreuse::most(MOST);
        empty_vec(&mut old.copies, most);
        empty_vec(&mut old.kept, most);
        empty_set(&mut old.bound, most);
        empty_set(&mut old.refreshed, most);
        empty_set(&mut old.gpu_written, most);
        empty_map(&mut old.filled, most);
        empty_set(&mut old.textures, most);
        empty_map(&mut old.texture_aliases, most);
        // (`DILIH_LIST_SHRINK=1`, live) The digest held to `most` too: AO216's heap sites
        // grew by about 120 MB in it over 8 min (its spans and its table, all lists).
        if SHRINK.on() {
            old.digest.empty(most);
        } else {
            old.digest.clear();
        }
        macro_rules! keep {
            ($($field:ident),*) => { $(self.$field = std::mem::take(&mut old.$field);)* };
        }
        keep!(copies, kept, bound, refreshed, gpu_written, filled, textures, texture_aliases, digest);
        drop(old);
    }
}

#[cfg(test)]
mod tests {
    use super::super::Step;
    use super::*;

    /// A renewed one holds nothing of the recording before, and has its room.
    #[test]
    fn a_renewed_one_is_empty_and_keeps_its_room() {
        let mut d = Deferred::default();
        for i in 0..200usize {
            d.copies.push(Step::Fill(i, i, 8, None));
            d.bound.insert(i);
            d.refreshed.insert((i, i, 8));
            d.gpu_written.insert((i, i, 8));
            d.filled.insert((i, 8), i as u64);
            d.textures.insert(i);
            d.texture_aliases.insert(i, i);
        }
        d.digest.writes = 3;
        (d.claimed_front, d.heap_ran, d.heap_left, d.heap_seen, d.budget_zeroed, d.indirect_readable) = (4, 5, 6, true, true, 7);
        d.tiled.push((1, 2));
        let room = (d.copies.capacity(), d.refreshed.capacity(), d.filled.capacity());
        d.renew();
        let new = Deferred::default();
        assert_eq!(
            (d.copies.len(), d.kept.len(), d.bound.len(), d.refreshed.len(), d.gpu_written.len(), d.filled.len(), d.textures.len(), d.texture_aliases.len()),
            (0, 0, 0, 0, 0, 0, 0, 0)
        );
        assert_eq!(
            (d.claimed_front, d.heap_ran, d.heap_left, d.heap_seen, d.budget_zeroed, d.indirect_readable, d.tiled.len(), d.upload_bytes),
            (new.claimed_front, new.heap_ran, new.heap_left, new.heap_seen, new.budget_zeroed, new.indirect_readable, 0, 0)
        );
        assert_eq!((d.digest.writes, d.digest.iter().count()), (0, 0));
        assert_eq!((d.copies.capacity(), d.refreshed.capacity(), d.filled.capacity()), room);
        // One far longer than usual is let go of.
        d.copies.extend((0..3 * MOST).map(|i| Step::Fill(i, i, 8, None)));
        d.renew();
        assert_eq!(d.copies.capacity(), 0);
    }
}
