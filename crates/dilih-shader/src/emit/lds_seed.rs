//! LDS accumulators that one thread of the group starts: started by every thread first.
//!
//! The water's tiled light programs (`water_shading:CS_TransmissionVolumetrics_Tiled`,
//! `5dc3b25986622949`, and `_Tiled_LocalLights`, `6f225b641c5b0708`) keep a tile's least and
//! greatest depth in LDS. One thread of the 8x8 group stores the starting values (`u32::MAX`
//! for the least, 0 for the greatest) after the per-pixel early returns, then every thread
//! still running folds its key in with `ds_min_u32` / `ds_max_u32`, no barrier between (the
//! group is one console wave). Where that thread has returned (its pixel holds no water, or
//! nothing to light) nobody starts the tile: the atomics fold into what the LDS held before,
//! another group's tile on the console, anything at all on the host. The lane holding the
//! tile's farthest depth is then found by none, and the tile is left without light: the dark
//! patches `water_light_writers` worked around from the other end.
//!
//! [`seeds`] finds the dwords for which that is everything that happens: every write to the
//! dword stores one constant, and every atomic on it folds with that constant as its identity
//! (`min_u32` with `u32::MAX`, `max_u32`, `add`, `or`, `xor` with 0, ...). Every thread stores
//! the constant there before anything else, then the group meets at a barrier
//! (`Lower::seed_lds`). Nothing the console could see changes: where the program's own store
//! runs it stores the same value again before the dword's first use, and a read that saw the
//! early store in place of a later write of this group would have read memory this group never
//! wrote (undefined). A program with an LDS write or atomic whose address, or a write whose
//! data, is not a constant made in its own block (or with a load into LDS) gets no seeds: what
//! it could touch is not known.
//!
//! `DILIH_LDS_SEED=0` turns it off. Part of the translation: the shader cache keys on every
//! `DILIH_*` switch the source reads.

use std::collections::BTreeMap;

use super::{EXEC, Fields, Inst, Lower, Operand, Program, Reg, StageIo, Value};

/// Whether the seeds are stored (`DILIH_LDS_SEED`, on unless `0`).
pub(crate) fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ON.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("DILIH_LDS_SEED").is_none_or(|v| v.to_str().map(str::trim) != Some("0"))
    })
}

