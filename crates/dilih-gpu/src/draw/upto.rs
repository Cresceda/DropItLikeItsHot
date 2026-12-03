//! The slot numbers `0..n` of a table, without a list made for each table.
//!
//! A table made afresh builds all its slots unless told otherwise, and the
//! slots to build were collected into a new list each time: an allocation
//! for each of thousands of tables a frame on every translating thread.
//! Up to [`MOST`] they are a slice of one list made once; past that, made
//! as before.

/// Slots up to which the list made once serves.
const MOST: u32 = 4096;

static ALL: [u32; MOST as usize] = {
    let mut all = [0u32; MOST as usize];
    let mut i = 0;
    while i < MOST as usize {
        all[i] = i as u32;
        i += 1;
    }
    all
};

/// `0..n` as a slice: of [`ALL`] up to [`MOST`], else of `spare` (filled).
pub(super) fn upto(n: u32, spare: &mut Vec<u32>) -> &[u32] {
    if n <= MOST {
        return &ALL[..n as usize];
    }
    spare.clear();
    spare.extend(0..n);
    spare
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upto_is_zero_to_n() {
        let mut spare = Vec::new();
        for n in [0, 1, 2, 63, 64, 65, 4095, 4096, 4097, 9000] {
            let expect: Vec<u32> = (0..n).collect();
            assert_eq!(upto(n, &mut spare), &expect[..], "{n}");
        }
    }
}
