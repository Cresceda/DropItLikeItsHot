//! (`DILIH_BARRIER_UAV=1`, off unless set; part of the translation, the shader cache keys
//! on it) A group barrier fences UAVs only where a UAV store or atomic can reach it.
//!
//! On the console `s_barrier` comes after the waits that make earlier memory writes
//! visible, so a program that writes UAVs gives every barrier the UAV fence (mode bit 2,
//! `UAVMemoryFence`: a stall on device memory, `MEMBAR.GL` on NVIDIA). A barrier that no UAV
//! write reaches without a fenced barrier between (a groupshared reduction ahead of the
//! program's one output store, the usual form) orders nothing in device memory: it gets
//! `1 | 8` (group sync and groupshared fence) as in a program that writes none.
//!
//! The rule from Tidewalk's `barrier_uav` (CREDITS: jarvixaiassistant-glitch, GPL-3.0-or-later),
//! with two cautions of ours: a program fences no more barriers than before (only those of a
//! program the old rule fenced lose theirs), and a barrier the lowering leaves out (`no_barrier`
//! blocks, instructions the ray-query lifting takes out: `gone`) clears nothing.

use std::collections::HashSet;

use crate::gfx10::Fields;
use crate::ir::{Inst, Program};

/// `DILIH_BARRIER_UAV=1`.
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_BARRIER_UAV").is_some_and(|v| v == "1"))
}

/// Whether `inst` can write or atomically change device memory (a superset of what
/// `writes_uavs` looks at: buffers, images, scalar stores, global and flat memory).
fn is_uav_write(inst: &Inst) -> bool {
    let n = inst.name();
    match inst.fields {
        Fields::Image { .. } | Fields::Buffer { .. } | Fields::Smem { .. } => n.contains("store") || n.contains("atomic"),
        Fields::Flat { .. } => {
            (n.starts_with("global_") && !n.starts_with("global_load_"))
                || (n.starts_with("flat_") && (n.contains("store") || n.contains("atomic")))
        }
        _ => false,
    }
}

/// The barriers of a program that writes UAVs (`writes`) to give the UAV fence, as
/// `(block, instruction)`; `None`: every one (the switch off, or nothing to fence: the
/// caller's `writes` decides as before).
pub(super) fn fences(
    p: &Program,
    writes: bool,
    no_barrier: &HashSet<usize>,
    gone: impl Fn(usize, usize) -> bool,
) -> Option<HashSet<(usize, usize)>> {
    (on() && writes).then(|| needed(p, |b, i| !no_barrier.contains(&b) && !gone(b, i)))
}

/// The barriers (`s_barrier` where `emitted`) that a UAV write reaches along some path of
/// the program without an emitted barrier between.
fn needed(p: &Program, emitted: impl Fn(usize, usize) -> bool) -> HashSet<(usize, usize)> {
    let barrier = |b: usize, i: usize, inst: &Inst| {
        matches!(inst.fields, Fields::Sopp { .. }) && inst.name() == "s_barrier" && emitted(b, i)
    };
    // Whether a block ends with a write not fenced since.
    let walk = |b: usize, mut dirty: bool, mut at: Option<&mut HashSet<(usize, usize)>>| {
        for (i, inst) in p.blocks[b].insts.iter().enumerate() {
            if is_uav_write(inst) {
                dirty = true;
            } else if barrier(b, i, inst) {
                if dirty && let Some(set) = at.as_deref_mut() {
                    set.insert((b, i));
                }
                dirty = false;
            }
        }
        dirty
    };
    let n = p.blocks.len();
    let mut dirty_in = vec![false; n];
    loop {
        let mut changed = false;
        for b in 0..n {
            if walk(b, dirty_in[b], None) {
                for s in p.blocks[b].exit.successors() {
                    if s < n && !dirty_in[s] {
                        dirty_in[s] = true;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    let mut out = HashSet::new();
    for b in 0..n {
        walk(b, dirty_in[b], Some(&mut out));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir;

    const S_BARRIER: u32 = 0xBF8A_0000;
    const S_ENDPGM: u32 = 0xBF81_0000;
    // `buffer_store_dword v0, off, s[0:3], 0`
    const STORE: [u32; 2] = [0xE070_0000, 0x8000_0000];

    fn build(words: &[u32]) -> Program {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        ir::build(&bytes, false, 4).expect("ir::build")
    }

    fn barriers(p: &Program) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (b, blk) in p.blocks.iter().enumerate() {
            for (i, inst) in blk.insts.iter().enumerate() {
                if inst.name() == "s_barrier" {
                    out.push((b, i));
                }
            }
        }
        out
    }

    #[test]
    fn fence_only_after_a_write() {
        let mut w = vec![S_BARRIER];
        w.extend(STORE);
        w.extend([S_BARRIER, S_BARRIER, S_ENDPGM]);
        let p = build(&w);
        let at = barriers(&p);
        let set = needed(&p, |_, _| true);
        assert_eq!(at.len(), 3);
        assert!(!set.contains(&at[0]));
        assert!(set.contains(&at[1]));
        assert!(!set.contains(&at[2]));
    }

    #[test]
    fn a_loop_carries_the_write_back() {
        // `s_mov_b32 s0, 0`, then a loop: barrier, store, branch back.
        let mut w = vec![0xBE80_0380, S_BARRIER];
        w.extend(STORE);
        w.extend([0xBF85_0000 | (-4i16 as u16 as u32), S_ENDPGM]);
        let p = build(&w);
        let at = barriers(&p);
        assert!(needed(&p, |_, _| true).contains(&at[0]), "the back edge must fence");
    }

    #[test]
    fn a_barrier_left_out_clears_nothing() {
        let mut w = STORE.to_vec();
        w.extend([S_BARRIER, S_BARRIER, S_ENDPGM]);
        let p = build(&w);
        let at = barriers(&p);
        let first = at[0];
        let set = needed(&p, |b, i| (b, i) != first);
        assert!(set.contains(&at[1]));
        assert!(!set.contains(&first));
    }

    #[test]
    fn off_or_no_writes_leaves_it_to_the_old_rule() {
        let p = build(&[S_BARRIER, S_ENDPGM]);
        assert!(fences(&p, false, &HashSet::new(), |_, _| false).is_none());
    }
}
