//! [`super::UNIFORM`] (`DILIH_FIRST_UNIFORM=1`; off by default until a game run has tested
//! it): a first-lane read of a value that every lane computes alike gives the lane's own.
//!
//! The console's compiler keeps data the whole wave shares in vector registers and takes
//! it out with `v_readfirstlane_b32`: the meshlet's number (the group times its size),
//! words of constant buffers, what a buffer holds at a place made of those. The lowering
//! writes `WaveReadLaneFirst` for each, a cross-lane operation; every mesh program of the
//! title has four to eight, and they are its only ones.
//!
//! A value is the same in every lane, whenever it is computed, when it is made of
//! constants, constant buffers, the thread group's number, reads through shader resource
//! views at such places, and arithmetic on such values; and a join of such values where
//! every branch between the block that dominates it and the join goes by such a value
//! (not in a loop's header: what goes round a loop is another value each time). The first
//! lane's copy of it is then the lane's own, so the read is left out. What it read stays:
//! the same value arrives without asking another lane.
//!
//! Not taken as alike: inputs (a thread's index, interpolated values), anything read
//! through a view shaders write, group-shared memory, samples (they ask the quad's other
//! lanes), results of other wave operations.

use super::super::{Module, Op, Term, V};
use super::{Effect, Tree, effect, map_operands, resolve};

