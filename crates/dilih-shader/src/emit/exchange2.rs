//! Two values to the other half in one round (`DILIH_EXCHANGE_PAIRS`).
//!
//! A console wave of 64 lanes run as two host waves of 32 gives the other half what it
//! holds through LDS ([`Lower::exchange_halves`]): each half stores its dword, the group
//! meets (a group barrier), both read the two dwords, and the group meets again so that
//! the dwords are written again only after every thread read them. Two group barriers a
//! value.
//!
//! A first-lane read where lanes have left (a guard: the console's waterfall loops over
//! the descriptors lanes pick, one round for each value there is) sends two values that
//! way, one after the other: whether the half has a lane left, and its first lane's
//! value. Four group barriers for each time round each such loop; a program of the
//! title's has 36 such reads (150 barriers), the tiled volumetric light 61 exchanges of
//! which 50 follow another at once. Of the 2,234 exchanges in the 116 programs that take
//! this form, 1,298 follow another without anything between.
//!
//! Both values are known before the first barrier, so both go in one round: the wave
//! has two pairs of dwords, each half stores its two, the group meets, both read the four,
//! the group meets. The same values arrive, by two barriers where there were four.
//!
//! `DILIH_EXCHANGE_PAIRS=1` turns it on. Off by default until a game run has tested it:
//! a round each, as before (and one pair of dwords a wave), and the translation of every
//! program is the one it was.

use super::{Bin, Lower, V};

/// `DILIH_EXCHANGE_PAIRS=1` (off by default). Part of the translation: the shader cache
/// keys on the switch by name (`emit::switch_fingerprint`).
pub(super) fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ON.get() {
        return on;
    }
    // (Tests: off, so the forms other tests check stay those they were written for.)
    if cfg!(test) {
        return false;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_EXCHANGE_PAIRS").is_some_and(|v| v == "1"))
}

#[cfg(test)]
thread_local! {
    /// A test's choice for [`on`], for its thread only.
    pub(in super::super) static TEST_ON: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Rounds that took two values, on this thread.
    pub(in super::super) static TEST_ROUNDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The exchange dwords of a console wave past the program's LDS: two pairs, or one.
pub(super) fn dwords() -> u32 {
    1 << shift()
}

/// [`dwords`] as a shift: a wave's first exchange dword is the wave's number times them.
pub(super) fn shift() -> u32 {
    // (`DILIH_EXCHANGE_ALTERNATE`: two sets of them)
    (if on() { 2 } else { 1 }) + u32::from(super::exchange_alt::on())
}

impl Lower<'_> {
    /// [`Self::exchange_halves`] of `a` and of `b`, which each host wave holds before
    /// either goes: `((lower half's a, upper half's a), (lower half's b, upper half's b))`.
    /// With [`on`], where the halves meet over LDS, in one round.
    pub(super) fn exchange_two(&mut self, at: usize, a: V, b: V) -> ((V, V), (V, V)) {
        let halves = self.exchange.as_ref().map(|e| (e.0, e.1));
        let slot = match halves {
            Some((slot, false)) if on() && !self.local => slot,
            // (no other half, each host wave on its own, or the switch off)
            _ => {
                let x = self.exchange_halves(at, a);
                let y = self.exchange_halves(at, b);
                return (x, y);
            }
        };
        #[cfg(test)]
        TEST_ROUNDS.set(TEST_ROUNDS.get() + 1);
        if super::exchange_alt::on() {
            let r = self.exchange_alternating(at, slot, &[a, b]);
            return (r[0], r[1]);
        }
        // the wave's two pairs: a's, then b's; in each this half's dword, then both
        let pair = self.exchange_pair(slot);
        let cl = self.console_lane();
        let (one, two, three, five) = (
            self.s.m.i32(1),
            self.s.m.i32(2),
            self.s.m.i32(3),
            self.s.m.i32(5),
        );
        let half = self.s.m.bin(at, Bin::LShr, cl, five);
        let second = self.s.m.bin(at, Bin::Add, pair, two);
        let lds = self.s.lds();
        for (first, mine) in [(pair, a), (second, b)] {
            let index = self.s.m.bin(at, Bin::Add, first, half);
            let ptr = self.s.m.element(at, lds, index);
            self.s.m.store(at, ptr, mine);
        }
        self.group_sync(at);
        let (upper_a, upper_b) = (
            self.s.m.bin(at, Bin::Add, pair, one),
            self.s.m.bin(at, Bin::Add, pair, three),
        );
        let [a_lo, a_hi, b_lo, b_hi] = [pair, upper_a, second, upper_b].map(|index| {
            let ptr = self.s.m.element(at, lds, index);
            self.s.m.load(at, ptr)
        });
        // the dwords are written again only after every thread read them
        self.group_sync(at);
        ((a_lo, a_hi), (b_lo, b_hi))
    }
}
