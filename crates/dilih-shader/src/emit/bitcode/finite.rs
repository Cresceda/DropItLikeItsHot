//! What the legacy product (`v_mul_legacy_f32`: 0 times anything is 0) may take as a
//! number and no infinity, `DILIH_LEGACY_FINITE`. The legacy product differs from a plain
//! one only where one factor is 0 and the other an infinity or no number, so a factor
//! known finite spares the lowering a guard ([`super::super::rdna::LEGACY`] without
//! [`super::super::rdna::ZERO_SIGN`]: with the hardware's zero kept, every product still
//! asks its factors whether one is 0, and this changes nothing).
//!
//! Beside what [`Module::bounded`] proves whatever the program reads, the switch's bits
//! take as finite: values read from a constant buffer ([`CBUF`]), a texture ([`TEXTURE`])
//! or a buffer ([`BUFFER`]); sums, differences, products, selects, absolute values,
//! saturations, minima, maxima and multiply-adds of such values ([`ARITH`]: an overflow to
//! an infinity is taken not to happen); and a loop's join of them ([`LOOPS`]). A lane read
//! (another lane's copy) of a finite value is finite. What a title keeps in its buffers is
//! numbers in practice; a texture or buffer that holds an infinity or no number gives no
//! number where a factor is 0 instead of 0. Off by default (proofs alone) since 2026-12-04:
//! Darner (a3ac0c7) saw dark speckled road blotches with every bit that were gone with none.

use super::{Bin, Cast, Module, Op, TypeDef, V};

/// Values read from a constant buffer.
pub(crate) const CBUF: u32 = 1;
/// Values read from a texture (samples, gathers, loads).
pub(crate) const TEXTURE: u32 = 2;
/// Values read from a buffer (typed or raw).
pub(crate) const BUFFER: u32 = 4;
/// Float arithmetic of finite values.
pub(crate) const ARITH: u32 = 8;
/// A loop's join of finite values, taken as finite around its own loop.
pub(crate) const LOOPS: u32 = 16;
/// Every bit: the default.
pub(crate) const ALL: u32 = CBUF | TEXTURE | BUFFER | ARITH | LOOPS;

/// How many values one question looks at, at most (a chain of products and sums can
/// branch at every step).
const LOOKS: u32 = 64;

/// `DILIH_LEGACY_FINITE`: a set of the bits above (decimal or `0x` hex); unset, `0` or empty
/// none (the default), unreadable (`on`) [`ALL`]. Acts only where the host's zero sign is not
/// kept (AMD RDNA hosts, `DILIH_HOST_FLOAT` without `ZERO_SIGN`) and with `DILIH_ZERO_UNSEEN`.
/// Part of the translation: the shader cache keys on the switch by name
/// (`emit::switch_fingerprint`).
pub(crate) fn legacy_finite() -> u32 {
    // (Tests: none, so the forms other tests check stay those they were written for; this
    // file's tests ask with bits of their own.)
    if cfg!(test) {
        return 0;
    }
    static BITS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *BITS.get_or_init(|| parse_legacy_finite(std::env::var("DILIH_LEGACY_FINITE").ok().as_deref()))
}

/// `DILIH_LEGACY_FINITE`'s value. Pure, for testing.
fn parse_legacy_finite(value: Option<&str>) -> u32 {
    match value.map(str::trim) {
        None | Some("") => 0,
        v => super::super::parse_set(v, ALL, ALL),
    }
}

/// One question's state: the joins being asked about (met again, they count as finite)
/// and how many more values it may look at.
struct Walk {
    open: Vec<u32>,
    left: u32,
}

impl Module {
    /// For the legacy product: whether `v` is taken as a number and no infinity, by the
    /// bits of [`legacy_finite`].
    pub(crate) fn taken_finite(&self, v: V) -> bool {
        if self.bounded(v, 12).is_some() {
            return true;
        }
        // (With the hardware's zero kept the lowering asks every factor whether it is 0 and
        // reads no answer from here: no walk then.)
        let exact = super::super::lower::host_rdna() & super::super::rdna::ZERO_SIGN != 0;
        !exact && self.finite_as(v, legacy_finite())
    }

    /// Whether `v` is taken as finite by `bits` (see the module's notes).
    pub(crate) fn finite_as(&self, v: V, bits: u32) -> bool {
        if bits == 0 {
            return self.bounded(v, 12).is_some();
        }
        let mut walk = Walk {
            open: Vec::new(),
            left: LOOKS,
        };
        self.finite_walk(v, bits, 8, &mut walk)
    }

