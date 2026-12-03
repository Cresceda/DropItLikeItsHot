//! (#67) BLAS builds taken from the backlog, given in a list not submitted yet
//! (`DILIH_HW_RT_GIVEN_MASKED`, on; `=0` as before).
//!
//! A request that waits is masked in the remap table (`queue.waiting`, read as a list is
//! recorded). The structure its build makes is named from when that build's list is submitted
//! (`shown`, written at submit). A later-recorded list that takes the request from the backlog
//! took it out of `waiting` at once, while `shown` still held what the address named before: a
//! top level submitted in between (an earlier-recorded list) was given that previous structure for
//! a frame, of a mesh the address may no longer hold. Such a key stays masked here from when it is
//! given until its list is submitted, behind the structure's showing.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

/// A key given but not released for this many frames is let go: its list was never submitted
/// (a list the title dropped), and a key masked for good would never be traced again.
const STALE_FRAMES: u64 = 8;

/// 0 keys given from the backlog and masked until their list's submission, 1 released at
/// submission, 2 let go stale (never submitted).
pub(super) static GIVEN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// `DILIH_HW_RT_GIVEN_MASKED`: on unless `0`.
pub(super) fn on() -> bool {
    crate::toggled!("DILIH_HW_RT_GIVEN_MASKED")
}

/// The keys given from the backlog whose lists are not submitted yet: per key, how many lists
/// in flight give it, and the frame it was last given.
#[derive(Default)]
pub(super) struct Given {
    keys: HashMap<u64, (u32, u64)>,
}

impl Given {
    /// `keys` are given in a list recorded in `frame`.
    pub(super) fn give(&mut self, keys: impl IntoIterator<Item = u64>, frame: u64) {
        for key in keys {
            if key == 0 {
                continue;
            }
            GIVEN[0].fetch_add(1, Ordering::Relaxed);
            let e = self.keys.entry(key).or_insert((0, frame));
            e.0 += 1;
            e.1 = e.1.max(frame);
        }
    }

    /// The list that gave `keys` is submitted (its structures shown already). Whether any went.
    pub(super) fn release(&mut self, keys: &[u64]) -> bool {
        let mut went = false;
        for key in keys {
            if let Some(e) = self.keys.get_mut(key) {
                e.0 = e.0.saturating_sub(1);
                GIVEN[1].fetch_add(1, Ordering::Relaxed);
                if e.0 == 0 {
                    self.keys.remove(key);
                    went = true;
                }
            }
        }
        went
    }

    /// Lets go of keys given longer than [`STALE_FRAMES`] before `frame`. Whether any went.
    pub(super) fn expire(&mut self, frame: u64) -> bool {
        let before = self.keys.len();
        self.keys.retain(|_, &mut (_, at)| frame.saturating_sub(at) <= STALE_FRAMES);
        let went = before - self.keys.len();
        GIVEN[2].fetch_add(went as u64, Ordering::Relaxed);
        went > 0
    }

    /// Keys whose memory the title freed go with it.
    pub(super) fn retain(&mut self, keep: impl Fn(u64) -> bool) {
        self.keys.retain(|&k, _| keep(k));
    }

    /// The keys masked now.
    pub(super) fn keys(&self) -> impl Iterator<Item = u64> + '_ {
        self.keys.keys().copied()
    }

    pub(super) fn len(&self) -> usize {
        self.keys.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(g: &Given) -> Vec<u64> {
        let mut v: Vec<u64> = g.keys().collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn a_key_given_stays_masked_until_every_list_that_gave_it_is_submitted() {
        let mut g = Given::default();
        g.give([0x100, 0x200], 5);
        g.give([0x100], 6);
        assert_eq!(sorted(&g), [0x100, 0x200]);
        assert!(g.release(&[0x100, 0x200]));
        // The second list that gave 0x100 is not submitted yet.
        assert_eq!(sorted(&g), [0x100]);
        assert!(g.release(&[0x100]));
        assert!(sorted(&g).is_empty());
        // A release with nothing given changes nothing.
        assert!(!g.release(&[0x100]));
    }

    #[test]
    fn a_key_whose_list_never_comes_is_let_go_after_a_few_frames() {
        let mut g = Given::default();
        g.give([0x100], 10);
        g.give([0x200], 15);
        assert!(!g.expire(10 + STALE_FRAMES));
        assert!(g.expire(11 + STALE_FRAMES));
        assert_eq!(sorted(&g), [0x200]);
        // Given again later, its frame moves on.
        g.give([0x200], 30);
        assert!(!g.expire(30 + STALE_FRAMES));
    }

    #[test]
    fn freed_keys_and_the_null_key_are_never_masked() {
        let mut g = Given::default();
        g.give([0, 0x100, 0x5000], 1);
        assert_eq!(g.len(), 2);
        g.retain(|k| !(0x4000..0x6000).contains(&k));
        assert_eq!(sorted(&g), [0x100]);
    }

    #[test]
    fn a_given_key_is_masked_in_the_remap_table_like_one_waiting() {
        use super::super::{Remap, remap_lookup, table_entries};
        let mut g = Given::default();
        g.give([0xA000], 1);
        // `shown` still names the previous structure at 0xA000.
        let live = [(0xA000u64, 0x1111u64), (0xB000, 0x2222)];
        let mut waiting: std::collections::HashSet<u64> = std::collections::HashSet::new();
        waiting.extend(g.keys());
        let (entries, _) = table_entries(64, &live, &waiting);
        assert_eq!(remap_lookup(&entries, 0xA000), Remap::NotReady);
        assert_eq!(remap_lookup(&entries, 0xB000), Remap::Host(0x2222));
        // Submitted: the new structure is shown, the key no longer masked.
        g.release(&[0xA000]);
        let waiting: std::collections::HashSet<u64> = g.keys().collect();
        let live = [(0xA000u64, 0x3333u64), (0xB000, 0x2222)];
        let (entries, _) = table_entries(64, &live, &waiting);
        assert_eq!(remap_lookup(&entries, 0xA000), Remap::Host(0x3333));
    }
}
