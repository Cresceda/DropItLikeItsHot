//! [`super::ZEROS`] (`DILIH_ZERO_UNSEEN=1`; off by default until a game run has tested it):
//! the legacy product's test for a zero factor left out, or asked of one factor, where
//! nothing can tell which zero the product gives.
//!
//! The console's `v_mul_legacy_f32` gives +0 where a factor is 0, whatever the other is.
//! A plain product differs from it in two ways only: where one factor is 0 and the other
//! an infinity or no number (no number in place of +0), and where one factor is 0 and the
//! other a number of the other sign (-0 in place of +0). With the hardware's zero kept
//! ([`super::super::super::rdna::ZERO_SIGN`], the default on every host) the lowering
//! writes `select(min(|a|, |b|) == 0, +0, a * b)` for every one of them: five
//! instructions beside the product, for the title's most common float operation (12 % of
//! the console instructions of the programs a frame of the deck runs longest, so a fifth
//! of everything those programs' host modules hold).
//!
//! Here a product's zero is *unseen* when every use of the product gives the same result
//! for -0 as for +0, or a result that differs by the sign of a zero alone and is itself
//! unseen: comparisons, absolute values, conversions to integers, the cosine, the
//! exponential, a value's product with itself and the coordinates (offsets, level, compare
//! value) of a sample or gather of a texture that is no cube do not tell the zeros apart; sums, differences, products, quotients (as
//! the dividend), multiply-adds, minima, maxima, saturations, roots, roundings, selects,
//! joins and bit casts hand the zero on with its sign and nothing else changed; a product
//! that a kept test turns to +0 where this value is 0 hides it. Everything else sees it: a
//! divisor, a reciprocal root, a logarithm, the bits used as an integer, a store, an
//! export, a cube's coordinate, any call not named here. The set of seen values is the
//! least one closed under those rules (no assumption is made around a loop).
//!
//! For a product whose zero is unseen, the test is kept only for what it still decides:
//! a factor is asked whether it is 0 where the other may be an infinity or no number
//! ([`Module::finite_as`] with `DILIH_LEGACY_FINITE`'s bits: what a title reads from its
//! buffers and textures is taken as numbers, as [`super::super::super::rdna::LEGACY`]
//! without `ZERO_SIGN` takes it; `DILIH_LEGACY_FINITE=0` takes only what is proved). Both
//! factors finite: the plain product. One finite: the test asks that one alone (a compare
//! and a select). Neither: the test stays as it is.
//!
//! Exactness: with `DILIH_LEGACY_FINITE=0` (the default) the module gives what it gave before
//! for every input, to the bit, in everything a store, an export or another thread can see.
//! With bits set it does so wherever the values the title reads from constant buffers,
//! textures and buffers are numbers and sums of them do not overflow, which is what the
//! finite forms assume; unlike `DILIH_HOST_FLOAT=7` no -0 can reach a place that tells it
//! from +0.

use super::super::{Bin, Cast, Const, Module, Op, Term, TypeDef, V, for_each_operand, pred};
use super::{map_operands, resolve};

/// `DILIH_ZERO_UNSEEN=1` (off by default). Part of the translation: the shader cache keys
/// on the switch by name (`emit::switch_fingerprint`), and on the passes.
pub(crate) fn on() -> bool {
    // (Tests: off, so the forms other tests check stay those they were written for; this
    // file's tests ask for the pass themselves.)
    if cfg!(test) {
        return false;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_ZERO_UNSEEN").is_some_and(|v| v == "1"))
}

/// Legacy products met by the pass, since the start: 0 whose test stayed because the zero
/// is seen, 1 whose test stayed because neither factor is finite, 2 asked of one factor
/// now, 3 plain now.
pub static COUNTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// A legacy product as the lowering writes it: `select(test, +0, a * b)`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Guard {
    /// The product.
    product: u32,
    a: V,
    b: V,
    /// Which factors the test asks.
    asks: [bool; 2],
    /// The compare the select reads, where the test is one compare (of a factor, or of the
    /// smaller of the two magnitudes) with 0.
    compare: Option<u32>,
    /// The zero the compare is with.
    zero: V,
}

/// How a use of a value takes the sign of its zero.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    /// The same result for -0 and +0.
    Blind,
    /// A result that differs by the sign of a zero alone.
    Hands,
    Sees,
}