    fn finite_walk(&self, v: V, bits: u32, depth: u32, walk: &mut Walk) -> bool {
        if walk.left == 0 {
            return false;
        }
        walk.left -= 1;
        if self.bounded(v, 6).is_some() {
            return true;
        }
        let Some(depth) = depth.checked_sub(1) else {
            return false;
        };
        let V::Inst(i) = v else { return false };
        let float = matches!(
            self.types[self.insts[i as usize].ty.0 as usize],
            TypeDef::Float
        );
        let arith = bits & ARITH != 0;
        match &self.insts[i as usize].op {
            Op::Cast(Cast::Bitcast, x) => self.finite_walk(*x, bits, depth, walk),
            // One of the results of a read.
            Op::Extract(from, _) => self.read_kind(*from).is_some_and(|kind| bits & kind != 0),
            // (Float arithmetic only: integer arithmetic on a float's bits makes any bits.)
            Op::Bin(Bin::Add | Bin::Sub | Bin::Mul, a, b) if arith && float => {
                self.finite_walk(*a, bits, depth, walk) && self.finite_walk(*b, bits, depth, walk)
            }
            Op::Select(_, a, b) if arith => {
                self.finite_walk(*a, bits, depth, walk) && self.finite_walk(*b, bits, depth, walk)
            }
            Op::Phi(incoming) if bits & LOOPS != 0 => {
                // Met again while its own incoming values are asked about: taken as finite
                // around the loop.
                if walk.open.contains(&i) {
                    return true;
                }
                walk.open.push(i);
                let all = incoming
                    .iter()
                    .all(|&(x, _)| self.finite_walk(x, bits, depth, walk));
                walk.open.pop();
                all
            }
            Op::Call(_, args) => {
                let code = args.first().and_then(|&a| self.int_k(a)).map(|k| k.1);
                let rest = args.get(1..).unwrap_or(&[]);
                match (code, rest) {
                    // Lane reads (`WaveReadLaneAt`, `WaveReadLaneFirst`, `QuadReadLaneAt`,
                    // `QuadOp`) move a value; they make none.
                    (Some(117 | 118 | 122 | 123), [x, ..]) => {
                        self.finite_walk(*x, bits, depth, walk)
                    }
                    // `FAbs`, `Saturate`.
                    (Some(6 | 7), [x]) if arith => self.finite_walk(*x, bits, depth, walk),
                    // `FMax`, `FMin`, `FMad`.
                    (Some(35 | 36), [_, _]) | (Some(46), [_, _, _]) if arith => {
                        rest.iter().all(|&x| self.finite_walk(x, bits, depth, walk))
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Which of the bits above a read's results come under, for a `dx.op` call that reads:
    /// `CBufferLoadLegacy` (59); `Sample` to `TextureLoad` (60-66), `TextureGather` (73),
    /// `TextureGatherCmp` (74); `BufferLoad` (68), `RawBufferLoad` (139).
    fn read_kind(&self, from: V) -> Option<u32> {
        let V::Inst(j) = from else { return None };
        let Op::Call(_, args) = &self.insts[j as usize].op else {
            return None;
        };
        let (_, code) = self.int_k(*args.first()?)?;
        match code {
            59 => Some(CBUF),
            60..=66 | 73 | 74 => Some(TEXTURE),
            68 | 139 => Some(BUFFER),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Attr, Module, Term};
    use super::*;

    /// A module with a read of each kind, as the lowering makes them (an opcode, a handle, a
    /// place; a struct of results, the first one used as a float).
    struct Reads {
        m: Module,
        b: usize,
        cbuf: V,
        texture: V,
        buffer: V,
        input: V,
        lane: V,
    }

    fn reads() -> Reads {
        let mut m = Module::default();
        let (i32t, f32t) = (m.int(32), m.float());
        let ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t]);
        let fty = m.func_ty(ret, vec![i32t, i32t, i32t]);
        m.ptr(fty);
        let load = m.function("dx.op.load.i32", fty, Some(Attr::ReadOnly), false);
        let one_ty = m.func_ty(f32t, vec![i32t, f32t]);
        m.ptr(one_ty);
        let wave = m.function(
            "dx.op.waveReadLaneFirst.f32",
            one_ty,
            Some(Attr::NoUnwind),
            false,
        );
        let b = m.new_block();
        let (h, k3) = (m.i32(0), m.i32(3));
        let read = |m: &mut Module, code: u32| {
            let code = m.i32(code);
            let r = m.call(b, load, vec![code, h, k3]);
            let x = m.extract(b, r, 0);
            m.cast(b, Cast::Bitcast, x, f32t)
        };
        let cbuf = read(&mut m, 59);
        let texture = read(&mut m, 62);
        let buffer = read(&mut m, 139);
        // `LoadInput` (4): no read of memory, nothing known of it.
        let input = read(&mut m, 4);
        let k118 = m.i32(118);
        let lane = m.call(b, wave, vec![k118, cbuf]);
        Reads {
            m,
            b,
            cbuf,
            texture,
            buffer,
            input,
            lane,
        }
    }

    #[test]
    fn reads_are_taken_as_finite_by_their_own_bits() {
        let r = reads();
        for (v, bit) in [(r.cbuf, CBUF), (r.texture, TEXTURE), (r.buffer, BUFFER)] {
            assert!(r.m.finite_as(v, bit), "its own bit");
            assert!(r.m.finite_as(v, ALL));
            assert!(!r.m.finite_as(v, ALL & !bit), "without its bit");
            assert!(!r.m.finite_as(v, 0), "proofs alone");
        }
        assert!(!r.m.finite_as(r.input, ALL), "an input is no read");
        assert!(
            r.m.finite_as(r.lane, CBUF),
            "another lane's copy of a constant"
        );
        // Tests run with the switch off: the legacy product proves, as before.
        assert_eq!(legacy_finite(), 0);
        assert!(!r.m.taken_finite(r.cbuf));
    }

    #[test]
    fn float_arithmetic_of_finite_reads_is_finite_and_integer_arithmetic_is_not() {
        let Reads {
            mut m,
            b,
            cbuf,
            texture,
            ..
        } = reads();
        let f32t = m.float();
        let sum = m.bin(b, Bin::Add, cbuf, texture);
        let product = m.bin(b, Bin::Mul, sum, cbuf);
        assert!(m.finite_as(product, ALL));
        assert!(
            !m.finite_as(product, ALL & !ARITH),
            "arithmetic needs its bit"
        );
        assert!(
            !m.finite_as(product, ALL & !TEXTURE),
            "every operand counts"
        );
        // The same sum of the reads' bits as integers, seen as a float: any bits.
        let (V::Inst(ci), V::Inst(ti)) = (cbuf, texture) else {
            panic!()
        };
        let (Op::Cast(_, ca), Op::Cast(_, ta)) = (
            m.insts[ci as usize].op.clone(),
            m.insts[ti as usize].op.clone(),
        ) else {
            panic!()
        };
        let bits = m.bin(b, Bin::Add, ca, ta);
        let seen = m.cast(b, Cast::Bitcast, bits, f32t);
        assert!(!m.finite_as(seen, ALL));
    }

    #[test]
    fn a_loops_join_of_finite_values_is_finite_with_its_bit() {
        let Reads {
            mut m,
            b,
            cbuf,
            buffer,
            ..
        } = reads();
        let f32t = m.float();
        let (head, exit) = (m.new_block(), m.new_block());
        m.terminate(b, Term::Br(head));
        let acc = m.phi(head, f32t);
        let next = m.bin(head, Bin::Add, acc, buffer);
        m.set_phi(acc, vec![(cbuf, b), (next, head)]);
        let more = m.cmp(head, super::super::pred::OLT, next, cbuf);
        m.terminate(head, Term::CondBr(more, head, exit));
        m.terminate(exit, Term::Ret);
        assert!(m.finite_as(next, ALL));
        assert!(!m.finite_as(next, ALL & !LOOPS), "a join needs its bit");
    }

    #[test]
    fn the_switch_parses_or_takes_every_bit() {
        assert_eq!(parse_legacy_finite(None), 0, "off by default");
        assert_eq!(parse_legacy_finite(Some("")), 0);
        assert_eq!(parse_legacy_finite(Some(" 0 ")), 0);
        assert_eq!(parse_legacy_finite(Some("0x3")), CBUF | TEXTURE);
        assert_eq!(parse_legacy_finite(Some("99")), 99 & ALL);
        assert_eq!(parse_legacy_finite(Some("on")), ALL);
    }
}
