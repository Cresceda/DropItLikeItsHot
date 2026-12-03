//! `ds_bpermute_b32` of a console wave64 program reads lanes of its own 32-lane half only.
//!
//! GFX10 runs a wave64's backward permute as two wave32 ones, one per half: lane n takes the
//! data of lane `((address + offset) / 4) % 32` of the half n is in, and a source lane outside
//! EXEC gives 0, EXEC too being read in that half. (The console's own compilers make a
//! whole-wave permute from two of these and a swap of halves.) Read over all 64 lanes, as the
//! translation did, a lane of one half took the other half's data wherever an address had bit
//! 7 set or differed in it from the lane's own: a program reading lane `63 - n` or `n + 32`
//! saw the wrong neighbour's sample.
//!
//! What follows from it here:
//!
//! - outside the paired form, the lane read is `(address / 4) % 32` in the lane's own half: on
//!   a host of 64-lane waves `| (own lane & 32)`, on a host of 32-lane waves the host wave's
//!   lane of that number, a host wave there holding one console half;
//! - so the permute never needs the other host wave of a console wave: it no longer stops the
//!   form that runs each half as a host wave of its own (`lower.rs`, the `crosses` test), the
//!   form whose two host waves exchange, nor the fold (`crate::fold`), whose low and high
//!   copies each permute one half;
//! - in the paired form each lane of a host thread reads its own half's values.
//!
//! `DILIH_HALF_PERMUTE=0`: across the whole console wave, as before. Part of the translation:
//! the shader cache keys on every `DILIH_*` switch the source reads.

use super::{Bin, Fields, Inst, Lower, Operand, Reg, V, Why};

/// Whether a console wave64 backward permute stays inside its half (`DILIH_HALF_PERMUTE`, on
/// unless `0`).
pub(crate) fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ON.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("DILIH_HALF_PERMUTE")
            .is_none_or(|v| v.to_str().map(str::trim) != Some("0"))
    })
}

#[cfg(test)]
thread_local! {
    /// A test's choice for [`on`], for its thread only.
    pub(crate) static TEST_ON: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

impl Lower<'_> {
    /// `ds_bpermute_b32` outside the paired form: the lane its address names gives its data
    /// register, 0 where that lane is outside EXEC. `dst` is the destination VGPR.
    // shortcut: a source lane that is not at this instruction on the host (it left through a
    // branch, not a guard) is read as the host gives it; the console reads 0.
    pub(super) fn backward_permute(
        &mut self,
        inst: &Inst,
        addr: Option<&Operand>,
        data: &[Operand],
        offset: u32,
        dst: Option<u8>,
        guard: Option<V>,
    ) -> Result<(), Why> {
        self.cross_lane(false)?;
        let halves = on();
        if !halves && self.exchange.as_ref().is_some_and(|e| !e.1) {
            // a console wave of 64 run as two host waves: the lane named may be in the other
            return Err("a lane permute across two host waves");
        }
        let c = self.cur;
        let at = self.vgprs(inst, addr.ok_or("a permute address")?, 1)?[0];
        let x = self.vgprs(inst, data.first().ok_or("a permute source")?, 1)?[0];
        let o = self.s.m.i32(offset);
        let at = self.s.m.bin(c, Bin::Add, at, o);
        let two = self.s.m.i32(2);
        let from = self.s.m.bin(c, Bin::LShr, at, two);
        let src = if halves && self.wave() == 64 {
            // the lane of that number in this lane's half (a host wave of 32 is one half: 0)
            let k31 = self.s.m.i32(31);
            let lane = self.s.m.bin(c, Bin::And, from, k31);
            let me = self.lane_index();
            let k32 = self.s.m.i32(32);
            let half = self.s.m.bin(c, Bin::And, me, k32);
            self.s.m.bin(c, Bin::Or, half, lane)
        } else {
            let last = self.s.m.i32(self.wave() - 1);
            self.s.m.bin(c, Bin::And, from, last)
        };
        let x = match guard {
            Some(g) => {
                let z = self.s.m.i32(0);
                self.s.m.select(c, g, x, z)
            }
            None => x,
        };
        let r = self.read_lane(x, src);
        let reg = dst.ok_or("a permute result")?;
        self.write(inst, Reg::V(reg), r, guard);
        Ok(())
    }

    /// The paired form's `ds_bpermute_b32` (lane n and lane n + 32 are the lower and the upper
    /// lane of host lane n): each lane reads the lane its address names, which gives its data,
    /// or 0 outside EXEC; in its own half ([`on`]), else in either.
    pub(super) fn paired_backward_permute(
        &mut self,
        inst: &Inst,
        b: usize,
        i: usize,
    ) -> Result<(), Why> {
        let Fields::Ds {
            dst: Some(Operand::Vector { reg, .. }),
            addr: Some(addr),
            data,
            offset0,
            offset1,
            ..
        } = &inst.fields
        else {
            return Err("a permute's operands");
        };
        let data = data.first().ok_or("a permute source")?;
        let offset = u32::from(*offset0) | u32::from(*offset1) << 8;
        let c = self.cur;
        let z = self.s.m.i32(0);
        let [(from_lo, x_lo, g_lo), (from_hi, x_hi, g_hi)] = self.both(|l| {
            let at = l.vgprs(inst, addr, 1)?[0];
            let x = l.vgprs(inst, data, 1)?[0];
            let guard = l.guard(b, i)?;
            let (o, two) = (l.s.m.i32(offset), l.s.m.i32(2));
            let at = l.s.m.bin(c, Bin::Add, at, o);
            let from = l.s.m.bin(c, Bin::LShr, at, two);
            let x = match guard {
                Some(g) => l.s.m.select(c, g, x, z),
                None => x,
            };
            Ok((from, x, guard))
        })?;
        let (k31, k32) = (self.s.m.i32(31), self.s.m.i32(32));
        let halves = on();
        let mut read: [V; 2] = [z, z];
        for (n, from) in [from_lo, from_hi].into_iter().enumerate() {
            let host = self.s.m.bin(c, Bin::And, from, k31);
            read[n] = if halves {
                // the lower lane reads lower values, the upper lane upper ones
                self.read_lane(if n == 0 { x_lo } else { x_hi }, host)
            } else {
                let upper = self.s.m.bin(c, Bin::And, from, k32);
                let upper = self.s.m.cmp(c, super::pred::NE, upper, z);
                let (lo, hi) = (self.read_lane(x_lo, host), self.read_lane(x_hi, host));
                self.s.m.select(c, upper, hi, lo)
            };
        }
        let guards = [g_lo, g_hi];
        let reg = *reg;
        self.both(|l| {
            let n = usize::from(l.upper);
            l.write(inst, Reg::V(reg), read[n], guards[n]);
            Ok(())
        })?;
        Ok(())
    }
}