impl Module {
    fn is_f32(&self, i: u32) -> bool {
        matches!(self.types[self.insts[i as usize].ty.0 as usize], TypeDef::Float)
    }

    /// A `dx.op` call's name (without `dx.op.`) and operation number.
    fn dx_call(&self, i: u32) -> Option<(&str, u64, &[V])> {
        let Op::Call(f, args) = &self.insts[i as usize].op else { return None };
        let name = self.funcs[*f as usize].name.strip_prefix("dx.op.")?;
        let code = self.int_k(*args.first()?)?.1;
        Some((name, code, &args[1..]))
    }

    /// Whether `handle` is annotated as a texture that is no cube (1D, 2D, 3D and their
    /// arrays).
    fn flat_texture(&self, handle: V) -> bool {
        let V::Inst(h) = handle else { return false };
        let Op::Call(f, args) = &self.insts[h as usize].op else { return false };
        if self.funcs[*f as usize].name != "dx.op.annotateHandle" {
            return false;
        }
        let Some(&V::Const(props)) = args.get(2) else { return false };
        let Const::Aggregate(fields) = &self.consts[props as usize].1 else { return false };
        matches!(fields.first().map(|&k| &self.consts[k as usize].1), Some(Const::Int(kind)) if matches!(kind & 0xff, 1 | 2 | 4 | 6 | 7))
    }

    /// `v` as the absolute value of something (`FAbs`).
    fn abs_of(&self, v: V) -> Option<V> {
        let V::Inst(i) = v else { return None };
        match self.dx_call(i)? {
            ("unary.f32", 6, [x]) => Some(*x),
            _ => None,
        }
    }

    /// `v` as an ordered `x == 0` on floats: the compare, `x` and the zero.
    fn is_zero_test(&self, v: V) -> Option<(u32, V, V)> {
        let V::Inst(i) = v else { return None };
        let Op::Cmp(pred::OEQ, x, k) = self.insts[i as usize].op else { return None };
        (self.float_k(k) == Some(0.0)).then_some((i, x, k))
    }

    /// The select `s` as a legacy product.
    fn guard(&self, s: u32) -> Option<Guard> {
        let Op::Select(test, zero, V::Inst(product)) = self.insts[s as usize].op else { return None };
        if self.float_k(zero).map(f32::to_bits) != Some(0) || !self.is_f32(product) {
            return None;
        }
        let Op::Bin(Bin::Mul, a, b) = self.insts[product as usize].op else { return None };
        if a == b {
            return None;
        }
        if let Some((compare, x, zero)) = self.is_zero_test(test) {
            // one factor, or the smaller of the two magnitudes
            let asks = if x == a {
                [true, false]
            } else if x == b {
                [false, true]
            } else {
                let V::Inst(least) = x else { return None };
                let ("binary.f32", 36, [p, q]) = self.dx_call(least)? else { return None };
                let (p, q) = (self.abs_of(*p)?, self.abs_of(*q)?);
                if !((p == a && q == b) || (p == b && q == a)) {
                    return None;
                }
                [true, true]
            };
            return Some(Guard { product, a, b, asks, compare: Some(compare), zero });
        }
        // `a == 0 | b == 0`
        let V::Inst(or) = test else { return None };
        let Op::Bin(Bin::Or, l, r) = self.insts[or as usize].op else { return None };
        let ((_, x, zero), (_, y, _)) = (self.is_zero_test(l)?, self.is_zero_test(r)?);
        ((x == a && y == b) || (x == b && y == a)).then_some(Guard { product, a, b, asks: [true, true], compare: None, zero })
    }

