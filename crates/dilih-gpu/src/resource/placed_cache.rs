//! (`DILIH_PLACED_CACHE`) What [`super::texture_at`] found, by address and
//! description, in a table of the asking thread's own.
//!
//! Every placed view a draw reads asks the map of placed textures, under one
//! lock all recording threads share, through a tree keyed by fifteen words
//! (AO136: 1.3 ms a frame in the tree's search, 0.5 in moving keys, beside
//! the lock). An entry of that map is put once and never changed or taken
//! out (the resources are kept for the run), so an answer found once is the
//! map's answer for good: the table holds it until another ask takes its
//! place. A miss asks the map as before.

/// Places in the table (direct mapped).
const SLOTS: usize = 1024;

#[derive(Clone, Copy)]
struct Slot {
    address: u64,
    desc: [u32; 14],
    /// The resource; 0: nothing here.
    resource: usize,
}

thread_local! {
    static TABLE: std::cell::RefCell<Vec<Slot>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn place(address: u64, desc: &[u32; 14]) -> usize {
    let mut h = address.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    for &w in &desc[..8] {
        h = (h ^ u64::from(w)).wrapping_mul(0x0100_0000_01B3);
    }
    (h >> 40) as usize % SLOTS
}

/// The resource the map holds for (`address`, `desc`), if this thread
/// found it there before.
#[inline]
pub(super) fn get(address: u64, desc: &[u32; 14]) -> Option<usize> {
    TABLE.with_borrow(|t| {
        let s = t.get(place(address, desc))?;
        (s.resource != 0 && s.address == address && s.desc == *desc).then_some(s.resource)
    })
}

/// The map holds `resource` for (`address`, `desc`).
pub(super) fn put(address: u64, desc: &[u32; 14], resource: usize) {
    TABLE.with_borrow_mut(|t| {
        if t.is_empty() {
            t.resize(SLOTS, Slot { address: 0, desc: [0; 14], resource: 0 });
        }
        t[place(address, desc)] = Slot { address, desc: *desc, resource };
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What was put is found by its whole key, and nothing else is: another
    /// description at the same address, or the same at another address.
    #[test]
    fn an_answer_is_found_by_its_whole_key_only() {
        let desc = |n: u32| [3, 0, 0, 0, 64 + n, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0];
        assert_eq!(get(0x1000, &desc(0)), None);
        for n in 0..64u32 {
            put(0x1000 + u64::from(n) * 0x10000, &desc(n), 100 + n as usize);
        }
        for n in 0..64u32 {
            let at = 0x1000 + u64::from(n) * 0x10000;
            // (A later put may have taken its place: then a miss, never another answer.)
            assert_eq!(get(at, &desc(n)).unwrap_or(100 + n as usize), 100 + n as usize);
            assert_eq!(get(at, &desc(n + 1)), None);
            assert_eq!(get(at + 0x100, &desc(n)), None);
        }
    }
}
