//! (`DILIH_HEAP_PENDING_BITS`, live; `0` off as before, `1` on, `verify`) The heap buffer
//! pass's written slots waiting for a later pass (`BufferSweep::pending`), told apart from new
//! writes by a bit per slot kept from pass to pass.
//!
//! **Why.** With `DILIH_HEAP_WRITTEN_FIRST` (on) every pass made a `HashSet` of all of
//! `pending` to add only the slots not in it already. A pass takes 2,048 written slots and the
//! title writes more, so `pending` stays long: in AO207's profile that set was 7.4 ms a frame of
//! the pass's 13.5 (SipHash, growth, freeing it), and the pass is what a submission whose lists
//! left it out waits for (the turn's "waiting for the submission lock", 1.9-2.4 ms a frame in
//! AO236).
//!
//! **What.** The bits say which slots are in `pending`: a new write is added if its bit is
//! clear, a slot taken out of `pending` clears its bit, one put back sets it. Same slots, same
//! order as the set gave: exact. With the switch off (or after a pass of another kind) the bits
//! are let go of as stale and made again from `pending` at the next pass that uses them.
//! `verify`: the set's way decides; the bits' way is made beside it and differences counted.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_HEAP_PENDING_BITS", mode_of);

/// 0 off, 1 on, 2 verify.
fn mode_of(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        Some("1") => 1,
        Some("verify") => 2,
        _ => 0,
    }
}

/// Since the last line: passes, slots waiting at their start (summed), the most, written
/// slots offered, set inserts left out, verify passes, differences (since the start: kept).
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static DIFFERENCES: AtomicU64 = AtomicU64::new(0);

/// A bit per heap slot: in `pending` or not. `valid`: the bits say what `pending` holds.
#[derive(Default)]
pub(crate) struct Bits {
    words: Vec<u64>,
    valid: bool,
}

impl Bits {
    fn test_and_set(&mut self, slot: u32) -> bool {
        let (word, bit) = ((slot / 64) as usize, 1u64 << (slot % 64));
        if self.words.len() <= word {
            self.words.resize(word + 1, 0);
        }
        let was = self.words[word] & bit != 0;
        self.words[word] |= bit;
        was
    }

    fn clear(&mut self, slot: u32) {
        if let Some(word) = self.words.get_mut((slot / 64) as usize) {
            *word &= !(1u64 << (slot % 64));
        }
    }

    fn rebuild(&mut self, pending: &[u32]) {
        self.words.iter_mut().for_each(|w| *w = 0);
        for &slot in pending {
            self.test_and_set(slot);
        }
        self.valid = true;
    }

    /// The bits no longer follow `pending` (a pass of another kind, or the switch off).
    pub(crate) fn forget(&mut self) {
        self.valid = false;
    }

    /// Slots taken out of `pending`.
    pub(crate) fn taken(&mut self, slots: &[u32]) {
        if self.valid {
            slots.iter().for_each(|&s| self.clear(s));
        }
    }

    /// Slots put back into `pending` (they were taken out before, so none is in it).
    pub(crate) fn put_back(&mut self, slots: &[u32]) {
        if self.valid {
            for &s in slots {
                self.test_and_set(s);
            }
        }
    }

    /// The bits' way of adding `changed` to `pending`: those not in it, in order, once each.
    fn extend(&mut self, pending: &mut Vec<u32>, changed: &[u32]) {
        if !self.valid {
            self.rebuild(pending);
        }
        for &slot in changed {
            if !self.test_and_set(slot) {
                pending.push(slot);
            }
        }
    }
}

/// The set's way, as before.
fn extend_by_set(pending: &mut Vec<u32>, changed: Vec<u32>) {
    let mut known: std::collections::HashSet<u32> = pending.iter().copied().collect();
    pending.extend(changed.into_iter().filter(|slot| known.insert(*slot)));
}

/// `pending.extend(changed not in it)`, by the switch's way.
pub(crate) fn extend(bits: &mut Bits, pending: &mut Vec<u32>, changed: Vec<u32>) {
    let waiting = pending.len() as u64;
    STATS[0].fetch_add(1, Relaxed);
    STATS[1].fetch_add(waiting, Relaxed);
    STATS[2].fetch_max(waiting, Relaxed);
    STATS[3].fetch_add(changed.len() as u64, Relaxed);
    match SWITCH.get() {
        1 => {
            bits.extend(pending, &changed);
            STATS[4].fetch_add(waiting + changed.len() as u64, Relaxed);
        }
        2 => {
            let mut beside = pending.clone();
            bits.extend(&mut beside, &changed);
            extend_by_set(pending, changed);
            STATS[5].fetch_add(1, Relaxed);
            if beside != *pending {
                DIFFERENCES.fetch_add(1, Relaxed);
                // (The bits follow the set's way from here.)
                bits.forget();
            }
        }
        _ => {
            bits.forget();
            extend_by_set(pending, changed);
        }
    }
}

