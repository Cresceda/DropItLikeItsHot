//! Maps keyed by a title address that can give up what lies in a range of
//! addresses without looking at the rest ([`VaMap::take_range`]).
//!
//! Every unmapping of title memory ([`super::title_memory_freed`], from
//! `crate::watch::title_memory_unmapping`) let go of the structures the
//! title kept there: a `retain` over every entry of the lookup map, the
//! shown structures (and a `collect` of their keys) and the eviction's
//! books, on the title's thread that unmaps, holding those maps' locks. In
//! run AO73 some 3 ms a frame of the title's threads, nearly all of it
//! looking at entries outside the range.
//!
//! A [`VaMap`] is the same hash map (reads go to it as they did: `Deref`)
//! with the keys also in order, kept by every change made through it; it
//! gives no `&mut` to the map, so no change can bypass the order. What a
//! range gives up is exactly what the `retain` let go.

use std::collections::{BTreeSet, HashMap};

/// A hash map from title addresses with its keys in order too.
pub(super) struct VaMap<V> {
    map: HashMap<u64, V>,
    keys: BTreeSet<u64>,
}

impl<V> Default for VaMap<V> {
    fn default() -> Self {
        VaMap { map: HashMap::new(), keys: BTreeSet::new() }
    }
}

impl<V> std::ops::Deref for VaMap<V> {
    type Target = HashMap<u64, V>;

    fn deref(&self) -> &HashMap<u64, V> {
        &self.map
    }
}

impl<V> VaMap<V> {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn insert(&mut self, key: u64, value: V) -> Option<V> {
        let old = self.map.insert(key, value);
        if old.is_none() {
            self.keys.insert(key);
        }
        old
    }

    pub(super) fn remove(&mut self, key: &u64) -> Option<V> {
        let old = self.map.remove(key);
        if old.is_some() {
            self.keys.remove(key);
        }
        old
    }

    /// The value at `key`, `value` put there first if there is none.
    pub(super) fn or_insert(&mut self, key: u64, value: V) -> &mut V {
        if !self.map.contains_key(&key) {
            self.keys.insert(key);
        }
        self.map.entry(key).or_insert(value)
    }

    /// Keeps the entries `keep` says, as `HashMap::retain`.
    #[cfg(test)]
    pub(super) fn retain(&mut self, mut keep: impl FnMut(&u64, &mut V) -> bool) {
        let keys = &mut self.keys;
        self.map.retain(|k, v| {
            let kept = keep(k, v);
            if !kept {
                keys.remove(k);
            }
            kept
        });
    }

    /// Takes out every entry whose key is in `[lo, hi)`, in key order.
    pub(super) fn take_range(&mut self, lo: u64, hi: u64) -> Vec<V> {
        if lo >= hi {
            return Vec::new();
        }
        let gone: Vec<u64> = self.keys.range(lo..hi).copied().collect();
        let mut out = Vec::with_capacity(gone.len());
        for key in gone {
            self.keys.remove(&key);
            out.extend(self.map.remove(&key));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::VaMap;
    use std::collections::HashMap;

    fn same<V: PartialEq + std::fmt::Debug>(a: &VaMap<V>, b: &HashMap<u64, V>) {
        assert_eq!(&**a, b);
        assert_eq!(a.keys.len(), a.map.len());
        assert!(a.keys.iter().all(|k| a.map.contains_key(k)));
    }

    /// Every change through the map keeps the keys in order, and a range
    /// gives up exactly what `HashMap::retain` lets go.
    #[test]
    fn a_range_gives_up_what_retain_let_go() {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let (mut ours, mut plain) = (VaMap::new(), HashMap::new());
        for step in 0..20_000u64 {
            let key = next(4096) * 0x1000;
            match next(6) {
                0 | 1 => assert_eq!(ours.insert(key, step), plain.insert(key, step)),
                2 => assert_eq!(ours.remove(&key), plain.remove(&key)),
                3 => {
                    *ours.or_insert(key, step) += 1;
                    *plain.entry(key).or_insert(step) += 1;
                }
                4 => {
                    let odd = next(2);
                    ours.retain(|k, _| k / 0x1000 % 7 != odd);
                    plain.retain(|k, _| k / 0x1000 % 7 != odd);
                }
                _ => {
                    let (lo, len) = (next(4096) * 0x1000 + next(2) * 0x800, next(64) * 0x1000);
                    let hi = lo.saturating_add(len);
                    let mut taken = ours.take_range(lo, hi);
                    let mut let_go: Vec<u64> = plain.iter().filter(|&(&k, _)| lo <= k && k < hi).map(|(_, &v)| v).collect();
                    plain.retain(|&k, _| !(lo <= k && k < hi));
                    taken.sort_unstable();
                    let_go.sort_unstable();
                    assert_eq!(taken, let_go);
                }
            }
            same(&ours, &plain);
        }
    }

    /// What an unmapping costs the maps, before (a `retain` over all of it)
    /// and now (the range). SYNTHETIC: 30,000 structures over 64 GiB of
    /// addresses, unmappings of 64 KiB to 2 MiB anywhere; ns per unmapping,
    /// one thread.
    #[test]
    fn an_unmapping_costs_its_range_not_the_map_synthetic() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let span = 64u64 << 30;
        let (mut ours, mut plain) = (VaMap::new(), HashMap::new());
        for i in 0..30_000u64 {
            let key = next(span >> 8) << 8;
            ours.insert(key, i);
            plain.insert(key, i);
        }
        let ranges: Vec<(u64, u64)> = (0..2_000)
            .map(|_| {
                let lo = next(span >> 16) << 16;
                (lo, lo + ((1 + next(32)) << 16))
            })
            .collect();
        let started = std::time::Instant::now();
        let mut before = 0;
        for &(lo, hi) in &ranges {
            let n = plain.len();
            plain.retain(|&k, _| !(lo <= k && k < hi));
            before += n - plain.len();
        }
        let retain_ns = started.elapsed().as_nanos() as f64 / ranges.len() as f64;
        let started = std::time::Instant::now();
        let mut now = 0;
        for &(lo, hi) in &ranges {
            now += ours.take_range(lo, hi).len();
        }
        let range_ns = started.elapsed().as_nanos() as f64 / ranges.len() as f64;
        assert_eq!(before, now);
        same(&ours, &plain);
        println!(
            "SYNTHETIC unmapping, 30,000 structures (one map): before {retain_ns:.0} ns (retain), now {range_ns:.0} ns (range); {now} let go"
        );
    }
}
