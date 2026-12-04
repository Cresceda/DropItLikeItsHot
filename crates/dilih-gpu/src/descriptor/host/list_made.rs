//! What a thread's list views hold ([`super::ListViews`]): an index from a
//! record to its place, and the views at their places.
//!
//! Every slot of every table a list makes afresh asks for its record here
//! (some 70,000 a frame). As one map of records to whole views it was asked
//! three times for a slot found (is it there, its descriptor's place, the
//! entry), twice more where the draw reads the view, and each entry was some
//! 250 bytes, most of them the title's description, which a slot found does
//! not need. Here a slot is looked up once, by a key of eight bytes, and what
//! it needs lies together; the descriptions lie apart.

use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use super::{Kept, Listed, VIEW_TAG, View};

/// What a slot made from a view of the list's needs of it.
pub(super) struct ListView {
    /// Its raw twin is made too.
    pub(super) twin: bool,
    /// The list of this recording holds `kept`.
    pub(super) list_kept: bool,
    pub(super) stride_word: u32,
    words: [u32; 3],
    pub(super) kept: Kept,
    pub(super) listed: Listed,
    /// (`DILIH_PLACED_OFFSET`) Served from its copy's whole view: that view, held while
    /// this is, and the slot's placed words ([`super::placed_offset`]).
    pub(super) placed: Option<(std::sync::Arc<super::placed_offset::Whole>, (u32, u32))>,
}

#[derive(Default)]
pub(super) struct ListMade {
    index: HashMap<u64, u32, BuildHasherDefault<crate::host::AddressHash>>,
    views: Vec<ListView>,
    described: Vec<View>,
}

/// The record's words but its tag, which every view's has.
fn key(words: [u32; 3]) -> u64 {
    u64::from(words[2]) << 32 | u64::from(words[1])
}

impl ListMade {
    pub(super) fn len(&self) -> usize {
        self.views.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.views.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.index.clear();
        self.views.clear();
        self.described.clear();
    }

    /// The place of the view the record `words` names.
    #[inline]
    pub(super) fn place(&self, words: [u32; 3]) -> Option<u32> {
        let place = *self.index.get(&key(words))?;
        (words[0] == VIEW_TAG).then_some(place)
    }

    /// Puts the view of `words` (not there yet) at the next place.
    pub(super) fn put(&mut self, words: [u32; 3], view: View, twin: bool, stride_word: u32, kept: Kept, listed: Listed) -> u32 {
        debug_assert!(words[0] == VIEW_TAG && !self.index.contains_key(&key(words)));
        let place = self.views.len() as u32;
        self.index.insert(key(words), place);
        self.views.push(ListView { twin, list_kept: false, stride_word, words, kept, listed: Listed { place, ..listed }, placed: None });
        self.described.push(view);
        place
    }

    /// The view at `place`.
    #[inline]
    pub(super) fn at(&mut self, place: u32) -> Option<&mut ListView> {
        self.views.get_mut(place as usize)
    }

    /// The view at `place`, if it is still that of `words` (the views may
    /// have been let go of and others made since).
    pub(super) fn at_if(&mut self, place: u32, words: [u32; 3]) -> Option<&mut ListView> {
        self.at(place).filter(|v| v.words == words)
    }

    /// What the title described at `place`, if it is still that of `words`.
    pub(super) fn described(&self, place: u32, words: [u32; 3]) -> Option<&View> {
        self.views.get(place as usize).filter(|v| v.words == words)?;
        self.described.get(place as usize)
    }

    pub(super) fn values_mut(&mut self) -> impl Iterator<Item = &mut ListView> {
        self.views.iter_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record is found at the place it was put, by all its words; places
    /// kept from before a clear name nothing of what is there since.
    #[test]
    fn records_are_found_at_their_places() {
        let mut made = ListMade::default();
        let words = |n: u32| [VIEW_TAG, n, 1 + n % 3];
        let view = |n: u32| View::Constant(u64::from(n), n);
        for n in 0..500 {
            assert_eq!(made.place(words(n)), None);
            assert_eq!(made.put(words(n), view(n), n % 2 == 0, n, None, Listed::unknown()), n);
        }
        assert_eq!(made.len(), 500);
        for n in 0..500 {
            let place = made.place(words(n)).unwrap();
            assert_eq!(made.described(place, words(n)), Some(&view(n)));
            let v = made.at_if(place, words(n)).unwrap();
            assert_eq!((v.twin, v.stride_word, v.listed.place), (n % 2 == 0, n, n));
        }
        // Another generation, and what is no view's record.
        assert_eq!(made.place([VIEW_TAG, 7, 9]), None);
        assert_eq!(made.place([0, 7, 2]), None);
        made.clear();
        assert!(made.is_empty() && made.place(words(3)).is_none());
        made.put(words(9), view(9), false, 0, None, Listed::unknown());
        assert!(made.at_if(0, words(0)).is_none() && made.described(0, words(0)).is_none());
        assert!(made.at_if(0, words(9)).is_some());
    }
}
