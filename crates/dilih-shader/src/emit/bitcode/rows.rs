//! Constant buffer rows a loop reads at constant indices, read once before the loop
//! (`DILIH_LICM_CBUF`), in modules that write memory too and from blocks of the loop that
//! run only in some rounds. A row of a constant buffer reads the same in every round and
//! every lane, nothing the shader does can change it, and a read past the buffer's end
//! gives 0: reading it before the loop, where the loop's code may not have, is safe. The
//! title's lighting gathers march a ray in a loop and read 125 rows a step behind a branch.
//!
//! The lowering makes a descriptor's handle in the block that first uses it, so a row
//! leaves its loop with the handle and the index arithmetic it is read through, where all
//! of those come from outside the loop (a heap index is clamped to the heap before its
//! handle is made, `shader::heap_handle_at`). Level 2 moves every handle so made, used by
//! rows or not. [`super::opt::HOIST`] (`DILIH_HOIST_LOADS=1`) moves all of this and more:
//! where it runs, this does not.

use std::collections::HashSet;

use super::opt::{Effect, effect};
use super::{Bin, Module, Op, V, for_each_operand};

/// `DILIH_LICM_CBUF`: 0 off; 1 (unset or unreadable) constant rows with the handles and
/// arithmetic they are read through; 2 also every handle. Empty is off. Part of the
/// translation: the shader cache keys on the switch by name (`emit::switch_fingerprint`).
pub(crate) fn licm_cbuf() -> u32 {
    // (Tests: off, so the modules other tests check stay as they were written; this
    // file's tests ask for a level.)
    if cfg!(test) {
        return 0;
    }
    static LEVEL: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| parse_licm_cbuf(std::env::var("DILIH_LICM_CBUF").ok().as_deref()))
}

/// `DILIH_LICM_CBUF`'s value. Pure, for testing.
fn parse_licm_cbuf(value: Option<&str>) -> u32 {
    match value.map(str::trim) {
        None => 1,
        Some("") => 0,
        Some(v) => v.parse::<u32>().map_or(1, |n| n.min(2)),
    }
}

/// The name of the `dx.op` function `i` calls, if it is a call.
fn called<'m>(m: &'m Module, i: u32) -> Option<(&'m str, &'m [V])> {
    let Op::Call(f, args) = &m.insts[i as usize].op else {
        return None;
    };
    let name = m.funcs[*f as usize].name.as_str();
    Some((name.strip_prefix("dx.op.").unwrap_or(name), args.as_slice()))
}

impl Module {
    /// Rounds of [`Self::hoist_by`] over the rows and handles of `level` (see the module's
    /// notes) until nothing moves, four at most. Returns whether anything moved.
    pub(super) fn hoist_constant_rows(&mut self, level: u32) -> bool {
        if level == 0 {
            return false;
        }
        let mut moved = false;
        for _ in 0..4 {
            let chains = self.row_chains(level);
            if chains.is_empty() || !self.hoist_by(|_, i| chains.contains(&i)) {
                break;
            }
            moved = true;
        }
        moved
    }

    /// A read of a constant buffer row at a constant index.
    fn constant_row(&self, i: u32) -> bool {
        called(self, i).is_some_and(|(name, args)| {
            name.starts_with("cbufferLoadLegacy")
                && args.get(2).is_some_and(|&x| self.int_k(x).is_some())
        })
    }

    /// The making of a descriptor handle.
    fn makes_handle(&self, i: u32) -> bool {
        called(self, i).is_some_and(|(name, _)| {
            matches!(
                name,
                "createHandle"
                    | "createHandleFromHeap"
                    | "createHandleFromBinding"
                    | "annotateHandle"
            )
        })
    }

