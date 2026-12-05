//! (From jaxe's THIN_DIRECT `Root::InlineConstants`, eikkapine/jaxe AMD
//! branch and jaxe++ by eikkapine & zuhagames; GPL-3.0; rewritten.) A root
//! argument's constants: up to 8 words kept in place, more in a vector.
//!
//! Why: a slot that switches between a table, a view and constants made a
//! vector each time it became constants again, thousands a frame; most
//! constant blocks are a few words. In place only with `DILIH_THIN_DIRECT=1`
//! (`crate::list::thin::direct`); read the same either way.

use std::cell::Cell;

/// Words kept in place.
const INLINE: usize = 8;

#[derive(Clone)]
pub(crate) enum Words {
    Inline([u32; INLINE], u8),
    Heap(Vec<u32>),
}

thread_local! {
    /// Constants kept in place made, and grown past [`INLINE`] words, on
    /// this thread since it last told ([`inline_constants`]).
    static MADE: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// [`MADE`] of the threads that translated lists, since the last call.
static TOLD: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Adds this thread's counts to the line's ([`inline_constants`]); a
/// translating thread calls it once a piece.
pub(crate) fn tell() {
    let (made, grown) = MADE.replace((0, 0));
    if made + grown > 0 {
        TOLD[0].fetch_add(made, std::sync::atomic::Ordering::Relaxed);
        TOLD[1].fetch_add(grown, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Constants kept in place made, and grown past 8 words, since the last call.
pub(crate) fn inline_constants() -> (u64, u64) {
    let take = |i: usize| TOLD[i].swap(0, std::sync::atomic::Ordering::Relaxed);
    (take(0), take(1))
}

impl Words {
    /// None yet: in place if `inline`.
    pub(crate) fn new(inline: bool) -> Self {
        if inline {
            MADE.set((MADE.get().0 + 1, MADE.get().1));
            Words::Inline([0; INLINE], 0)
        } else {
            Words::Heap(Vec::new())
        }
    }

    /// Writes `values` from word `offset` on, growing it (with zeros between).
    pub(crate) fn write(&mut self, offset: usize, values: &[u32]) {
        let end = offset + values.len();
        if let Words::Inline(words, len) = self {
            if end <= INLINE {
                words[offset..end].copy_from_slice(values);
                *len = (*len).max(end as u8);
                return;
            }
            let had = words[..usize::from(*len)].to_vec();
            MADE.set((MADE.get().0, MADE.get().1 + 1));
            *self = Words::Heap(had);
        }
        if let Words::Heap(c) = self {
            if c.len() < end {
                c.resize(end, 0);
            }
            c[offset..end].copy_from_slice(values);
        }
    }
}

impl std::ops::Deref for Words {
    type Target = [u32];
    fn deref(&self) -> &[u32] {
        match self {
            Words::Inline(words, len) => &words[..usize::from(*len)],
            Words::Heap(c) => c,
        }
    }
}

impl std::fmt::Debug for Words {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In place or in a vector, what is written reads back the same, with
    /// zeros where nothing was written; past 8 words it moves to a vector.
    #[test]
    fn inline_constants_round_trip() {
        let (mut inline, mut heap) = (Words::new(true), Words::new(false));
        for w in [&mut inline, &mut heap] {
            w.write(0, &[1, 2]);
            w.write(4, &[5]);
            w.write(1, &[7]);
        }
        assert!(matches!(inline, Words::Inline(_, 5)));
        assert_eq!((&inline[..], &heap[..]), (&[1, 7, 0, 0, 5][..], &[1, 7, 0, 0, 5][..]));
        assert_eq!(format!("{inline:x?}"), format!("{:x?}", [1u32, 7, 0, 0, 5]));
        inline.write(6, &[8, 9]);
        assert!(matches!(inline, Words::Inline(_, 8)));
        inline.write(7, &[10, 11]);
        assert!(matches!(&inline, Words::Heap(c) if c[..] == [1, 7, 0, 0, 5, 0, 8, 10, 11]));
        assert_eq!(inline.first(), Some(&1));
        assert_eq!(inline.clone().to_vec(), vec![1, 7, 0, 0, 5, 0, 8, 10, 11]);
        tell();
        let (made, grown) = inline_constants();
        assert!(made >= 1 && grown >= 1);
    }
}