/// The five-second line's text; `None` while no pass ran.
fn line_text(n: [u64; 6], differences: u64, mode: u64) -> Option<String> {
    let [passes, waiting, most, offered, left_out, verified] = n;
    if passes == 0 {
        return None;
    }
    Some(format!(
        "heap buffer passes' written slots waiting (DILIH_HEAP_PENDING_BITS={}: 1 tells new writes by a bit per slot, not a set of \
         all waiting): {passes} passes, {:.0} slots waiting at a pass (most {most}), {:.0} written slots offered a pass; set \
         inserts left out {left_out}; verify: {verified} passes compared, {differences} differences since the start (must be 0)",
        ["0", "1", "verify"][mode.min(2) as usize],
        waiting as f64 / passes as f64,
        offered as f64 / passes as f64,
    ))
}

/// With the five-second lines.
pub(crate) fn line() {
    let n = STATS.each_ref().map(|s| s.swap(0, Relaxed));
    if let Some(text) = line_text(n, DIFFERENCES.load(Relaxed), SWITCH.get()) {
        tracing::info!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pass's mutations of `pending` as `heap_buffer_pass` makes them (written first):
    /// add the new writes, take `take`, put back all past `keep` of what was taken.
    fn pass(bits: &mut Bits, pending: &mut Vec<u32>, changed: Vec<u32>, take: usize, keep: usize, by_bits: bool) -> Vec<u32> {
        if by_bits {
            bits.extend(pending, &changed);
        } else {
            extend_by_set(pending, changed);
        }
        let take = take.min(pending.len());
        let mut taken: Vec<u32> = pending.drain(..take).collect();
        bits.taken(&taken);
        if taken.len() > keep {
            let later = taken.split_off(keep);
            bits.put_back(&later);
            let rest = std::mem::take(pending);
            pending.extend(later);
            pending.extend(rest);
        }
        taken
    }

    #[test]
    fn the_bits_give_the_sets_slots_in_its_order() {
        let (mut bits, mut a, mut b) = (Bits::default(), Vec::new(), Vec::new());
        let mut seed = 7u64;
        for round in 0..300 {
            let changed: Vec<u32> = (0..(round % 50) * 40)
                .map(|_| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    ((seed >> 33) % 5000) as u32
                })
                .collect();
            let x = pass(&mut Bits::default(), &mut a, changed.clone(), 900, 600, false);
            let y = pass(&mut bits, &mut b, changed, 900, 600, true);
            assert_eq!(x, y, "round {round}");
            assert_eq!(a, b, "round {round}");
            // A pass of another kind now and then: the bits are made again from `pending`.
            if round % 37 == 0 {
                bits.forget();
            }
        }
        assert!(!a.is_empty(), "the test keeps a backlog");
    }

    #[test]
    fn off_takes_the_sets_way_and_leaves_the_bits_stale() {
        assert_eq!(mode_of(None), 0);
        assert_eq!(mode_of(Some(" 1")), 1);
        assert_eq!(mode_of(Some("verify")), 2);
        if SWITCH.get() != 0 {
            return;
        }
        let mut bits = Bits { valid: true, ..Bits::default() };
        let mut pending = vec![1, 2];
        extend(&mut bits, &mut pending, vec![2, 5, 5]);
        assert!(!bits.valid);
        assert_eq!(pending, vec![1, 2, 5]);
    }

    #[test]
    fn the_line_is_per_pass_and_quiet_without_passes() {
        assert!(line_text([0; 6], 0, 0).is_none());
        let text = line_text([4, 40_000, 12_000, 8_000, 48_000, 0], 0, 1).unwrap();
        assert!(text.contains("DILIH_HEAP_PENDING_BITS=1"), "{text}");
        assert!(text.contains("4 passes, 10000 slots waiting at a pass (most 12000), 2000 written slots offered"), "{text}");
        assert!(text.contains("0 differences since the start (must be 0)"), "{text}");
        assert!(line_text([1, 0, 0, 0, 0, 1], 0, 2).unwrap().contains("=verify"));
    }
}