    /// Whether `i` may move with a row it feeds: arithmetic without a division, handles,
    /// constant rows and other calls without an effect that ask no other lane of the quad.
    fn row_link(&self, i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Bin(b, ..) => !matches!(b, Bin::UDiv | Bin::SDiv | Bin::URem),
            Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => true,
            Op::Call(f, _) => {
                let Some((name, _)) = called(self, i) else {
                    return false;
                };
                effect(&self.funcs[*f as usize]) == Effect::Pure
                    && (!name.starts_with("cbufferLoadLegacy") || self.constant_row(i))
                    && !name.starts_with("sample")
                    && !name.starts_with("calculateLOD")
                    && !name.starts_with("deriv")
                    && !name.starts_with("textureGather")
                    && !name.contains("Helper")
            }
            _ => false,
        }
    }

    /// The instructions that may move: the rows (and at level 2 the handles) of reached
    /// blocks, and what they are made of as far as [`Self::row_link`] goes.
    fn row_chains(&self, level: u32) -> HashSet<u32> {
        let reached = self.reached();
        let mut work: Vec<u32> = Vec::new();
        for (b, block) in self.blocks.iter().enumerate() {
            if reached[b] {
                work.extend(
                    block
                        .body
                        .iter()
                        .copied()
                        .filter(|&i| self.constant_row(i) || (level >= 2 && self.makes_handle(i))),
                );
            }
        }
        let mut chains = HashSet::new();
        while let Some(i) = work.pop() {
            if !chains.insert(i) {
                continue;
            }
            for_each_operand(&self.insts[i as usize].op, |v| {
                if let V::Inst(j) = v
                    && self.row_link(j)
                {
                    work.push(j);
                }
            });
        }
        chains
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Attr, Term, pred};
    use super::*;

    /// A loop whose second block runs only in rounds where a buffer read says so; it reads a
    /// row at a constant index and one at the loop's index, through a handle made in that
    /// block, and a raw buffer through another handle made there.
    struct Looped {
        m: Module,
        entry: usize,
        guarded: usize,
        handle: u32,
        row: u32,
        moving: u32,
        other_handle: u32,
    }

    fn looped() -> Looped {
        let mut m = Module::default();
        let (i32t, i1t, void) = (m.int(32), m.int(1), m.void());
        let ret = m.named_struct("dx.types.CBufRet.i32", vec![i32t, i32t, i32t, i32t]);
        let hty = m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
        m.ptr(hty);
        let cty = m.func_ty(ret, vec![i32t, i32t, i32t]);
        m.ptr(cty);
        let bty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(bty);
        let sty = m.func_ty(void, vec![i32t, i32t, i32t]);
        m.ptr(sty);
        let heap = m.function(
            "dx.op.createHandleFromHeap",
            hty,
            Some(Attr::ReadNone),
            false,
        );
        let cb = m.function(
            "dx.op.cbufferLoadLegacy.i32",
            cty,
            Some(Attr::ReadOnly),
            false,
        );
        let load = m.function("dx.op.rawBufferLoad.i32", bty, Some(Attr::ReadOnly), false);
        let store = m.function("dx.op.rawBufferStore.i32", sty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let entry = m.new_block();
        let (head, guarded, latch, exit) =
            (m.new_block(), m.new_block(), m.new_block(), m.new_block());
        let (k0, k1, k3, k4, k5) = (m.i32(0), m.i32(1), m.i32(3), m.i32(4), m.i32(5));
        let (k59, k139, k140, k218) = (m.i32(59), m.i32(139), m.i32(140), m.i32(218));
        let no = m.bool(false);
        m.terminate(entry, Term::Br(head));
        let idx = m.phi(head, i32t);
        let flag = m.call(head, load, vec![k139, k0, idx]);
        let has = m.cmp(head, pred::NE, flag, k0);
        m.terminate(head, Term::CondBr(has, guarded, latch));
        // The heap index: arithmetic of constants (the lowering's comes from user data
        // read in the entry block).
        let at = m.bin(guarded, Bin::Add, k4, k1);
        let handle = m.call(guarded, heap, vec![k218, at, no, no]);
        let row = m.call(guarded, cb, vec![k59, handle, k3]);
        let moving = m.call(guarded, cb, vec![k59, handle, idx]);
        let (a, c) = (m.extract(guarded, row, 1), m.extract(guarded, moving, 0));
        let sum = m.bin(guarded, Bin::Add, a, c);
        let other_handle = m.call(guarded, heap, vec![k218, k5, no, no]);
        let read = m.call(guarded, load, vec![k139, other_handle, idx]);
        let sum = m.bin(guarded, Bin::Add, sum, read);
        m.call(guarded, store, vec![k140, idx, sum]);
        m.terminate(guarded, Term::Br(latch));
        let next = m.bin(latch, Bin::Add, idx, k1);
        let more = m.cmp(latch, pred::IULT, next, k4);
        m.terminate(latch, Term::CondBr(more, head, exit));
        m.set_phi(idx, vec![(k0, entry), (next, latch)]);
        m.terminate(exit, Term::Ret);
        let id = |v: V| match v {
            V::Inst(i) => i,
            _ => panic!("{v:?}"),
        };
        Looped {
            m,
            entry,
            guarded,
            handle: id(handle),
            row: id(row),
            moving: id(moving),
            other_handle: id(other_handle),
        }
    }

    #[test]
    fn a_constant_row_leaves_its_loop_with_its_handle_from_a_block_run_in_some_rounds() {
        let mut l = looped();
        assert!(l.m.hoist_constant_rows(1));
        let (entry, guarded) = (&l.m.blocks[l.entry].body, &l.m.blocks[l.guarded].body);
        assert!(
            entry.contains(&l.handle) && entry.contains(&l.row),
            "the row and its handle before the loop"
        );
        assert!(
            guarded.contains(&l.moving),
            "a row at the loop's index stays"
        );
        assert!(
            guarded.contains(&l.other_handle),
            "a handle no constant row needs stays at level 1"
        );
        l.m.write();
    }

    #[test]
    fn level_two_moves_every_handle_and_level_zero_nothing() {
        let mut l = looped();
        assert!(l.m.hoist_constant_rows(2));
        assert!(
            l.m.blocks[l.entry].body.contains(&l.other_handle),
            "every handle at level 2"
        );
        assert!(l.m.blocks[l.guarded].body.contains(&l.moving));
        let mut l = looped();
        assert!(!l.m.hoist_constant_rows(0));
        assert!(
            l.m.blocks[l.guarded].body.contains(&l.row),
            "off: the row stays"
        );
    }

    #[test]
    fn the_switch_parses_or_takes_level_one() {
        assert_eq!(parse_licm_cbuf(None), 1);
        assert_eq!(parse_licm_cbuf(Some("")), 0);
        assert_eq!(parse_licm_cbuf(Some("0")), 0);
        assert_eq!(parse_licm_cbuf(Some(" 2 ")), 2);
        assert_eq!(parse_licm_cbuf(Some("7")), 2);
        assert_eq!(parse_licm_cbuf(Some("on")), 1);
        assert_eq!(licm_cbuf(), 0, "tests run with it off");
    }
}
