//! One group barrier an exchange where exchanges follow each other (`DILIH_EXCHANGE_ALTERNATE`).
//!
//! A console wave of 64 lanes run as two host waves of 32 gives the other half what it holds
//! through LDS ([`Lower::exchange_halves`], [`Lower::exchange_two`]): each half stores, the
//! group meets, both read, and the group meets again so that the dwords are written again
//! only after every thread read them. The tiled cascade shadows
//! (`CS_ShadowRenderTiledCascadesCB`, 0.9 ms a frame in AO259) make 53 exchanges, 106 group
//! barriers, where the console's program has none; 31 of the exchanges follow another in the
//! same block.
//!
//! With the switch each console wave has two sets of exchange dwords and an exchange uses
//! the set the last one did not. The closing meeting of an exchange is left out where the
//! next exchange follows in the same block with no group barrier between: that set is
//! written again only by the exchange after the next, which every thread reaches past the
//! next one's meeting, and so after reading it. The last exchange of a block keeps its
//! closing meeting, so what comes after is ordered as before. A run of n exchanges in a
//! block meets n + 1 times where it met 2n times. The same values arrive.
//!
//! Off by default (a translation switch: the shader cache keys on it by name,
//! `emit::switch_fingerprint`); off, every program translates as before.

use super::{Attr, Bin, Lower, V, meeting_mode};

/// `DILIH_EXCHANGE_ALTERNATE=1` (off by default).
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
    *ON.get_or_init(|| std::env::var_os("DILIH_EXCHANGE_ALTERNATE").is_some_and(|v| v == "1"))
}

#[cfg(test)]
thread_local! {
    /// A test's choice for [`on`], for its thread only.
    pub(in super::super) static TEST_ON: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

impl Lower<'_> {
    /// The LDS round of an exchange with [`on`]: `values`, each the same in every lane of the
    /// host wave, to both halves of the console wave from the exchange dwords past `slot`;
    /// per value `(lower half's, upper half's)`.
    pub(super) fn exchange_alternating(
        &mut self,
        at: usize,
        slot: u32,
        values: &[V],
    ) -> Vec<(V, V)> {
        let set = self.alt.map_or(0, |(_, _, set)| set ^ 1);
        if let Some((block, closing, _)) = self.alt.take()
            && block == at
        {
            self.s.m.drop_last_call(block, closing);
        }
        let pair = self.exchange_pair(slot);
        // (a set is half the console wave's exchange dwords)
        let offset = self.s.m.i32(super::exchange2::dwords() / 2 * set);
        let base = self.s.m.bin(at, Bin::Add, pair, offset);
        let cl = self.console_lane();
        let five = self.s.m.i32(5);
        let half = self.s.m.bin(at, Bin::LShr, cl, five);
        let lds = self.s.lds();
        let firsts: Vec<V> = (0..values.len() as u32)
            .map(|k| {
                let k = self.s.m.i32(2 * k);
                self.s.m.bin(at, Bin::Add, base, k)
            })
            .collect();
        for (&first, &mine) in firsts.iter().zip(values) {
            let index = self.s.m.bin(at, Bin::Add, first, half);
            let ptr = self.s.m.element(at, lds, index);
            self.s.m.store(at, ptr, mine);
        }
        self.group_sync(at);
        let one = self.s.m.i32(1);
        let out = firsts
            .iter()
            .map(|&first| {
                let upper = self.s.m.bin(at, Bin::Add, first, one);
                let (p0, p1) = (
                    self.s.m.element(at, lds, first),
                    self.s.m.element(at, lds, upper),
                );
                (self.s.m.load(at, p0), self.s.m.load(at, p1))
            })
            .collect();
        // the closing meeting, left out if the next exchange follows in this block
        self.note_meeting(at, meeting_mode());
        let mode = self.s.m.i32(meeting_mode());
        let void = self.s.t.void;
        let closing = self
            .s
            .op(at, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
        self.alt = Some((at, closing, set));
        out
    }
}
