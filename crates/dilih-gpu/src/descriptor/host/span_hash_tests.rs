//! [`super::SpanHash`] (Leila V2's `AddressHash` on the span tables): the 56-byte
//! description key is hashed whole, every word of it.

use std::hash::BuildHasher;

#[test]
fn every_word_of_a_description_key_counts() {
    let hasher = super::SpanHash::default();
    let base = [0x1234_5678u32; 14];
    let h = hasher.hash_one(base);
    for word in 0..14 {
        let mut other = base;
        other[word] ^= 1;
        assert_ne!(hasher.hash_one(other), h, "word {word}");
    }
    let mut sizes: std::collections::HashMap<[u32; 14], Option<u64>, super::SpanHash> = Default::default();
    sizes.insert(base, Some(7));
    let mut last = base;
    last[13] = 0;
    sizes.insert(last, None);
    assert_eq!((sizes.get(&base), sizes.get(&last), sizes.len()), (Some(&Some(7)), Some(&None), 2));
}