    /// How instruction `u` takes the zero of its operand `v` (an f32, or an f32's bits as an
    /// i32 on their way through a join). `users` of `u`, for a product a kept test hides.
    fn takes_zero(&self, u: u32, v: V, users: &[Vec<u32>]) -> Use {
        let float = match v {
            V::Inst(i) => self.is_f32(i),
            _ => return Use::Blind,
        };
        match &self.insts[u as usize].op {
            Op::Phi(_) => Use::Hands,
            Op::Select(c, ..) if *c != v => Use::Hands,
            Op::Cast(Cast::Bitcast, _) => Use::Hands,
            Op::Cast(Cast::FpToSi | Cast::FpToUi, _) if float => Use::Blind,
            Op::Cmp(p, ..) if float && *p <= pred::TRUE => Use::Blind,
            // a value times itself: +0 from either zero
            Op::Bin(Bin::Mul, x, y) if float && self.is_f32(u) && x == y => Use::Blind,
            Op::Bin(Bin::Mul, ..) if float && self.is_f32(u) => {
                // a product whose own test, kept, gives +0 where `v` is 0; left out, that
                // product's zero is unseen, and so is what `v` makes of it
                match users[u as usize][..] {
                    [s] if self.guard(s).is_some_and(|g| (g.a == v && g.asks[0]) || (g.b == v && g.asks[1])) => Use::Blind,
                    _ => Use::Hands,
                }
            }
            Op::Bin(Bin::Add | Bin::Sub, ..) if float && self.is_f32(u) => Use::Hands,
            Op::Bin(Bin::SDiv, x, y) if float && self.is_f32(u) && *x == v && *y != v => Use::Hands,
            // the magnitude of an f32's bits
            Op::Bin(Bin::And, x, y) if !float => {
                let k = if *x == v { *y } else { *x };
                if self.int_k(k) == Some((32, 0x7FFF_FFFF)) { Use::Blind } else { Use::Sees }
            }
            Op::Call(..) if float => match self.dx_call(u) {
                // FAbs, Cos, Exp
                Some(("unary.f32", 6 | 12 | 21, _)) => Use::Blind,
                // Saturate, Sin, Frc, Sqrt, the roundings
                Some(("unary.f32", 7 | 13 | 22 | 24 | 26 | 27 | 28 | 29, _)) => Use::Hands,
                // FMad of a value with itself: the product is +0 from either zero
                Some(("tertiary.f32", 46, [x, y, z])) if x == y && *z != v => Use::Blind,
                // FMax, FMin; FMad
                Some(("binary.f32", 35 | 36, _)) | Some(("tertiary.f32", 46, _)) => Use::Hands,
                // A sample's or a gather's coordinates, offsets, level, bias, gradients and
                // compare value, of a texture that is no cube: the place asked for is the
                // same number, and so is what is compared. (A cube's face is picked by the
                // sign of the largest coordinate, a zero's too where all three are 0.)
                Some((name, 60..=65 | 73 | 74, [handle, ..])) if (name.starts_with("sample") || name.starts_with("textureGather")) && self.flat_texture(*handle) => Use::Blind,
                _ => Use::Sees,
            },
            _ => Use::Sees,
        }
    }

    /// Which instructions' zeros are seen (see the module's notes): the least set closed
    /// under [`Module::takes_zero`].
    fn seen_zeros(&self, users: &[Vec<u32>]) -> Vec<bool> {
        let mut seen = vec![false; self.insts.len()];
        // who hands its zero on to whom
        let mut hands: Vec<Vec<u32>> = vec![Vec::new(); self.insts.len()];
        let mut todo = Vec::new();
        for (v, us) in users.iter().enumerate() {
            for &u in us {
                match self.takes_zero(u, V::Inst(v as u32), users) {
                    Use::Blind => {}
                    Use::Hands => hands[u as usize].push(v as u32),
                    Use::Sees => {
                        if !std::mem::replace(&mut seen[v], true) {
                            todo.push(v as u32);
                        }
                    }
                }
            }
        }
        while let Some(u) = todo.pop() {
            for &v in &hands[u as usize] {
                if !std::mem::replace(&mut seen[v as usize], true) {
                    todo.push(v);
                }
            }
        }
        seen
    }

