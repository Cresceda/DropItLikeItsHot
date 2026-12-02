//! Sizes of buffers that are made bigger than asked so that the next request
//! of about the same size can reuse them.
//!
//! Rounding up to the next power of two is cheap reuse while buffers are
//! small, and a waste once they are large: a request just past 1 GiB took
//! 2 GiB, nearly twice what it needed, of memory the card or the PC may not
//! have. [`stepped`] doubles up to [`DOUBLING_MOST`] and above that rounds up
//! to whole steps of that size, so a large buffer is at most one step bigger
//! than its request.

/// Above this a size is no longer rounded up to a power of two.
pub(crate) const DOUBLING_MOST: u64 = 16 << 20;

/// The size made for a request of `bytes`, at least `least`: up to
/// [`DOUBLING_MOST`] the next power of two, above it the next whole multiple
/// of [`DOUBLING_MOST`]. Never less than `bytes` (saturating at `u64::MAX`
/// rounded down to a step, for requests that could never be made anyway).
pub(crate) fn stepped(bytes: u64, least: u64) -> u64 {
    let bytes = bytes.max(least).max(1);
    if bytes <= DOUBLING_MOST {
        bytes.next_power_of_two()
    } else {
        bytes.checked_next_multiple_of(DOUBLING_MOST).unwrap_or(u64::MAX / DOUBLING_MOST * DOUBLING_MOST)
    }
}

#[cfg(test)]
mod tests {
    use super::{DOUBLING_MOST, stepped};

    const MIB: u64 = 1 << 20;

    #[test]
    fn sizes_double_up_to_16_mib_then_grow_by_16_mib_steps() {
        assert_eq!(stepped(1, 64 << 10), 64 << 10);
        assert_eq!(stepped(0, 0), 1);
        assert_eq!(stepped((64 << 10) + 1, 64 << 10), 128 << 10);
        assert_eq!(stepped(3 * MIB, 64 << 10), 4 * MIB);
        assert_eq!(stepped(16 * MIB, 0), 16 * MIB);
        assert_eq!(stepped(16 * MIB + 1, 0), 32 * MIB);
        assert_eq!(stepped(33 * MIB, 0), 48 * MIB);
        assert_eq!(stepped(100 * MIB, 0), 112 * MIB);
        // (By powers of two these were 1 GiB and 2 GiB.)
        assert_eq!(stepped(520 * MIB, 0), 528 * MIB);
        assert_eq!(stepped(1025 * MIB, 0), 1040 * MIB);
        // The least size wins over a smaller request, also above the doubling.
        assert_eq!(stepped(MIB, 20 * MIB), 32 * MIB);
    }

    #[test]
    fn a_size_is_never_less_than_asked_and_at_most_one_step_more_above_the_doubling() {
        for bytes in [1, 4095, 5 * MIB, 16 * MIB - 1, 17 * MIB, 999 * MIB + 3, 4096 * MIB + 7] {
            let made = stepped(bytes, 0);
            assert!(made >= bytes, "{bytes}: {made}");
            if bytes > DOUBLING_MOST {
                assert!(made - bytes < DOUBLING_MOST, "{bytes}: {made}");
                assert_eq!(made % DOUBLING_MOST, 0);
            }
        }
        assert!(stepped(u64::MAX, 0) > u64::MAX - DOUBLING_MOST);
    }
}
