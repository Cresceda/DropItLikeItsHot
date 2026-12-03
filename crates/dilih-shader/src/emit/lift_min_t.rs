//! `DILIH_HW_RT_MIN_T=1` (off by default, under test): a callback accumulator that holds the
//! least candidate distance seen ([`is_min_t`]) leaves its lifted loop only if it is nearer than
//! the committed hit; otherwise it leaves with its value from before the loop.
//!
//! Why: the console's walk visits the nearest boxes first and prunes everything past the hit it
//! has committed, so a running minimum of candidate distances ends up as the least over the
//! candidates in front of the final hit. A DXR ray query hands over every candidate nearer than
//! the hit committed *so far*, in an order of its own: a candidate behind the final hit can come
//! before that hit is committed and lower the minimum. Programs that compare such a minimum
//! with tolerances (interior tests: nearest front face against nearest committed back face)
//! then answer by the host's order, and interiors flicker. Taken only below the final
//! `CommittedRayT`, the minimum is the same in any order: if it is at or past the final hit,
//! no candidate in front of the hit was seen and the loop's starting value is what the
//! console's pruned walk leaves.
//!
//! Part of the translation: the shader cache keys every `DILIH_*` name in this crate.

use std::collections::HashSet;

use super::{Callback, Fields, IrIndex, callback_sites, read_op};
use crate::ir::Value;

/// Whether `DILIH_HW_RT_MIN_T=1`.
pub(super) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_HW_RT_MIN_T").is_ok_and(|v| v.trim() == "1"))
}

/// Whether the callback accumulator with header PHI `hp` (in-loop copies `old`, value out of
/// the callback `next_val`) is a running minimum of candidate distances.
///
/// Every value it can take must be its old value, the candidate's `t`, or a `v_min_f32` of
/// those, reached through plain `v_mov_b32` / `v_cndmask_b32` (no input or output modifiers,
/// no SDWA or DPP) and PHIs inside the loop. Then either a `v_min_f32` is among them, or the
/// callback compares `t < acc` (`v_cmp[x]_lt_f32 t, acc` or `v_cmp[x]_gt_f32 acc, t`), the
/// guard of an `acc = t`.
pub(super) fn is_min_t(
    ir: &IrIndex<'_>,
    hp: Value,
    old: &[Value],
    next_val: Value,
    cb: &Callback,
    loop_blocks: &HashSet<usize>,
) -> bool {
    let is_old = |v: Value| v == hp || old.contains(&v);
    // `t` and its plain copies.
    let mut t_copies: HashSet<Value> = HashSet::from([cb.cand_t]);
    let mut reaches_t = false;
    let mut has_min = false;
    let mut seen = HashSet::new();
    let mut stack = vec![next_val];
    while let Some(v) = stack.pop() {
        if !seen.insert(v) || is_old(v) {
            continue;
        }
        if v == cb.cand_t {
            reaches_t = true;
            continue;
        }
        if let Some(&site) = ir.def_inst.get(&v) {
            if !loop_blocks.contains(&site.0) {
                return false;
            }
            let inst = ir.inst(site);
            let Fields::Valu(f) = &inst.fields else {
                return false;
            };
            let plain = f.neg == 0 && f.abs == 0 && !f.clamp && f.omod == 0 && f.sdwa.is_none() && f.dpp.is_none();
            if !plain {
                return false;
            }
            let name = inst.name();
            let inputs = match name {
                "v_mov_b32" => 1,
                "v_cndmask_b32" => 2,
                "v_min_f32" => {
                    has_min = true;
                    2
                }
                _ => return false,
            };
            if f.src.len() < inputs {
                return false;
            }
            for op in &f.src[..inputs] {
                let Some(x) = read_op(inst, op) else {
                    return false;
                };
                if name == "v_mov_b32" && x == cb.cand_t {
                    t_copies.insert(v);
                }
                stack.push(x);
            }
        } else if let Some(&(block, at)) = ir.def_phi.get(&v) {
            if !loop_blocks.contains(&block) {
                return false;
            }
            stack.extend(ir.p.blocks[block].phis[at].args.iter().copied());
        } else {
            return false;
        }
    }
    if !reaches_t {
        return false;
    }
    if has_min {
        return true;
    }
    callback_sites(ir.p, cb).into_iter().any(|site| {
        let inst = ir.inst(site);
        let Fields::Valu(f) = &inst.fields else {
            return false;
        };
        if f.neg != 0 || f.abs != 0 || f.src.len() < 2 {
            return false;
        }
        let (Some(a), Some(b)) = (read_op(inst, &f.src[0]), read_op(inst, &f.src[1])) else {
            return false;
        };
        match inst.name() {
            "v_cmp_lt_f32" | "v_cmpx_lt_f32" => t_copies.contains(&a) && is_old(b),
            "v_cmp_gt_f32" | "v_cmpx_gt_f32" => is_old(a) && t_copies.contains(&b),
            _ => false,
        }
    })
}

#[cfg(test)]
mod tests {
    /// The switch is one the shader cache keys on (every `DILIH_*` literal of this crate).
    #[test]
    fn the_min_t_switch_is_keyed() {
        assert!(env!("DILIH_SHADER_SWITCHES").split(',').any(|s| s == "DILIH_HW_RT_MIN_T"));
    }
}