    /// [`super::ZEROS`], with `finite` the bits of [`super::super::finite`] the factors are
    /// asked by. Returns whether a test was left out or cut (what it read is unread then:
    /// for [`super::DEAD`] to drop).
    pub(super) fn plain_unseen_zeros(&mut self, finite: u32) -> bool {
        let reached = self.reached();
        let mut users: Vec<Vec<u32>> = vec![Vec::new(); self.insts.len()];
        let mut branched = vec![false; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(x) = v
                        && !users[x as usize].contains(&i)
                    {
                        users[x as usize].push(i);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), ..)) = blk.term {
                branched[c as usize] = true;
            }
        }
        let seen = self.seen_zeros(&users);
        let count = |k: usize| COUNTS[k].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut cut: Vec<(u32, V, V)> = Vec::new();
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &s in &blk.body {
                let Some(g) = self.guard(s) else { continue };
                if seen[s as usize] {
                    count(0);
                    continue;
                }
                // a factor that is a number other than 0 is never the 0 of a product
                let never_zero = |x: V| self.float_k(x).is_some_and(|k| k != 0.0 && k.is_finite());
                let fin = |x: V| self.float_k(x).is_some_and(f32::is_finite) || self.finite_as(x, finite);
                let need = [!fin(g.b) && !never_zero(g.a), !fin(g.a) && !never_zero(g.b)];
                match (need, g.compare) {
                    ([false, false], _) => {
                        repl[s as usize] = Some(V::Inst(g.product));
                        count(3);
                    }
                    // (the compare is this select's alone: it is turned to the one factor)
                    ([true, false] | [false, true], Some(c)) if g.asks == [true, true] && users[c as usize][..] == [s] && !branched[c as usize] => {
                        cut.push((c, if need[0] { g.a } else { g.b }, g.zero));
                        count(2);
                    }
                    _ => {
                        count(1);
                    }
                }
            }
        }
        if cut.is_empty() && repl.iter().all(Option::is_none) {
            return false;
        }
        for (c, factor, zero) in cut {
            self.insts[c as usize].op = Op::Cmp(pred::OEQ, factor, zero);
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
}

#[cfg(test)]
mod tests {
    use super::super::super::finite;
    use super::super::super::Attr;
    use super::super::{DEAD, ZEROS};
    use super::*;