/// `DILIH_FIRST_UNIFORM=1` (off by default). Part of the translation: the shader cache keys
/// on the switch by name (`emit::switch_fingerprint`), and on the passes.
pub(crate) fn on() -> bool {
    // (Tests: off, so the forms other tests check stay those they were written for; this
    // file's tests ask for the pass by its bit.)
    if cfg!(test) {
        return false;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_FIRST_UNIFORM").is_some_and(|v| v == "1"))
}

/// The `dx.op` calls without an effect whose result is their arguments' alone, in every
/// lane: arithmetic, conversions, handles, constant buffers, and the thread group's number
/// (a host wave holds threads of one group). Inputs are not (a thread's index, a pixel's
/// place), though they too have no effect.
fn of_its_arguments(name: &str) -> bool {
    const ALIKE: [&str; 17] = [
        "unary.",
        "unaryBits.",
        "binary.",
        "binaryWithCarry.",
        "binaryWithTwoOuts.",
        "tertiary.",
        "quaternary.",
        "dot2.",
        "dot3.",
        "dot4.",
        "legacyF32ToF16",
        "legacyF16ToF32",
        "isSpecialFloat.",
        "createHandleFromBinding",
        "createHandleFromHeap",
        "annotateHandle",
        "groupId.",
    ];
    ALIKE.iter().any(|p| name.starts_with(p)) || name.starts_with("cbufferLoadLegacy.")
}

impl Module {
    /// [`super::UNIFORM`]. Returns whether a read was left out (its result unread: for
    /// [`super::DEAD`] to drop).
    pub(super) fn own_lanes_of_alike(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let n = self.blocks.len();
        let mut idom = vec![usize::MAX; n];
        for (b, kids) in tree.children.iter().enumerate() {
            for &k in kids {
                idom[k] = b;
            }
        }
        let mut alike = vec![false; self.insts.len()];
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut changed = false;
        for &b in &tree.order {
            // (asked only of blocks that join)
            let joined = !self.blocks[b].phis.is_empty()
                && self.joined_alike(&tree, &idom, &alike, &repl, b);
            for &p in &self.blocks[b].phis {
                let Op::Phi(incoming) = &self.insts[p as usize].op else {
                    continue;
                };
                alike[p as usize] = joined
                    && incoming
                        .iter()
                        .all(|&(v, _)| is_alike(&alike, resolve(&repl, v)));
            }
            for &i in &self.blocks[b].body {
                let same = |v: V| is_alike(&alike, resolve(&repl, v));
                let (is, own) = match &self.insts[i as usize].op {
                    Op::Bin(_, x, y) | Op::Cmp(_, x, y) => (same(*x) && same(*y), None),
                    Op::Cast(_, x) | Op::Extract(x, _) => (same(*x), None),
                    Op::Select(c, x, y) => (same(*c) && same(*x) && same(*y), None),
                    Op::Call(f, args) => {
                        let func = &self.funcs[*f as usize];
                        let name = func.name.strip_prefix("dx.op.").unwrap_or(&func.name);
                        // (the first argument is the operation's number)
                        let all = args.iter().all(|&a| same(a));
                        match effect(func) {
                            Effect::Pure => (all && of_its_arguments(name), None),
                            // A place no store of the module reaches.
                            Effect::Reads => {
                                let read = name.starts_with("rawBufferLoad.")
                                    || name.starts_with("bufferLoad.")
                                    || name.starts_with("textureLoad.");
                                (
                                    all && read
                                        && args
                                            .get(1)
                                            .is_some_and(|&h| self.srv_handle(resolve(&repl, h))),
                                    None,
                                )
                            }
                            // The first lane's copy of a value every lane holds alike. (Not a
                            // read of a lane by its number: that lane need not be one that runs
                            // here, and what it holds then is not said.)
                            Effect::Lanes if name.starts_with("waveReadLaneFirst.") => {
                                match args.get(1) {
                                    Some(&x) if same(x) => (true, Some(resolve(&repl, x))),
                                    _ => (false, None),
                                }
                            }
                            _ => (false, None),
                        }
                    }
                    // (joins are with the block's; memory is another thread's to change)
                    _ => (false, None),
                };
                alike[i as usize] = is;
                if let Some(own) = own {
                    repl[i as usize] = Some(own);
                    changed = true;
                }
            }
        }
        if !changed {
            return false;
        }
        for blk in &mut self.blocks {
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    /// Whether every lane that reaches block `b` came the same way from the block that
    /// dominates it: each branch between the two goes by a value every lane holds alike,
    /// and `b` heads no loop.
    fn joined_alike(
        &self,
        tree: &Tree,
        idom: &[usize],
        alike: &[bool],
        repl: &[Option<V>],
        b: usize,
    ) -> bool {
        let top = idom[b];
        if top == usize::MAX {
            return false;
        }
        let mut seen = vec![false; self.blocks.len()];
        let mut todo: Vec<usize> = tree.preds[b].clone();
        while let Some(q) = todo.pop() {
            if q == b {
                // a way back to it: a loop's header
                return false;
            }
            if std::mem::replace(&mut seen[q], true) {
                continue;
            }
            if let Some(Term::CondBr(c, ..)) = self.blocks[q].term
                && !is_alike(alike, resolve(repl, c))
            {
                return false;
            }
            if q != top {
                todo.extend(&tree.preds[q]);
            }
        }
        true
    }
}

/// Whether `v` is the same in every lane: a constant, or an instruction found so.
fn is_alike(alike: &[bool], v: V) -> bool {
    match v {
        V::Const(_) => true,
        V::Inst(i) => alike[i as usize],
        V::Global(_) | V::Func(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, pred};
    use super::super::{DEAD, UNIFORM};
    use super::*;

    /// `main` with one block, and the calls the tests use: a first-lane read, a constant
    /// buffer's word, the group's number, a thread's index and a store.
    struct Kit {
        m: Module,
        b: usize,
        first: V,
        word: V,
        group: V,
        thread: V,
        store: V,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let first = m.function(
            "dx.op.waveReadLaneFirst.i32",
            fty,
            Some(Attr::NoUnwind),
            false,
        );
        let word = m.function(
            "dx.op.cbufferLoadLegacy.i32",
            fty,
            Some(Attr::ReadOnly),
            false,
        );
        let group = m.function("dx.op.groupId.i32", fty, Some(Attr::ReadNone), false);
        let thread = m.function(
            "dx.op.threadIdInGroup.i32",
            fty,
            Some(Attr::ReadNone),
            false,
        );
        let store = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit {
            m,
            b,
            first,
            word,
            group,
            thread,
            store,
        }
    }

    /// The first-lane reads left in the module's reached blocks.
    fn reads(m: &Module) -> usize {
        m.blocks
            .iter()
            .flat_map(|b| &b.body)
            .filter(|&&i| matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name.starts_with("dx.op.waveReadLaneFirst")))
            .count()
    }

    /// What the stores of block `b` are given.
    fn stored(m: &Module, b: usize) -> Vec<Vec<V>> {
        m.blocks[b]
            .body
            .iter()
            .filter_map(|&i| match &m.insts[i as usize].op {
                Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.bufferStore.i32" => {
                    Some(args.clone())
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_first_lane_read_of_what_every_lane_holds_alike_is_the_lanes_own() {
        let Kit {
            mut m,
            b,
            first,
            word,
            group,
            store,
            ..
        } = kit();
        let (zero, one, seven) = (m.i32(0), m.i32(1), m.i32(7));
        // a constant buffer's word, the group's number, and arithmetic on them
        let w = m.call(b, word, vec![one, zero]);
        let g = m.call(b, group, vec![one, zero]);
        let sum = m.bin(b, Bin::Add, w, g);
        let scaled = m.bin(b, Bin::Shl, sum, seven);
        let read = m.call(b, first, vec![one, scaled]);
        // a chain: a read of what an earlier read made
        let more = m.bin(b, Bin::Add, read, one);
        let again = m.call(b, first, vec![one, more]);
        m.call(b, store, vec![again, read]);
        m.terminate(b, Term::Ret);
        m.optimise(UNIFORM | DEAD);
        assert_eq!(reads(&m), 0);
        let V::Inst(more_i) = more else { panic!() };
        assert!(
            matches!(m.insts[more_i as usize].op, Op::Bin(Bin::Add, x, _) if x == scaled),
            "the sum reads the value itself"
        );
        assert_eq!(stored(&m, b), [vec![more, scaled]]);
        m.write();
    }

    #[test]
    fn a_first_lane_read_of_a_lanes_own_value_stays() {
        let Kit {
            mut m,
            b,
            first,
            word,
            thread,
            store,
            ..
        } = kit();
        let (zero, one) = (m.i32(0), m.i32(1));
        // a thread's index is its own; so is what is made of it
        let t = m.call(b, thread, vec![one, zero]);
        let w = m.call(b, word, vec![one, zero]);
        let mixed = m.bin(b, Bin::Add, w, t);
        let of_thread = m.call(b, first, vec![one, t]);
        let of_mixed = m.call(b, first, vec![one, mixed]);
        // and what a first-lane read of such a value gives is not taken as alike either
        let on = m.bin(b, Bin::Add, of_mixed, one);
        let of_read = m.call(b, first, vec![one, on]);
        m.call(b, store, vec![of_thread, of_read]);
        m.terminate(b, Term::Ret);
        m.optimise(UNIFORM | DEAD);
        assert_eq!(reads(&m), 3);
        assert_eq!(stored(&m, b), [vec![of_thread, of_read]]);
        m.write();
    }

    /// A value joined from two ways: `uniform` is whether the branch goes by a constant
    /// buffer's word (every lane the same way) or by the thread's index.
    fn joined(uniform: bool) -> (Module, usize) {
        let Kit {
            mut m,
            b,
            first,
            word,
            thread,
            store,
            ..
        } = kit();
        let i32t = m.int(32);
        let (zero, one, two) = (m.i32(0), m.i32(1), m.i32(2));
        let w = m.call(b, word, vec![one, zero]);
        let t = m.call(b, thread, vec![one, zero]);
        let by = if uniform { w } else { t };
        let c = m.cmp(b, pred::IULT, by, two);
        let (then, other, join) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(b, Term::CondBr(c, then, other));
        let x = m.bin(then, Bin::Add, w, one);
        m.terminate(then, Term::Br(join));
        let y = m.bin(other, Bin::Add, w, two);
        m.terminate(other, Term::Br(join));
        let j = m.phi(join, i32t);
        m.set_phi(j, vec![(x, then), (y, other)]);
        let read = m.call(join, first, vec![one, j]);
        m.call(join, store, vec![read, one]);
        m.terminate(join, Term::Ret);
        m.optimise(UNIFORM | DEAD);
        m.write();
        (m, join)
    }

    #[test]
    fn a_join_is_alike_where_every_lane_comes_the_same_way() {
        let (m, join) = joined(true);
        assert_eq!(reads(&m), 0, "the branch goes by a value every lane holds");
        assert!(
            matches!(stored(&m, join)[0][0], V::Inst(j) if matches!(m.insts[j as usize].op, Op::Phi(_))),
            "the join itself is stored"
        );
        let (m, _) = joined(false);
        assert_eq!(reads(&m), 1, "lanes come to the join by two ways");
    }

    #[test]
    fn what_goes_round_a_loop_is_not_alike() {
        let Kit {
            mut m,
            b,
            first,
            word,
            store,
            ..
        } = kit();
        let i32t = m.int(32);
        let (zero, one) = (m.i32(0), m.i32(1));
        let w = m.call(b, word, vec![one, zero]);
        let (head, exit) = (m.new_block(), m.new_block());
        m.terminate(b, Term::Br(head));
        let i = m.phi(head, i32t);
        // the counter's first lane (lanes may be in other rounds), and the word's
        let of_counter = m.call(head, first, vec![one, i]);
        let of_word = m.call(head, first, vec![one, w]);
        m.call(head, store, vec![of_counter, of_word]);
        let next = m.bin(head, Bin::Add, i, one);
        m.set_phi(i, vec![(zero, b), (next, head)]);
        let more = m.cmp(head, pred::IULT, next, w);
        m.terminate(head, Term::CondBr(more, head, exit));
        m.terminate(exit, Term::Ret);
        m.optimise(UNIFORM | DEAD);
        assert_eq!(reads(&m), 1, "the counter's");
        assert_eq!(stored(&m, head), [vec![of_counter, w]]);
        m.write();
    }
}