#[cfg(test)]
thread_local! {
    /// A test's choice for [`on`], for its thread only.
    pub(crate) static TEST_ON: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// The value an LDS dword starts with for the atomic `name` to fold into it; `None` for an
/// operation that is no such fold.
fn identity(name: &str) -> Option<u32> {
    Some(match name.strip_suffix("_rtn").unwrap_or(name) {
        "ds_min_u32" | "ds_and_b32" => u32::MAX,
        "ds_max_u32" | "ds_add_u32" | "ds_or_b32" | "ds_xor_b32" => 0,
        "ds_min_i32" => 0x7FFF_FFFF,
        "ds_max_i32" => 0x8000_0000,
        _ => return None,
    })
}

/// The constant VGPR value `x` holds at instruction `i` of `insts`: what a plain `v_mov_b32`
/// earlier in the block gave it, EXEC unchanged since (so in every lane that runs `i`).
fn constant(insts: &[Inst], i: usize, x: Value) -> Option<u32> {
    let d = insts[..i]
        .iter()
        .rposition(|j| j.writes.iter().any(|w| w.1 == x))?;
    let Fields::Valu(f) = &insts[d].fields else {
        return None;
    };
    let plain = insts[d].name() == "v_mov_b32"
        && f.abs == 0
        && f.neg == 0
        && !f.clamp
        && f.omod == 0
        && f.opsel == 0
        && f.sdwa.is_none()
        && f.dpp.is_none()
        && insts[d + 1..i]
            .iter()
            .all(|j| j.write(Reg::S(EXEC)).is_none() && j.write(Reg::S(EXEC + 1)).is_none());
    if !plain {
        return None;
    }
    match f.src.first()? {
        Operand::Const(c) => crate::resource::inline(*c),
        Operand::Literal(k) => Some(*k),
        _ => None,
    }
}

/// The constant in VGPR operand `o` of instruction `i`.
fn operand(insts: &[Inst], i: usize, o: Option<&Operand>) -> Option<u32> {
    let &Operand::Vector { reg, .. } = o? else {
        return None;
    };
    constant(insts, i, insts[i].read(Reg::V(reg))?)
}

/// The LDS dwords below `dwords` (the program's own) that the program starts for folding,
/// with their starting values, in rising order. See the module's text.
pub(crate) fn seeds(p: &Program, dwords: u32) -> Vec<(u32, u32)> {
    // per dword: the values stored, the identities of the atomics
    let mut stores: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut atomics: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for block in &p.blocks {
        let insts = &block.insts;
        for (i, inst) in insts.iter().enumerate() {
            let name = inst.name();
            let (addr, data, offset0, offset1) = match &inst.fields {
                // a load into LDS: where it lands is not known here
                Fields::Buffer { lds: true, .. } | Fields::Flat { lds: true, .. } => {
                    return Vec::new();
                }
                Fields::Ds {
                    addr,
                    data,
                    offset0,
                    offset1,
                    gds,
                    ..
                } => {
                    if *gds
                        || name.starts_with("ds_swizzle")
                        || name.contains("permute")
                        || name.starts_with("ds_read")
                        || name == "ds_nop"
                    {
                        continue;
                    }
                    (addr, data, *offset0, *offset1)
                }
                _ => continue,
            };
            let Some(base) = operand(insts, i, addr.as_ref()) else {
                return Vec::new();
            };
            let single = u32::from(offset0) | u32::from(offset1) << 8;
            let dword = |bytes: u32| base.wrapping_add(bytes) / 4;
            match name {
                "ds_write_b32" | "ds_write2_b32" => {
                    let at: &[u32] = if name == "ds_write_b32" {
                        &[single]
                    } else {
                        &[u32::from(offset0) * 4, u32::from(offset1) * 4]
                    };
                    for (n, &bytes) in at.iter().enumerate() {
                        let Some(k) = operand(insts, i, data.get(n)) else {
                            return Vec::new();
                        };
                        stores.entry(dword(bytes)).or_default().push(k);
                    }
                }
                _ => {
                    let Some(id) = identity(name) else {
                        return Vec::new();
                    };
                    atomics.entry(dword(single)).or_default().push(id);
                }
            }
        }
    }
    stores
        .into_iter()
        .filter_map(|(dword, values)| {
            let k = values[0];
            let ids = atomics.get(&dword)?;
            (dword < dwords && values.iter().all(|&v| v == k) && ids.iter().all(|&v| v == k))
                .then_some((dword, k))
        })
        .collect()
}

impl Lower<'_> {
    /// A compute program's [`seeds`]: stored with their starting values by every thread at
    /// the very start, then a group barrier (not for a group of one host wave). Every thread
    /// of the group is still there, before any other LDS access, so the dwords hold their
    /// starting value whether or not the thread that stores them in the program gets there.
    pub(super) fn seed_lds(&mut self) {
        let StageIo::Cs(cs) = self.x.native.io else {
            return;
        };
        if self.s.mesh.is_some() || self.s.lds_dwords == 0 || !on() {
            return;
        }
        let seeds = seeds(self.x.p, (cs.lds_bytes() / 4).min(self.s.lds_dwords));
        if seeds.is_empty() {
            return;
        }
        let e = self.s.entry;
        let lds = self.s.lds();
        for (dword, value) in seeds {
            let (at, k) = (self.s.m.i32(dword), self.s.m.i32(value));
            let ptr = self.s.m.element(e, lds, at);
            self.s.m.store(e, ptr, k);
        }
        if cs.threads.iter().product::<u32>() > 32 {
            self.group_sync(e);
        }
    }
}
