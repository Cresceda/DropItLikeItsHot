//! Sets of addresses (of host copies, of buffers) for a submission's membership tests in
//! `host.rs` (`card_take`, `card_record`): one look each where a scan of a list was one per
//! pair (some thousands of copies against some thousands, about 48 submissions a frame). The
//! same copies are kept in the same order, so the same lists are recorded: no switch. After
//! readmet3xt-lab/foxhound 4b1b8da (itself after the idea of VIctory-SandBar 904002031),
//! GPL-3.0; rewritten.

/// A set of addresses with [`crate::host::AddressHash`].
pub(crate) type AddressSet = std::collections::HashSet<usize, std::hash::BuildHasherDefault<crate::host::AddressHash>>;

/// The items whose key is not among `listed`, in their order: what
/// `items.filter(|i| !listed.any(|l| l == key(i)))` gives, in one pass over each.
pub(crate) fn not_among<T>(items: impl Iterator<Item = T>, listed: impl Iterator<Item = usize>, key: impl Fn(&T) -> usize) -> Vec<T> {
    let listed: AddressSet = listed.collect();
    items.filter(|i| !listed.contains(&key(i))).collect()
}

/// The address of what an `Arc` holds: equal for two `Arc`s exactly when `Arc::ptr_eq` says so.
pub(crate) fn of<T>(a: &std::sync::Arc<T>) -> usize {
    std::sync::Arc::as_ptr(a) as usize
}

#[cfg(test)]
mod tests {
    use super::{AddressSet, not_among, of};
    use std::sync::Arc;

    /// The scan it replaces.
    fn by_scan(items: &[(usize, u32)], listed: &[usize]) -> Vec<(usize, u32)> {
        items.iter().filter(|i| !listed.contains(&i.0)).copied().collect()
    }

    /// Mixed inputs: repeats, overlaps, addresses 16 apart as copies' are.
    fn mixed(seed: u64, n: usize, spread: usize) -> Vec<usize> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                0x1_0000_0000 + ((x >> 33) as usize % spread) * 16
            })
            .collect()
    }

    #[test]
    fn not_among_gives_what_the_scan_gave_in_order() {
        for (seed, n, m, spread) in [(1, 0, 5, 10), (2, 7, 0, 10), (3, 50, 50, 40), (4, 300, 120, 200), (5, 1000, 1000, 5000)] {
            let items: Vec<(usize, u32)> = mixed(seed, n, spread).into_iter().zip(0..).collect();
            let listed = mixed(seed + 100, m, spread);
            assert_eq!(not_among(items.iter().copied(), listed.iter().copied(), |i| i.0), by_scan(&items, &listed), "seed {seed}");
        }
    }

    /// The push-if-absent of `card_take` (`dirty`): the same list as the scan made, and the
    /// whole-copy test of `card_record`: the same answers as `Arc::ptr_eq` over the list.
    #[test]
    fn a_set_answers_as_the_scans_did() {
        let pool: Vec<Arc<u32>> = (0..40).map(Arc::new).collect();
        let picks = |seed: u64, n: usize| -> Vec<Arc<u32>> { mixed(seed, n, 40).into_iter().map(|a| pool[(a - 0x1_0000_0000) / 16].clone()).collect() };
        let (dirty0, adds) = (picks(11, 15), picks(12, 30));
        let mut scanned = dirty0.clone();
        for a in &adds {
            if !scanned.iter().any(|s| Arc::ptr_eq(s, a)) {
                scanned.push(a.clone());
            }
        }
        let mut set: AddressSet = dirty0.iter().map(of).collect();
        let mut hashed = dirty0.clone();
        for a in &adds {
            if set.insert(of(a)) {
                hashed.push(a.clone());
            }
        }
        assert!(scanned.iter().zip(&hashed).all(|(x, y)| Arc::ptr_eq(x, y)) && scanned.len() == hashed.len());
        let whole: AddressSet = adds.iter().map(of).collect();
        for p in &pool {
            assert_eq!(whole.contains(&of(p)), adds.iter().any(|s| Arc::ptr_eq(s, p)));
        }
    }
}
