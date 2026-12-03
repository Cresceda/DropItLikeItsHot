//! The BLAS budget counts what a structure takes of the card, not what was asked for it
//! (`DILIH_BLAS_REAL_BYTES=1`; off by default, until a game run has tested it: the bytes
//! asked, as before).
//!
//! Every structure is a buffer of its own, and the host gives a buffer whole 64 KiB
//! (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`), whatever its width: a BLAS of 5 KiB takes
//! 64, one of 70 KiB takes 128. The budget's ledger added up the widths (run AO15a: 491 MB in
//! 4,773 BLASes, 105 KiB each on average), so the card held a quarter to a third more than
//! the budget said, some 32 KiB a BLAS and more for the small ones: on an 8 GB card, whose
//! budget is 448 MB, that is 110 to 140 MB past it that nothing evicted. (Worked out from the
//! sizes, not measured on such a card.)
//!
//! With the switch the ledger, the eviction's total and the lines count each structure by
//! the 64 KiB it takes, so the budget is the card's memory again: the least recently named
//! BLASes go at the budget, as before, only by the true count.
//!
//! shortcut: the structures still have a buffer each. Cutting them from shared buffers at
//! their 256-byte alignment would give the rounding itself back (the lists, the top levels'
//! holds and the eviction would have to hold a piece, not a buffer).

/// What the host gives a buffer in.
const GRANULE: u64 = 64 << 10;

/// `DILIH_BLAS_REAL_BYTES=1` (off by default).
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("DILIH_BLAS_REAL_BYTES"))
}

/// The bytes of the card a structure buffer of `size` bytes takes, when counted so (`real`).
pub(crate) fn card_bytes_of(size: u64, real: bool) -> u64 {
    if real { size.max(1).next_multiple_of(GRANULE) } else { size }
}

/// [`card_bytes_of`] by the switch.
pub(super) fn card_bytes(size: u64) -> u64 {
    card_bytes_of(size, on())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_structure_takes_whole_granules_of_the_card() {
        assert_eq!(card_bytes_of(5 << 10, true), 64 << 10);
        assert_eq!(card_bytes_of(64 << 10, true), 64 << 10);
        assert_eq!(card_bytes_of((64 << 10) + 256, true), 128 << 10);
        assert_eq!(card_bytes_of(0, true), 64 << 10);
        // A top level's 4 MiB is whole already.
        assert_eq!(card_bytes_of(4 << 20, true), 4 << 20);
        // Off: the bytes asked for, as before.
        assert_eq!(card_bytes_of(5 << 10, false), 5 << 10);
        assert_eq!(card_bytes_of(0, false), 0);
    }

    /// About run AO15a's figures: 4,773 BLASes of 103 KiB each count as 128 KiB each.
    #[test]
    fn the_runs_blases_count_a_quarter_more() {
        let asked: u64 = 4_773 * (103 << 10);
        let real: u64 = (0..4_773).map(|_| card_bytes_of(103 << 10, true)).sum();
        assert_eq!(asked >> 20, 480);
        assert_eq!(real >> 20, 596);
    }
}