    /// `main` with one block and the calls the tests use.
    struct Kit {
        m: Module,
        b: usize,
        /// `dx.op.unary.f32`, `binary.f32`, a read of a constant buffer's row, a float
        /// input (anything at all), a store of a float.
        unary: V,
        binary: V,
        word: V,
        input: V,
        store: V,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let (i32t, f32t, void) = (m.int(32), m.float(), m.void());
        let un = m.func_ty(f32t, vec![i32t, f32t]);
        m.ptr(un);
        let bi = m.func_ty(f32t, vec![i32t, f32t, f32t]);
        m.ptr(bi);
        let rd = m.func_ty(f32t, vec![i32t, i32t]);
        m.ptr(rd);
        let ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t]);
        let ld = m.func_ty(ret, vec![i32t, i32t, i32t]);
        m.ptr(ld);
        let st = m.func_ty(void, vec![i32t, f32t]);
        m.ptr(st);
        let unary = m.function("dx.op.unary.f32", un, Some(Attr::ReadNone), false);
        let binary = m.function("dx.op.binary.f32", bi, Some(Attr::ReadNone), false);
        let word = m.function("dx.op.cbufferLoadLegacy.i32", ld, Some(Attr::ReadOnly), false);
        let input = m.function("dx.op.loadInput.f32", rd, Some(Attr::ReadNone), false);
        let store = m.function("dx.op.storeOutput.f32", st, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit { m, b, unary, binary, word, input, store }
    }

    impl Kit {
        /// Anything at all: an input.
        fn any(&mut self, n: u32) -> V {
            let (k, n) = (self.m.i32(4), self.m.i32(n));
            self.m.call(self.b, self.input, vec![k, n])
        }

        /// A value proved finite: a saturation of an input.
        fn finite(&mut self, n: u32) -> V {
            let x = self.any(n);
            let k = self.m.i32(7);
            self.m.call(self.b, self.unary, vec![k, x])
        }

        /// The legacy product as the lowering writes it with the hardware's zero kept.
        fn legacy(&mut self, a: V, b: V) -> V {
            let (m, c) = (&mut self.m, self.b);
            let product = m.bin(c, Bin::Mul, a, b);
            let (abs, min) = (m.i32(6), m.i32(36));
            let (pa, pb) = (m.call(c, self.unary, vec![abs, a]), m.call(c, self.unary, vec![abs, b]));
            let least = m.call(c, self.binary, vec![min, pa, pb]);
            let zero = m.f32(0);
            let test = m.cmp(c, pred::OEQ, least, zero);
            m.select(c, test, zero, product)
        }

        fn store(&mut self, v: V) {
            let k = self.m.i32(5);
            self.m.call(self.b, self.store, vec![k, v]);
        }

        /// The pass with only what is proved taken as finite, and the clean-up after it.
        fn run(&mut self) -> bool {
            self.m.terminate(self.b, Term::Ret);
            let changed = self.m.plain_unseen_zeros(0);
            self.m.optimise(DEAD);
            self.m.write();
            changed
        }

        /// The reached block's selects and products.
        fn left(&self) -> (usize, usize) {
            let of = |f: fn(&Op) -> bool| self.m.blocks[self.b].body.iter().filter(|&&i| f(&self.m.insts[i as usize].op)).count();
            (of(|op| matches!(op, Op::Select(..))), of(|op| matches!(op, Op::Bin(Bin::Mul, ..))))
        }
    }

    #[test]
    fn a_product_of_finite_factors_that_only_a_compare_reads_is_plain() {
        let mut k = kit();
        let (a, b) = (k.finite(0), k.finite(1));
        let p = k.legacy(a, b);
        let half = k.m.f32(0.5f32.to_bits());
        let less = k.m.cmp(k.b, pred::OLT, p, half);
        let (one, two) = (k.m.f32(1.0f32.to_bits()), k.m.f32(2.0f32.to_bits()));
        let picked = k.m.select(k.b, less, one, two);
        k.store(picked);
        assert!(k.run());
        // the pick stays; the product's own select and its test are gone
        assert_eq!(k.left(), (1, 1));
        let V::Inst(less) = less else { panic!() };
        assert!(matches!(k.m.insts[less as usize].op, Op::Cmp(_, V::Inst(x), _) if matches!(k.m.insts[x as usize].op, Op::Bin(Bin::Mul, ..))));
    }

    #[test]
    fn a_stored_product_keeps_its_test() {
        let mut k = kit();
        let (a, b) = (k.finite(0), k.finite(1));
        let p = k.legacy(a, b);
        k.store(p);
        assert!(!k.run());
        assert_eq!(k.left(), (1, 1));
    }

    #[test]
    fn a_zero_handed_on_to_a_store_or_a_divisor_is_seen() {
        // through a sum to a store
        let mut k = kit();
        let (a, b, c) = (k.finite(0), k.finite(1), k.finite(2));
        let p = k.legacy(a, b);
        let sum = k.m.bin(k.b, Bin::Add, p, c);
        k.store(sum);
        assert!(!k.run());
        // as a divisor (1 / -0 is another infinity than 1 / +0)
        let mut k = kit();
        let (a, b) = (k.finite(0), k.finite(1));
        let p = k.legacy(a, b);
        let one = k.m.f32(1.0f32.to_bits());
        let q = k.m.bin(k.b, Bin::SDiv, one, p);
        let less = k.m.cmp(k.b, pred::OLT, q, one);
        let picked = k.m.select(k.b, less, one, a);
        k.store(picked);
        assert!(!k.run());
        // as the bits of an integer
        let mut k = kit();
        let (a, b) = (k.finite(0), k.finite(1));
        let p = k.legacy(a, b);
        let i32t = k.m.int(32);
        let bits = k.m.cast(k.b, Cast::Bitcast, p, i32t);
        let sign = k.m.i32(31);
        let top = k.m.bin(k.b, Bin::LShr, bits, sign);
        let f32t = k.m.float();
        let f = k.m.cast(k.b, Cast::UiToFp, top, f32t);
        k.store(f);
        assert!(!k.run());
    }

    #[test]
    fn a_zero_handed_on_to_what_does_not_tell_is_unseen() {
        // a sum, a maximum and a bit cast there and back, then a compare and a conversion
        let mut k = kit();
        let (a, b, c) = (k.finite(0), k.finite(1), k.finite(2));
        let p = k.legacy(a, b);
        let sum = k.m.bin(k.b, Bin::Add, p, c);
        let max = k.m.i32(35);
        let most = k.m.call(k.b, k.binary, vec![max, sum, c]);
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let bits = k.m.cast(k.b, Cast::Bitcast, most, i32t);
        let back = k.m.cast(k.b, Cast::Bitcast, bits, f32t);
        let n = k.m.cast(k.b, Cast::FpToSi, back, i32t);
        let f = k.m.cast(k.b, Cast::SiToFp, n, f32t);
        k.store(f);
        assert!(k.run());
        assert_eq!(k.left(), (0, 1));
    }

    #[test]
    fn a_factor_that_may_be_no_number_keeps_the_other_asked() {
        // b anything: where a is 0 the console gives +0 and a plain product no number
        let mut k = kit();
        let (a, b) = (k.finite(0), k.any(1));
        let p = k.legacy(a, b);
        let one = k.m.f32(1.0f32.to_bits());
        let less = k.m.cmp(k.b, pred::OLT, p, one);
        let picked = k.m.select(k.b, less, one, a);
        k.store(picked);
        assert!(k.run());
        // its select stays, reading `a == 0`; the magnitudes and their minimum are gone
        assert_eq!(k.left(), (2, 1));
        let asked: Vec<V> = k.m.blocks[k.b].body.iter().filter_map(|&i| match k.m.insts[i as usize].op {
            Op::Cmp(pred::OEQ, x, _) => Some(x),
            _ => None,
        }).collect();
        assert_eq!(asked, [a]);
        // neither finite: as it was
        let mut k = kit();
        let (a, b) = (k.any(0), k.any(1));
        let p = k.legacy(a, b);
        let one = k.m.f32(1.0f32.to_bits());
        let less = k.m.cmp(k.b, pred::OLT, p, one);
        let picked = k.m.select(k.b, less, one, a);
        k.store(picked);
        assert!(!k.run());
    }

    #[test]
    fn a_kept_test_hides_the_zero_of_its_factor() {
        // p = a * b feeds q = p * x (x anything, so q's test stays whole) and q is stored:
        // q's test gives +0 where p is 0, whichever zero p is
        let mut k = kit();
        let (a, b, x) = (k.finite(0), k.finite(1), k.any(2));
        let p = k.legacy(a, b);
        let q = k.legacy(p, x);
        k.store(q);
        assert!(k.run());
        assert_eq!(k.left(), (1, 2));
    }

    #[test]
    fn what_a_title_reads_is_finite_only_by_the_switchs_bits() {
        let build = || {
            let mut k = kit();
            let (code, zero) = (k.m.i32(59), k.m.i32(0));
            let row = k.m.call(k.b, k.word, vec![code, zero, zero]);
            let bits = k.m.extract(k.b, row, 0);
            let f32t = k.m.float();
            let w = k.m.cast(k.b, Cast::Bitcast, bits, f32t);
            let a = k.finite(0);
            let p = k.legacy(a, w);
            let half = k.m.f32(0.5f32.to_bits());
            let less = k.m.cmp(k.b, pred::OLT, p, half);
            let picked = k.m.select(k.b, less, half, a);
            k.store(picked);
            k.m.terminate(k.b, Term::Ret);
            k
        };
        // proofs alone: the word may be no number, `a` stays asked
        let mut k = build();
        assert!(k.m.plain_unseen_zeros(0));
        k.m.optimise(DEAD);
        assert_eq!(k.left(), (2, 1));
        // a constant buffer's words taken as numbers: plain
        let mut k = build();
        assert!(k.m.plain_unseen_zeros(finite::CBUF));
        k.m.optimise(DEAD);
        assert_eq!(k.left(), (1, 1));
        k.m.write();
        // the pass by its bit, with the switch's own bits (none in tests: proofs)
        let mut k = build();
        k.m.optimise(ZEROS | DEAD);
        assert_eq!(k.left(), (2, 1));
    }

    #[test]
    fn a_square_and_a_flat_textures_coordinate_do_not_tell_the_zeros_apart() {
        // p * p under a reciprocal root (1 / sqrt(-0) would be another infinity)
        let mut k = kit();
        let (a, b) = (k.finite(0), k.finite(1));
        let p = k.legacy(a, b);
        let square = k.m.bin(k.b, Bin::Mul, p, p);
        let rsq = k.m.i32(25);
        let r = k.m.call(k.b, k.unary, vec![rsq, square]);
        k.store(r);
        assert!(k.run());
        assert_eq!(k.left(), (0, 2));
        // p itself under the root: seen
        let mut k = kit();
        let (a, b) = (k.finite(0), k.finite(1));
        let p = k.legacy(a, b);
        let rsq = k.m.i32(25);
        let r = k.m.call(k.b, k.unary, vec![rsq, p]);
        k.store(r);
        assert!(!k.run());
        // a coordinate of a 2D texture's sample: unseen; of a cube's: seen
        for (kind, plain) in [(2u32, true), (7, true), (5, false), (9, false)] {
            let mut k = kit();
            let (i32t, f32t) = (k.m.int(32), k.m.float());
            let handle_ty = k.m.named_struct("dx.types.Handle", vec![i32t]);
            let props_ty = k.m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
            let an = k.m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
            k.m.ptr(an);
            let annotate = k.m.function("dx.op.annotateHandle", an, Some(Attr::ReadNone), false);
            let sm = k.m.func_ty(f32t, vec![i32t, handle_ty, f32t, f32t]);
            k.m.ptr(sm);
            let sample = k.m.function("dx.op.sampleLevel.f32", sm, Some(Attr::ReadOnly), false);
            let (kind, zero) = (k.m.i32(kind), k.m.i32(0));
            let props = k.m.aggregate(props_ty, &[kind, zero]);
            let raw = k.m.undef(handle_ty);
            let code = k.m.i32(216);
            let handle = k.m.call(k.b, annotate, vec![code, raw, props]);
            let (a, b) = (k.finite(0), k.finite(1));
            let p = k.legacy(a, b);
            let (code, lod) = (k.m.i32(62), k.m.f32(0));
            let texel = k.m.call(k.b, sample, vec![code, handle, p, lod]);
            k.store(texel);
            assert_eq!(k.run(), plain, "kind {kind:?}");
        }
    }

    /// The rules of [`Module::takes_zero`], checked on the numbers themselves: every use
    /// called blind gives the same bits for -0 as for +0, and every use that hands the zero
    /// on gives results that differ by the sign of a zero at most.
    #[test]
    fn the_uses_taken_as_blind_or_handing_on_are_so_for_the_numbers() {
        let others = [0.0f32, -0.0, 1.5, -2.25, f32::INFINITY, f32::NEG_INFINITY, f32::NAN, f32::MIN_POSITIVE, 1e-45, -1e-45];
        let same = |x: f32, y: f32| x.to_bits() == y.to_bits() || (x.is_nan() && y.is_nan());
        let zero_apart = |x: f32, y: f32| same(x, y) || (x == 0.0 && y == 0.0);
        let (n, p) = (-0.0f32, 0.0f32);
        // blind
        assert!(same(n.abs(), p.abs()) && same(n.cos(), p.cos()) && same(n.exp(), p.exp()));
        assert_eq!(n as i32, p as i32);
        assert_eq!(n.to_bits() & 0x7FFF_FFFF, p.to_bits() & 0x7FFF_FFFF);
        for w in others {
            assert_eq!(n < w, p < w);
            assert_eq!(n == w, p == w);
            assert_eq!(n >= w, p >= w);
            // handing on
            for f in [
                |z: f32, w: f32| z + w,
                |z: f32, w: f32| z - w,
                |z: f32, w: f32| w - z,
                |z: f32, w: f32| z * w,
                |z: f32, w: f32| z / w,
                |z: f32, w: f32| z.max(w),
                |z: f32, w: f32| z.min(w),
                |z: f32, w: f32| z.mul_add(w, w),
                |z: f32, w: f32| w.mul_add(w, z),
            ] {
                assert!(zero_apart(f(n, w), f(p, w)), "{w}");
            }
        }
        for f in [|z: f32| z.clamp(0.0, 1.0), f32::sin, f32::sqrt, f32::floor, f32::ceil, f32::trunc, f32::round_ties_even, |z: f32| z - z.floor()] {
            assert!(zero_apart(f(n), f(p)));
        }
        // a value times itself, alone or in a multiply-add
        assert!(same(n * n, p * p) && same(n.mul_add(n, 1.5), p.mul_add(p, 1.5)) && same(n.mul_add(n, -0.0), p.mul_add(p, -0.0)));
        // seen: a divisor, a reciprocal root
        assert!(!zero_apart(1.0 / n, 1.0 / p));
        // the legacy product against the plain one: apart by a zero's sign alone where both
        // factors are finite, the same where the factor that may not be is asked
        let legacy = |a: f32, b: f32| if a == 0.0 || b == 0.0 { 0.0 } else { a * b };
        for a in others {
            for b in others {
                if a.is_finite() && b.is_finite() {
                    assert!(zero_apart(legacy(a, b), a * b), "{a} {b}");
                }
                if a.is_finite() {
                    let cut = if a == 0.0 { 0.0 } else { a * b };
                    assert!(zero_apart(legacy(a, b), cut), "{a} {b}");
                }
            }
        }
    }
}
