//! A console wave64 compute program rewritten as a wave32 program with the same effects, for
//! hosts whose waves have 32 lanes (`DILIH_EXACT64`, see `emit`): every host lane carries two
//! console lanes, so one host wave is one whole console wave and nothing about lane order,
//! LDS or group barriers has to be guessed.
//!
//! How the console's state is laid out on the host:
//!
//! - Host lane t of a host wave runs console lanes t (the low half) and t + 32 (the high
//!   half) of one console wave. Console VGPR v of the low half stays v; of the high half it
//!   is v + N, N being the program's VGPR count. Two VGPRs past 2N are the rewrite's own.
//! - The console's 64-bit EXEC lives in a spare SGPR pair, E. Every run of vector
//!   instructions is written out twice: under host EXEC = E.lo on the registers as they are,
//!   then under EXEC = E.hi on the high half's. Where the console's instruction names VCC
//!   without saying so (a VOPC compare, a VOP2 carry, `v_cndmask_b32`), the high half's copy
//!   is the VOP3 form naming VCC's upper dword; where no such form exists (DPP, SDWA), VCC's
//!   two dwords trade places around that copy.
//! - A lane mask keeps its console register pair: the low dword is lanes 0..31 (the low
//!   copy's ballot), the high dword lanes 32..63. 64-bit scalar operations on masks are done
//!   a dword at a time, so the host program never takes a mask pair for one number.
//! - The console's scalar branches stay; a test of a whole mask (`s_cbranch_execz`,
//!   `s_cbranch_vccz`) tests both dwords.
//! - Lane reads and writes (`v_readlane_b32`, `v_writelane_b32`, `v_readfirstlane_b32`) go to
//!   whichever half holds the lane; `v_mbcnt` of the high half counts all of the low dword.
//!   DPP, `ds_swizzle` and `v_permlane(x)16` never cross a 32-lane half on the console either.
//! - The host group is one dimension of half the console's threads (rounded up to whole
//!   waves): host thread h stands for console threads (h / 32) * 64 + h % 32 and that + 32,
//!   whose ids a prologue computes into v0..v2 and their high-half registers.
//!
//! What the rewrite does not cover (the reasons [`fold`] returns) leaves the program to the
//! translator's other forms. The high half's registers are named directly, so a program of
//! more than 127 VGPRs is not taken (the host's machine fields hold 256).

use std::collections::{HashMap, HashSet};

use crate::gfx10::{self, Encoding, Fields, Instruction, NULL, Operand};
use crate::ir::Reg;
use crate::native::{ComputeIo, HwStage, NativeProgram, StageIo};

type Why = &'static str;

const VCC_LO: u8 = 106;
const VCC_HI: u8 = 107;
const EXEC_LO: u8 = 126;
const EXEC_HI: u8 = 127;
/// SCC among the scalar codes the copies are ordered by (no SGPR has this code).
const SCC: u8 = 253;
/// The VGPRs past the two halves' that the rewrite keeps for itself.
const OWN_VGPRS: u16 = 2;
/// VGPRs a host machine field can name.
const FIELD_VGPRS: u16 = 256;

/// Whether a program of `console_vgprs` VGPRs fits the rewrite: both halves and the
/// rewrite's own registers within what a machine field names.
pub(crate) fn fits(console_vgprs: u16) -> bool {
    console_vgprs > 0 && 2 * console_vgprs + OWN_VGPRS <= FIELD_VGPRS
}

/// Which console lanes a copy of a vector instruction is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Half {
    /// Lanes 0..31, on the registers as they are.
    Low,
    /// Lanes 32..63, on the high half's registers, an implicit VCC named as `vcc_hi`.
    High,
    /// Lanes 32..63 with VCC's dwords swapped around the copy: for an implicit VCC no
    /// encoding of the instruction can name (DPP and SDWA forms, `v_div_fmas`).
    HighSwapped,
}

impl Half {
    fn high(self) -> bool {
        self != Half::Low
    }
}

/// What [`vector_copy`] stops with when the high copy needs [`Half::HighSwapped`].
const SWAP_VCC: Why = "an implicit VCC only a swap of its dwords reaches";

/// An operand for the instructions the rewrite writes: a 9-bit source code (SGPR, inline
/// constant, 256 + VGPR) or a literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Src {
    Code(u16),
    Lit(u32),
}

fn sgpr(code: u8) -> Src {
    Src::Code(u16::from(code))
}

fn vgpr(reg: u8) -> Src {
    Src::Code(256 + u16::from(reg))
}

/// An integer, inline where the machine has it, else a literal.
fn int(k: i32) -> Src {
    match k {
        0..=64 => Src::Code(128 + k as u16),
        -16..=-1 => Src::Code((192 - k) as u16),
        _ => Src::Lit(k as u32),
    }
}

/// Machine code being written: words, and the branches whose distances are known only once
/// everything is written, by the console offset they go to.
#[derive(Debug, Default)]
struct Writer {
    words: Vec<u32>,
    /// (word of a SOPP branch, console offset it goes to, console instruction it is of)
    branches: Vec<(usize, usize, usize)>,
    /// (word of a far jump's `s_getpc_b64`, console offset it goes to)
    far: Vec<(usize, usize)>,
}

fn op(encoding: Encoding, name: &str) -> u32 {
    match gfx10::opcode_of(encoding, name) {
        Some(o) => u32::from(o),
        None => panic!("the opcode table has no {name}"),
    }
}

impl Writer {
    /// The 9-bit field for `s`; a literal is noted for the end of the instruction.
    fn field(s: Src, literal: &mut Option<u32>) -> u32 {
        match s {
            Src::Code(c) => u32::from(c),
            Src::Lit(v) => {
                debug_assert!(literal.is_none_or(|l| l == v), "one literal an instruction");
                *literal = Some(v);
                255
            }
        }
    }

    fn put(&mut self, first: &[u32], literal: Option<u32>) {
        self.words.extend_from_slice(first);
        self.words.extend(literal);
    }

    fn raw(&mut self, w: &[u32]) {
        self.words.extend_from_slice(w);
    }

    fn sop1(&mut self, name: &str, d: u8, a: Src) {
        let mut lit = None;
        let a = Self::field(a, &mut lit);
        let w = 0x17D << 23 | u32::from(d) << 16 | op(Encoding::Sop1, name) << 8 | a & 0xFF;
        self.put(&[w], lit);
    }

    fn sop2(&mut self, name: &str, d: u8, a: Src, b: Src) {
        let mut lit = None;
        let a = Self::field(a, &mut lit);
        let b = Self::field(b, &mut lit);
        let w = 0b10 << 30 | op(Encoding::Sop2, name) << 23 | u32::from(d) << 16 | (b & 0xFF) << 8 | a & 0xFF;
        self.put(&[w], lit);
    }

    fn sopc(&mut self, name: &str, a: Src, b: Src) {
        let mut lit = None;
        let a = Self::field(a, &mut lit);
        let b = Self::field(b, &mut lit);
        let w = 0x17E << 23 | op(Encoding::Sopc, name) << 16 | (b & 0xFF) << 8 | a & 0xFF;
        self.put(&[w], lit);
    }

    fn sopp(&mut self, name: &str, imm: u16) {
        self.words.push(0x17F << 23 | op(Encoding::Sopp, name) << 16 | u32::from(imm));
    }

    /// A SOPP branch of console instruction `origin` to console offset `to`.
    fn branch(&mut self, name: &str, to: usize, origin: usize) {
        self.branches.push((self.words.len(), to, origin));
        self.sopp(name, 0);
    }

    /// The compiler's far jump through the pair at `p`, five words the decoder follows:
    /// `s_getpc_b64`, `s_add_u32` of the distance, `s_addc_u32` of its sign, `s_setpc_b64`.
    fn far_jump(&mut self, p: u8, to: usize) {
        self.far.push((self.words.len(), to));
        self.sop1("s_getpc_b64", p, int(0));
        self.sop2("s_add_u32", p, sgpr(p), Src::Lit(0));
        self.sop2("s_addc_u32", p + 1, sgpr(p + 1), int(0));
        self.sop1("s_setpc_b64", 0, sgpr(p));
    }

    fn vop1(&mut self, name: &str, d: u8, a: Src) {
        let mut lit = None;
        let a = Self::field(a, &mut lit);
        let w = 0x3F << 25 | u32::from(d) << 17 | op(Encoding::Vop1, name) << 9 | a;
        self.put(&[w], lit);
    }

    /// VOP3: `d` is the destination field (a VGPR, or an SGPR for compares and lane
    /// reads), `sdst` VOP3B's scalar destination (0 for the others).
    fn vop3(&mut self, name: &str, d: u8, sdst: u8, srcs: &[Src]) {
        let mut lit = None;
        let mut second = 0;
        for (i, &s) in srcs.iter().enumerate() {
            second |= Self::field(s, &mut lit) << (9 * i);
        }
        let first = 0x35 << 26 | op(Encoding::Vop3, name) << 16 | u32::from(sdst) << 8 | u32::from(d);
        self.put(&[first, second], lit);
    }
}

/// One copy of a vector instruction: its words, and the console's scalar registers it reads
/// and writes (by console code), by which copies are ordered.
#[derive(Debug, Default, Clone)]
struct Part {
    words: Vec<u32>,
    reads: Vec<u8>,
    writes: Vec<u8>,
}

/// Both copies of a vector instruction, and how they may be grouped with others.
#[derive(Debug, Default, Clone)]
struct Pair {
    low: Part,
    high: Part,
    /// It writes EXEC (a `v_cmpx`): the last of its run.
    exec: bool,
    /// Its high copy is [`Half::HighSwapped`]'s.
    swap: bool,
    /// A run of its own: it writes memory (two halves would reorder the console's
    /// accesses), or its high copy swaps VCC.
    alone: bool,
    /// A run of its own whose high copy goes first: the low copy writes a scalar the high
    /// one reads (`v_cmp_eq_i32 s[0:1], s0, v0` writes s0 for lanes 0..31 and reads s0 for
    /// lanes 32..63), and the high copy writes nothing the low one reads.
    high_first: bool,
}

impl Pair {
    /// Orders a pair whose low copy writes what its high copy reads ([`Pair::high_first`]).
    fn ordered(mut self) -> Result<Self, Why> {
        let meet = |a: &[u8], b: &[u8]| a.iter().any(|r| b.contains(r));
        if meet(&self.low.writes, &self.high.reads) {
            if meet(&self.high.writes, &self.low.reads) {
                return Err("a vector instruction whose halves each write what the other reads");
            }
            self.high_first = true;
        }
        Ok(self)
    }
}

/// The registers the rewrite takes for itself.
#[derive(Debug, Clone, Copy)]
struct Spares {
    /// The console's VGPR count: the high half's registers start there.
    n: u8,
    /// The console's EXEC: its low dword, the high one after it.
    e: u8,
    /// SCC kept across a rewrite that changes it.
    scc: u8,
    /// VCC's dwords trading places.
    swap: u8,
    t: [u8; 3],
    /// A pair for far jumps.
    jump: u8,
}

impl Spares {
    /// The high half's register for console VGPR `v`.
    fn upper(&self, v: u32) -> Result<u32, Why> {
        if v < u32::from(self.n) {
            Ok(v + u32::from(self.n))
        } else {
            Err("a VGPR past the program's count")
        }
    }

    /// A VGPR field of the copy for `half`.
    fn reg(&self, v: u32, half: Half) -> Result<u32, Why> {
        if half.high() { self.upper(v) } else { Ok(v) }
    }

    /// The high half's register for console VGPR `v`, as a machine field.
    fn upper8(&self, v: u8) -> Result<u8, Why> {
        self.upper(u32::from(v)).map(|r| r as u8)
    }

    /// A dword of console scalar data read or written by a vector instruction's copy for
    /// `half` (a lane mask goes through [`Self::mask`]).
    fn data(&self, c: u8, half: Half) -> u8 {
        match (half, c) {
            (Half::Low, EXEC_HI) => self.e + 1,
            (Half::High | Half::HighSwapped, EXEC_LO) => self.e,
            (Half::High | Half::HighSwapped, EXEC_HI) => EXEC_LO,
            (Half::HighSwapped, VCC_LO) => VCC_HI,
            (Half::HighSwapped, VCC_HI) => VCC_LO,
            _ => c,
        }
    }

    /// The dword of the console's lane mask at `c` (its low dword's code) that the copy for
    /// `half` uses.
    fn mask(&self, c: u8, half: Half) -> u8 {
        if c == NULL {
            NULL
        } else if half.high() {
            self.data(c + 1, half)
        } else {
            self.data(c, half)
        }
    }

    /// A scalar register code outside the runs: the console's EXEC is E.
    fn scalar(&self, c: u8) -> u8 {
        match c {
            EXEC_LO => self.e,
            EXEC_HI => self.e + 1,
            _ => c,
        }
    }
}

/// The console code of the mask dword a copy for `half` uses (for ordering).
fn mask_code(c: u8, half: Half) -> u8 {
    if half.high() { c + 1 } else { c }
}

/// A 9-bit source field of a copy for `half`, of `dwords` of data (a lane mask goes through
/// [`mask_source`]).
fn data_source(code: u32, dwords: u8, half: Half, x: &Spares, copy: &mut Part) -> Result<u32, Why> {
    match code {
        0..=127 => {
            let c = code as u8;
            if c == NULL {
                return Ok(code);
            }
            if dwords == 1 {
                copy.reads.push(c);
                return Ok(u32::from(x.data(c, half)));
            }
            copy.reads.extend((0..dwords).map(|k| c + k));
            match c {
                EXEC_LO => Ok(u32::from(x.e)),
                VCC_LO if half == Half::HighSwapped => Err("VCC as 64-bit data of a vector instruction"),
                _ => Ok(code),
            }
        }
        251 | 252 | 254 => Err("vccz, execz or lds_direct as an operand"),
        253 => {
            copy.reads.push(SCC);
            Ok(code)
        }
        128..=255 => Ok(code),
        _ => Ok(256 + x.reg(code - 256, half)?),
    }
}

/// A lane-mask source field (a carry in, `v_cndmask_b32`'s selector).
fn mask_source(code: u32, half: Half, x: &Spares, copy: &mut Part) -> Result<u32, Why> {
    match code {
        0..=127 => {
            let c = code as u8;
            if c != NULL {
                copy.reads.push(mask_code(c, half));
            }
            Ok(u32::from(x.mask(c, half)))
        }
        128 => Ok(code),
        // A positive inline integer or a literal is zero above bit 31: the high half's
        // lanes see 0. A negative inline integer is all ones in both dwords.
        129..=192 | 255 if half.high() => Ok(128),
        129..=192 | 255 => Ok(code),
        193..=208 => Ok(code),
        _ => Err("a float or special constant as a lane mask"),
    }
}

/// The copy of VALU instruction `inst` for `half`; `pair` learns whether it writes EXEC.
fn vector_copy(inst: &Instruction, name: &str, half: Half, x: &Spares, pair: &mut Pair) -> Result<Part, Why> {
    let Fields::Valu(v) = inst.fields(true) else {
        return Err("a vector instruction without vector fields");
    };
    let mut copy = Part::default();
    let mut w = inst.words.clone();
    let carry_in = name.ends_with("_co_ci_u32") || name == "v_cndmask_b32";
    let dwords = |i: usize| match v.src.get(i) {
        Some(&Operand::Scalar { dwords, .. } | &Operand::Vector { dwords, .. }) => dwords,
        _ => 1,
    };
    let reads_vcc = |c: &mut Part| c.reads.push(mask_code(VCC_LO, half));
    match inst.encoding {
        Encoding::Vop1 | Encoding::Vop2 | Encoding::Vopc => {
            let src0 = w[0] & 0x1FF;
            let has_vsrc1 = inst.encoding != Encoding::Vop1;
            let mut vsrc1_scalar = false;
            match src0 {
                // SDWA: the second word holds src0 and the selects
                0xF9 => {
                    let mut ext = w[1];
                    let s0 = ext & 0xFF;
                    let s0 = if ext >> 23 & 1 == 1 {
                        data_source(s0, dwords(0), half, x, &mut copy)? & 0xFF
                    } else {
                        x.reg(s0, half)?
                    };
                    ext = ext & !0xFF | s0;
                    vsrc1_scalar = ext >> 31 & 1 == 1;
                    if inst.encoding == Encoding::Vopc && name.starts_with("v_cmpx") {
                        // (GFX10: a compare into EXEC writes EXEC alone, in SDWA too)
                        if ext >> 15 & 1 == 1 {
                            return Err("an SDWA v_cmpx with a scalar destination");
                        }
                        pair.exec = true;
                    } else if inst.encoding == Encoding::Vopc {
                        if ext >> 15 & 1 == 1 {
                            let d = (ext >> 8 & 0x7F) as u8;
                            if d != NULL {
                                copy.writes.push(mask_code(d, half));
                            }
                            ext = ext & !(0x7F << 8) | u32::from(x.mask(d, half)) << 8;
                        } else {
                            copy.writes.push(mask_code(VCC_LO, half));
                            if half == Half::High {
                                // the upper dword of VCC, named
                                ext = ext & !(0xFF << 8) | 1 << 15 | u32::from(VCC_HI) << 8;
                            }
                        }
                    }
                    w[1] = ext;
                }
                // DPP16, DPP8 and DPP8 with fetch-inactive: src0 is a VGPR in the second word
                0xFA | 0xE9 | 0xEA => {
                    w[1] = w[1] & !0xFF | x.reg(w[1] & 0xFF, half)?;
                }
                _ => {
                    w[0] = w[0] & !0x1FF | data_source(src0, dwords(0), half, x, &mut copy)?;
                }
            }
            if has_vsrc1 {
                let s1 = w[0] >> 9 & 0xFF;
                let s1 = if vsrc1_scalar {
                    data_source(s1, dwords(1), half, x, &mut copy)? & 0xFF
                } else {
                    x.reg(s1, half)?
                };
                w[0] = w[0] & !(0xFF << 9) | s1 << 9;
            }
            match inst.encoding {
                Encoding::Vopc if src0 != 0xF9 => {
                    if name.starts_with("v_cmpx") {
                        pair.exec = true;
                    } else {
                        copy.writes.push(mask_code(VCC_LO, half));
                    }
                }
                Encoding::Vopc => {}
                _ => {
                    let d = w[0] >> 17 & 0xFF;
                    w[0] = w[0] & !(0xFF << 17) | x.reg(d, half)? << 17;
                }
            }
            if inst.encoding == Encoding::Vop2 && carry_in {
                reads_vcc(&mut copy);
                if name.ends_with("_co_ci_u32") {
                    copy.writes.push(mask_code(VCC_LO, half));
                }
            }
        }
        Encoding::Vop3 | Encoding::Vop3p => {
            let vop3 = inst.encoding == Encoding::Vop3;
            let compare = vop3 && inst.opcode < 0x100;
            let d = w[0] & 0xFF;
            if compare {
                let d = d as u8;
                if name.starts_with("v_cmpx") {
                    // (GFX10: the destination field names EXEC)
                    if d != EXEC_LO {
                        return Err("a VOP3 v_cmpx with another destination");
                    }
                    pair.exec = true;
                } else {
                    if d == EXEC_LO {
                        pair.exec = true;
                    }
                    if d != NULL {
                        copy.writes.push(mask_code(d, half));
                    }
                }
                w[0] = w[0] & !0xFF | u32::from(x.mask(d, half));
            } else {
                w[0] = w[0] & !0xFF | x.reg(d, half)?;
            }
            if vop3 && v.carry.is_some() {
                let s = (w[0] >> 8 & 0x7F) as u8;
                if s == EXEC_LO {
                    return Err("a carry into EXEC");
                }
                if s != NULL {
                    copy.writes.push(mask_code(s, half));
                }
                w[0] = w[0] & !(0x7F << 8) | u32::from(x.mask(s, half)) << 8;
            }
            let mut second = w[1];
            for i in 0..v.src.len().min(3) {
                if matches!(v.src[i], Operand::Attr { .. }) {
                    return Err("an interpolation");
                }
                let f = second >> (9 * i) & 0x1FF;
                let g = if vop3 && i == 2 && carry_in {
                    mask_source(f, half, x, &mut copy)?
                } else {
                    data_source(f, dwords(i), half, x, &mut copy)?
                };
                second = second & !(0x1FF << (9 * i)) | g << (9 * i);
            }
            w[1] = second;
            // (a literal lane mask became an inline 0 for the high half: its literal goes too)
            if w.len() == 3 && !(0..3).any(|i| second >> (9 * i) & 0x1FF == 255) {
                w.truncate(2);
            }
        }
        _ => return Err("a vector instruction of another encoding"),
    }
    if name.starts_with("v_div_fmas") {
        if half == Half::High {
            return Err(SWAP_VCC);
        }
        reads_vcc(&mut copy);
    }
    // The high copy of an implicit VCC (a VOPC destination, VOP2's carry or selector): the
    // VOP3 form, which can name VCC's upper dword.
    let implicit = match inst.encoding {
        Encoding::Vopc => !name.starts_with("v_cmpx") && w[0] & 0x1FF != 0xF9,
        Encoding::Vop2 => carry_in,
        _ => false,
    };
    if half == Half::High && implicit {
        let src0 = w[0] & 0x1FF;
        if matches!(src0, 0xF9 | 0xFA | 0xE9 | 0xEA) {
            return Err(SWAP_VCC);
        }
        let code = u32::from(gfx10::opcode_of(Encoding::Vop3, name).ok_or("an opcode without a VOP3 form")?);
        let vsrc1 = 256 + (w[0] >> 9 & 0xFF);
        let hi = u32::from(VCC_HI);
        let (d, sdst, src2) = match inst.encoding {
            Encoding::Vopc => (hi, 0, 0),
            _ if name.ends_with("_co_ci_u32") => (w[0] >> 17 & 0xFF, hi, hi),
            _ => (w[0] >> 17 & 0xFF, 0, hi),
        };
        let mut long = vec![0x35 << 26 | code << 16 | sdst << 8 | d, src0 | vsrc1 << 9 | src2 << 18];
        if src0 == 255 {
            long.push(w[1]);
        }
        w = long;
    }
    copy.words = w;
    Ok(copy)
}

/// `v_mbcnt_lo/hi_u32_b32 d, mask, add` (VOP3): lane t counts the mask's bits below it. The
/// low half counts the low dword's (the instruction as it is) and none of the high dword;
/// the high half all 32 bits of the low dword (`v_bcnt_u32_b32`) and the high dword's below
/// it (a low count of that dword).
fn bit_count(inst: &Instruction, name: &str, x: &Spares) -> Result<Pair, Why> {
    if inst.encoding != Encoding::Vop3 {
        return Err("a v_mbcnt outside VOP3");
    }
    let w = &inst.words;
    let literal = w.get(2).copied().unwrap_or(0);
    let src = |code: u32| if code == 255 { Src::Lit(literal) } else { Src::Code(code as u16) };
    let d = w[0] & 0xFF;
    let (f0, f1) = (w[1] & 0x1FF, w[1] >> 9 & 0x1FF);
    let of_high = name == "v_mbcnt_hi_u32_b32";
    let mut pair = Pair::default();
    for half in [Half::Low, Half::High] {
        let mut copy = Part::default();
        let a = data_source(f0, 1, half, x, &mut copy)?;
        let b = data_source(f1, 1, half, x, &mut copy)?;
        let vd = x.reg(d, half)? as u8;
        let mut out = Writer::default();
        match (half, of_high) {
            (Half::Low, false) => out.vop3("v_mbcnt_lo_u32_b32", vd, 0, &[src(a), src(b)]),
            (Half::Low, true) => out.vop1("v_mov_b32", vd, src(b)),
            (_, false) => out.vop3("v_bcnt_u32_b32", vd, 0, &[src(a), src(b)]),
            (_, true) => out.vop3("v_mbcnt_lo_u32_b32", vd, 0, &[src(a), src(b)]),
        }
        copy.words = out.words;
        if half == Half::Low {
            pair.low = copy;
        } else {
            pair.high = copy;
        }
    }
    Ok(pair)
}

/// Whether a vector memory instruction writes memory (LDS included).
fn stores(inst: &Instruction, name: &str) -> bool {
    match inst.encoding {
        Encoding::Ds => !(name.starts_with("ds_read") || name.starts_with("ds_swizzle")),
        Encoding::Mubuf | Encoding::Mtbuf | Encoding::Flat | Encoding::Global | Encoding::Scratch => {
            !name.contains("_load_")
        }
        Encoding::Mimg => {
            !(name.starts_with("image_load")
                || name.starts_with("image_sample")
                || name.starts_with("image_gather")
                || name.starts_with("image_get_")
                || name.starts_with("image_bvh"))
        }
        _ => false,
    }
}

/// The copy of vector memory instruction `inst` for `half`: its VGPR fields moved to the
/// high half's registers for that half.
fn memory_copy(inst: &Instruction, name: &str, half: Half, x: &Spares) -> Result<Part, Why> {
    let mut w = inst.words.clone();
    let mut reads = Vec::new();
    // the VGPR in byte `at` (0-3) of word `word`
    let mut byte = |word: usize, at: u32| -> Result<(), Why> {
        let shift = 8 * at;
        let r = x.reg(w[word] >> shift & 0xFF, half)?;
        w[word] = w[word] & !(0xFF << shift) | r << shift;
        Ok(())
    };
    let mut scalar = |o: &Operand| match *o {
        Operand::Scalar { code: EXEC_LO | EXEC_HI | VCC_LO | VCC_HI, .. } => {
            Err("EXEC or VCC as an operand of a memory instruction")
        }
        Operand::Scalar { code, dwords } if code != NULL => {
            reads.extend(code..code + dwords);
            Ok(())
        }
        _ => Ok(()),
    };
    match inst.fields(true) {
        Fields::Ds { dst, addr, data, gds, .. } => {
            if gds
                || name.contains("addtid")
                || name.starts_with("ds_gws")
                || matches!(name, "ds_append" | "ds_consume" | "ds_ordered_count")
            {
                return Err("an LDS operation on the wave's lanes, or the GDS");
            }
            // (a backward permute reads its own half's lanes: each copy permutes its half,
            // `emit::half_permute`)
            if name.contains("permute") && !(name == "ds_bpermute_b32" && crate::emit::half_permute()) {
                return Err("ds_(b)permute");
            }
            if addr.is_some() {
                byte(1, 0)?;
            }
            for k in 0..data.len() {
                byte(1, 1 + k as u32)?;
            }
            if dst.is_some() {
                byte(1, 3)?;
            }
        }
        Fields::Buffer { data, offen, idxen, lds, soffset, rsrc, .. } => {
            if lds {
                return Err("a buffer load into LDS");
            }
            scalar(&soffset)?;
            scalar(&rsrc)?;
            if offen || idxen {
                byte(1, 0)?;
            }
            if data.is_some() {
                byte(1, 1)?;
            }
        }
        Fields::Image { addr, rsrc, sampler, .. } => {
            scalar(&rsrc)?;
            if let Some(s) = sampler {
                scalar(&s)?;
            }
            byte(1, 1)?;
            byte(1, 0)?;
            // (the NSA form: one more address VGPR a byte from the third word on)
            for i in 1..addr.len() {
                byte(2 + (i - 1) / 4, ((i - 1) % 4) as u32)?;
            }
        }
        Fields::Flat { dst, addr, data, saddr, lds, .. } => {
            if lds || inst.encoding == Encoding::Scratch {
                return Err("scratch, or an LDS load through FLAT");
            }
            if let Some(s) = saddr {
                scalar(&s)?;
            }
            if addr.is_some() {
                byte(1, 0)?;
            }
            if data.is_some() {
                byte(1, 1)?;
            }
            if dst.is_some() {
                byte(1, 3)?;
            }
        }
        _ => return Err("an export or an interpolation"),
    }
    Ok(Part { words: w, reads, writes: Vec::new() })
}

/// The bitwise 64-bit scalar operations: each dword on its own.
const BY_DWORD: &[&str] = &[
    "s_mov_b64",
    "s_cmov_b64",
    "s_not_b64",
    "s_wqm_b64",
    "s_cselect_b64",
    "s_and_b64",
    "s_or_b64",
    "s_xor_b64",
    "s_andn2_b64",
    "s_orn2_b64",
    "s_nand_b64",
    "s_nor_b64",
    "s_xnor_b64",
];

/// The two dwords of a 64-bit scalar source (an inline integer is sign-extended, a literal
/// zero-extended).
fn dword_pair(o: &Operand, x: &Spares) -> Result<(Src, Src), Why> {
    match *o {
        Operand::Scalar { code, .. } if code == NULL => Ok((sgpr(NULL), sgpr(NULL))),
        Operand::Scalar { code, .. } => {
            let c = x.scalar(code);
            Ok((sgpr(c), sgpr(c + 1)))
        }
        Operand::Const(c @ 128..=192) => Ok((Src::Code(u16::from(c)), int(0))),
        Operand::Const(c @ 193..=208) => Ok((Src::Code(u16::from(c)), int(-1))),
        Operand::Literal(l) => Ok((Src::Lit(l), int(0))),
        _ => Err("a float or special constant as a 64-bit scalar operand"),
    }
}

/// A 1-dword scalar source outside the runs.
fn one_dword(o: &Operand, x: &Spares) -> Result<Src, Why> {
    match *o {
        Operand::Scalar { code, .. } => Ok(sgpr(x.scalar(code))),
        Operand::Const(251 | 252 | 254) => Err("vccz, execz or lds_direct as an operand"),
        Operand::Const(c) => Ok(Src::Code(u16::from(c))),
        Operand::Literal(l) => Ok(Src::Lit(l)),
        _ => Err("an operand a scalar instruction cannot have"),
    }
}

fn scalar_dst(o: &Option<Operand>) -> Result<u8, Why> {
    match o {
        Some(Operand::Scalar { code, .. }) => Ok(*code),
        _ => Err("a scalar instruction without its destination"),
    }
}

/// Whether SCC is live before and after each instruction of `list` (in offset order).
fn scc_liveness(list: &[Instruction], next: &[Vec<usize>], vgprs: u16) -> (Vec<bool>, Vec<bool>) {
    let n = list.len();
    let mut reads = vec![false; n];
    let mut writes = vec![false; n];
    for (i, inst) in list.iter().enumerate() {
        if let Some((r, w)) = crate::ir::machine_effects(inst, true, vgprs) {
            reads[i] = r.contains(&Reg::Scc);
            writes[i] = w.contains(&Reg::Scc);
        }
        // (SCC as a VALU operand is not an IR read of it in every form)
        if let Fields::Valu(v) = inst.fields(true)
            && v.src.contains(&Operand::Const(253))
        {
            reads[i] = true;
        }
    }
    let mut before = vec![false; n];
    let mut after = vec![false; n];
    loop {
        let mut changed = false;
        for i in (0..n).rev() {
            let out = next[i].iter().any(|&s| before[s]);
            let inn = reads[i] || out && !writes[i];
            if out != after[i] || inn != before[i] {
                after[i] = out;
                before[i] = inn;
                changed = true;
            }
        }
        if !changed {
            return (before, after);
        }
    }
}

/// The rewrite under way: the code so far and the run of vector instructions not yet
/// written out.
struct Rewrite<'a> {
    x: Spares,
    out: Writer,
    run: Vec<Pair>,
    list: &'a [Instruction],
    /// The console's `s_getpc_b64`s: (word of the literal, console offset, word of our getpc).
    getpc: Vec<(usize, usize, usize)>,
    /// Host EXEC may not be E.lo | E.hi ([`Rewrite::settle`]).
    dirty: bool,
    /// Scalar code wrote E since host EXEC was last E.lo | E.hi.
    e_written: bool,
    /// Console instructions whose branches go as far jumps.
    far: &'a HashSet<usize>,
}

impl Rewrite<'_> {
    /// Host EXEC back to E.lo | E.hi where SCC is free. Not for the program's sake (scalar
    /// code reads E, never EXEC) but for the translation's: a mask written while EXEC holds
    /// every lane it may have is one whose ballot there gives all of it. Where scalar code
    /// wrote E since, E's dwords are ANDed with EXEC again: the same values, now written
    /// where EXEC holds all their lanes.
    fn settle(&mut self, scc_live: bool) {
        if !self.dirty || scc_live {
            return;
        }
        let e = self.x.e;
        self.out.sop2("s_or_b32", EXEC_LO, sgpr(e), sgpr(e + 1));
        if self.e_written {
            self.out.sop2("s_and_b32", e, sgpr(e), sgpr(EXEC_LO));
            self.out.sop2("s_and_b32", e + 1, sgpr(e + 1), sgpr(EXEC_LO));
            self.e_written = false;
        }
        self.dirty = false;
    }

    /// A branch of console instruction `origin` to console offset `to`; a far jump where
    /// `origin` is in [`Rewrite::far`] (SCC must then be free).
    fn jump(&mut self, name: &str, to: usize, origin: usize, scc_live: bool) -> Result<(), Why> {
        if !self.far.contains(&origin) {
            self.out.branch(name, to, origin);
            return Ok(());
        }
        if scc_live {
            return Err("a far branch where SCC is live");
        }
        if name != "s_branch" {
            let opposite = match name {
                "s_cbranch_scc0" => "s_cbranch_scc1",
                "s_cbranch_scc1" => "s_cbranch_scc0",
                "s_cbranch_execz" => "s_cbranch_execnz",
                "s_cbranch_execnz" => "s_cbranch_execz",
                "s_cbranch_vccz" => "s_cbranch_vccnz",
                "s_cbranch_vccnz" => "s_cbranch_vccz",
                _ => return Err("a far branch of another kind"),
            };
            // over the five words of the far jump
            self.out.sopp(opposite, 5);
        }
        self.out.far_jump(self.x.jump, to);
        Ok(())
    }

    fn keep_scc(&mut self, live: bool) {
        if live {
            self.out.sop2("s_cselect_b32", self.x.scc, int(1), int(0));
        }
    }

    fn bring_back_scc(&mut self, live: bool) {
        if live {
            self.out.sopc("s_cmp_lg_u32", sgpr(self.x.scc), int(0));
        }
    }

    fn swap_vcc(&mut self) {
        let s = self.x.swap;
        self.out.sop1("s_mov_b32", s, sgpr(VCC_LO));
        self.out.sop1("s_mov_b32", VCC_LO, sgpr(VCC_HI));
        self.out.sop1("s_mov_b32", VCC_HI, sgpr(s));
    }

    /// Whether scalar instruction `inst` may go ahead of the run not yet written: plain
    /// scalar arithmetic or a scalar load that reads nothing the run writes and writes
    /// nothing it reads or writes (EXEC, which every vector instruction reads, included).
    fn goes_ahead(&self, inst: &Instruction, name: &str) -> bool {
        if self.run.is_empty() {
            return true;
        }
        let plain = match inst.encoding {
            Encoding::Sop1 | Encoding::Sop2 | Encoding::Sopc | Encoding::Sopk => {
                !(name.contains("exec")
                    || matches!(name, "s_getpc_b64" | "s_setpc_b64" | "s_call_b64" | "s_swappc_b64" | "s_rfe_b64")
                    || name.starts_with("s_setreg")
                    || name.starts_with("s_getreg")
                    || name.starts_with("s_movrel"))
            }
            Encoding::Smem => name.starts_with("s_load") || name.starts_with("s_buffer_load"),
            _ => false,
        };
        if !plain {
            return false;
        }
        let Some((r, w)) = crate::ir::machine_effects(inst, true, 0) else {
            return false;
        };
        let code = |reg: &Reg| match *reg {
            Reg::S(c) => Some(c),
            Reg::Scc => Some(SCC),
            Reg::V(_) => None,
        };
        let r: Vec<u8> = r.iter().filter_map(code).collect();
        let w: Vec<u8> = w.iter().filter_map(code).collect();
        // (nor SCC where the run reads it: the rewrite of a scalar instruction may change SCC,
        // restoring it only where the console reads it after that instruction)
        if r.iter().chain(&w).any(|&c| matches!(c, EXEC_LO | EXEC_HI))
            || self.run.iter().any(|p| p.low.reads.contains(&SCC) || p.high.reads.contains(&SCC))
        {
            return false;
        }
        self.run.iter().all(|p| {
            [&p.low, &p.high].iter().all(|c| {
                !c.writes.iter().any(|g| r.contains(g) || w.contains(g)) && !c.reads.iter().any(|g| w.contains(g))
            })
        })
    }

    /// Whether `p` can join the run without reordering what the console orders: the run's
    /// high copies all come after `p`'s low copy.
    fn joins(&self, p: &Pair) -> bool {
        if self.run.is_empty() {
            return true;
        }
        if p.alone || p.high_first || self.run.iter().any(|q| q.alone || q.exec || q.high_first) {
            return false;
        }
        let meet = |a: &[u8], b: &[u8]| a.iter().any(|r| b.contains(r));
        self.run.iter().all(|q| {
            !meet(&p.low.writes, &q.high.reads) && !meet(&p.low.writes, &q.high.writes) && !meet(&q.high.writes, &p.low.reads)
        })
    }

    fn push(&mut self, p: Pair) {
        if !self.joins(&p) {
            self.flush();
        }
        let last = p.exec || p.alone || p.high_first;
        self.run.push(p);
        if last {
            self.flush();
        }
    }

    /// Writes the run out: lanes 0..31, then lanes 32..63 (the other way round for a pair
    /// whose high copy goes first, which is a run of its own).
    fn flush(&mut self) {
        if self.run.is_empty() {
            return;
        }
        let run = std::mem::take(&mut self.run);
        let exec = run.iter().any(|p| p.exec);
        let swap = run.iter().any(|p| p.swap);
        if run.iter().any(|p| p.high_first) {
            self.high_copies(&run, exec, swap);
            self.low_copies(&run, exec);
        } else {
            self.low_copies(&run, exec);
            self.high_copies(&run, exec, swap);
        }
        self.dirty = true;
    }

    fn low_copies(&mut self, run: &[Pair], exec: bool) {
        let e = self.x.e;
        self.out.sop1("s_mov_b32", EXEC_LO, sgpr(e));
        for p in run {
            self.out.raw(&p.low.words);
        }
        if exec {
            self.out.sop1("s_mov_b32", e, sgpr(EXEC_LO));
        }
    }

    fn high_copies(&mut self, run: &[Pair], exec: bool, swap: bool) {
        let e = self.x.e;
        if swap {
            self.swap_vcc();
        }
        self.out.sop1("s_mov_b32", EXEC_LO, sgpr(e + 1));
        for p in run {
            self.out.raw(&p.high.words);
        }
        if exec {
            self.out.sop1("s_mov_b32", e + 1, sgpr(EXEC_LO));
        }
        if swap {
            self.swap_vcc();
        }
    }

    /// Lane reads and writes: each lane is in its half's register.
    fn lane_access(&mut self, inst: &Instruction, name: &str, live: bool) -> Result<(), Why> {
        let Fields::Valu(v) = inst.fields(true) else {
            return Err("a lane access without vector fields");
        };
        let x = self.x;
        let e = x.e;
        let [t0, t1, t2] = x.t;
        let literal = match inst.encoding {
            Encoding::Vop1 => inst.words.get(1).copied(),
            _ => inst.words.get(2).copied(),
        };
        let src = |o: &Operand| -> Result<Src, Why> {
            match *o {
                Operand::Literal(_) => Ok(Src::Lit(literal.unwrap_or(0))),
                ref o => one_dword(o, &x),
            }
        };
        match name {
            "v_readfirstlane_b32" => {
                let d = x.scalar(scalar_dst(&v.dst)?);
                let Some(&Operand::Vector { reg, .. }) = v.src.first() else {
                    let s = src(v.src.first().ok_or("an operand")?)?;
                    self.out.sop1("s_mov_b32", d, s);
                    return Ok(());
                };
                let upper = x.upper8(reg)?;
                // the first lane of each half, then the low one's if the low half has any
                self.out.sop1("s_mov_b32", EXEC_LO, sgpr(e));
                self.out.vop1("v_readfirstlane_b32", t0, vgpr(reg));
                self.out.sop1("s_mov_b32", EXEC_LO, sgpr(e + 1));
                self.out.vop1("v_readfirstlane_b32", t1, vgpr(upper));
                self.keep_scc(live);
                self.out.sopc("s_cmp_lg_u32", sgpr(e), int(0));
                self.out.sop2("s_cselect_b32", d, sgpr(t0), sgpr(t1));
                self.bring_back_scc(live);
                self.dirty = true;
            }
            "v_readlane_b32" => {
                let d = x.scalar(scalar_dst(&v.dst)?);
                let Some(&Operand::Vector { reg, .. }) = v.src.first() else {
                    let s = src(v.src.first().ok_or("an operand")?)?;
                    self.out.sop1("s_mov_b32", d, s);
                    return Ok(());
                };
                let upper = x.upper8(reg)?;
                match v.src.get(1) {
                    Some(&Operand::Const(c @ 128..=192)) => {
                        let lane = i32::from(c - 128) & 63;
                        let (r, lane) = if lane < 32 { (reg, lane) } else { (upper, lane - 32) };
                        self.out.vop3("v_readlane_b32", d, 0, &[vgpr(r), int(lane)]);
                    }
                    Some(&Operand::Scalar { code, .. }) => {
                        let l = x.scalar(code);
                        self.keep_scc(live);
                        self.out.sop2("s_and_b32", t2, sgpr(l), int(31));
                        self.out.vop3("v_readlane_b32", t0, 0, &[vgpr(reg), sgpr(t2)]);
                        self.out.vop3("v_readlane_b32", t1, 0, &[vgpr(upper), sgpr(t2)]);
                        self.out.sopc("s_bitcmp1_b32", sgpr(l), int(5));
                        self.out.sop2("s_cselect_b32", d, sgpr(t1), sgpr(t0));
                        self.bring_back_scc(live);
                    }
                    _ => return Err("a lane read of a lane given otherwise"),
                }
            }
            "v_writelane_b32" => {
                let Some(Operand::Vector { reg, .. }) = v.dst else {
                    return Err("a lane write outside a VGPR");
                };
                let upper = x.upper8(reg)?;
                let s = src(v.src.first().ok_or("an operand")?)?;
                match v.src.get(1) {
                    Some(&Operand::Const(c @ 128..=192)) => {
                        let lane = i32::from(c - 128) & 63;
                        let (r, lane) = if lane < 32 { (reg, lane) } else { (upper, lane - 32) };
                        self.out.vop3("v_writelane_b32", r, 0, &[s, int(lane)]);
                    }
                    Some(&Operand::Scalar { code, .. }) => {
                        // both halves written: the lane's new value in the half that holds
                        // it, its old one in the other
                        let l = x.scalar(code);
                        self.keep_scc(live);
                        self.out.sop2("s_and_b32", t2, sgpr(l), int(31));
                        self.out.vop3("v_readlane_b32", t0, 0, &[vgpr(reg), sgpr(t2)]);
                        self.out.vop3("v_readlane_b32", t1, 0, &[vgpr(upper), sgpr(t2)]);
                        self.out.sopc("s_bitcmp1_b32", sgpr(l), int(5));
                        self.out.sop2("s_cselect_b32", t0, sgpr(t0), s);
                        self.out.sop2("s_cselect_b32", t1, s, sgpr(t1));
                        self.out.vop3("v_writelane_b32", reg, 0, &[sgpr(t0), sgpr(t2)]);
                        self.out.vop3("v_writelane_b32", upper, 0, &[sgpr(t1), sgpr(t2)]);
                        self.bring_back_scc(live);
                    }
                    _ => return Err("a lane write to a lane given otherwise"),
                }
            }
            _ => return Err("a lane access of another kind"),
        }
        Ok(())
    }

    /// Scalar instruction `i` of the list, the console's EXEC renamed E.
    fn scalar_inst(&mut self, i: usize, name: &str, live: bool, flow: gfx10::Flow) -> Result<(), Why> {
        let list = self.list;
        let inst = &list[i];
        let x = self.x;
        let e = x.e;
        let [t0, t1, t2] = x.t;
        let next = inst.offset + 4 * inst.words.len();
        let target = || (next as i64 + 4 * i64::from(inst.words[0] as u16 as i16)) as usize;
        if inst.encoding == Encoding::Sopp {
            match name {
                "s_branch" | "s_cbranch_scc0" | "s_cbranch_scc1" => self.jump(name, target(), inst.offset, live)?,
                "s_cbranch_execz" | "s_cbranch_execnz" | "s_cbranch_vccz" | "s_cbranch_vccnz" => {
                    let to = target();
                    let (lo, hi) = if name.contains("exec") { (e, e + 1) } else { (VCC_LO, VCC_HI) };
                    let when_zero = !name.ends_with("nz");
                    let (zero, some) = ("s_cbranch_execz", "s_cbranch_execnz");
                    if !live {
                        // (host EXEC already is E.lo | E.hi when settled)
                        if lo != e || self.dirty {
                            self.out.sop2("s_or_b32", EXEC_LO, sgpr(lo), sgpr(hi));
                        }
                        self.jump(if when_zero { zero } else { some }, to, inst.offset, live)?;
                        self.dirty = lo != e;
                    } else {
                        // (SCC stays the console's: one dword at a time, through EXEC)
                        self.out.sop1("s_mov_b32", EXEC_LO, sgpr(lo));
                        if when_zero {
                            self.out.branch(some, next, inst.offset);
                        } else {
                            self.jump(some, to, inst.offset, live)?;
                        }
                        self.out.sop1("s_mov_b32", EXEC_LO, sgpr(hi));
                        self.jump(if when_zero { zero } else { some }, to, inst.offset, live)?;
                        self.dirty = true;
                    }
                }
                n if n.starts_with("s_cbranch") => return Err("a debugger branch"),
                "s_endpgm" | "s_endpgm_saved" | "s_code_end" | "s_barrier" | "s_icache_inv" | "s_sendmsg"
                | "s_sendmsghalt" | "s_wakeup" | "s_round_mode" | "s_denorm_mode" | "s_ttracedata" => {
                    self.out.raw(&inst.words);
                }
                _ => return Err("a program-control instruction"),
            }
            return Ok(());
        }
        if inst.encoding == Encoding::Smem {
            let exec = |o: &Operand| matches!(*o, Operand::Scalar { code: EXEC_LO | EXEC_HI, .. });
            if let Fields::Smem { data, base, soffset, .. } = inst.fields(true)
                && (data.as_ref().is_some_and(exec) || exec(&base) || exec(&soffset))
            {
                return Err("EXEC as an operand of a scalar memory instruction");
            }
            self.out.raw(&inst.words);
            return Ok(());
        }
        let Fields::Sop { dst, src, .. } = inst.fields(true) else {
            return Err("a scalar instruction of another encoding");
        };
        if name == "s_getpc_b64" {
            // our own getpc, moved to where the console's would point (its code is put
            // after ours, [`fold`])
            let d = scalar_dst(&dst)?;
            let at = self.out.words.len();
            self.out.sop1("s_getpc_b64", d, int(0));
            self.keep_scc(live);
            let literal = self.out.words.len() + 1;
            self.out.sop2("s_add_u32", d, sgpr(d), Src::Lit(0));
            self.out.sop2("s_addc_u32", d + 1, sgpr(d + 1), int(0));
            self.bring_back_scc(live);
            self.getpc.push((literal, inst.offset, at));
            return Ok(());
        }
        if name == "s_setpc_b64" {
            return match flow {
                gfx10::Flow::Jump(to) => self.jump("s_branch", to, inst.offset, live),
                _ => Err("an indirect jump"),
            };
        }
        if matches!(name, "s_call_b64" | "s_swappc_b64" | "s_rfe_b64") || name.starts_with("s_movrel") {
            return Err("a call or a relative register move");
        }
        let first = src.first();
        if let Some(stem) = name.strip_suffix("_saveexec_b64").or_else(|| name.strip_suffix("_wrexec_b64")) {
            let saves_old = name.contains("saveexec");
            let s = dword_pair(first.ok_or("an operand")?, &x)?;
            let d = scalar_dst(&dst)?;
            // (the 32-bit operation, whether EXEC is its first operand)
            let (op32, exec_first) = match stem {
                "s_and" => ("s_and_b32", false),
                "s_or" => ("s_or_b32", false),
                "s_xor" => ("s_xor_b32", false),
                "s_andn2" => ("s_andn2_b32", false),
                "s_orn2" => ("s_orn2_b32", false),
                "s_nand" => ("s_nand_b32", false),
                "s_nor" => ("s_nor_b32", false),
                "s_xnor" => ("s_xnor_b32", false),
                "s_andn1" => ("s_andn2_b32", true),
                "s_orn1" => ("s_orn2_b32", true),
                _ => return Err("an EXEC operation the rewrite does not know"),
            };
            for (k, (t, sk)) in [(t0, s.0), (t1, s.1)].into_iter().enumerate() {
                let ek = sgpr(e + k as u8);
                if exec_first {
                    self.out.sop2(op32, t, ek, sk);
                } else {
                    self.out.sop2(op32, t, sk, ek);
                }
            }
            let d = (d != NULL).then(|| x.scalar(d));
            if saves_old && let Some(d) = d {
                self.out.sop1("s_mov_b32", d, sgpr(e));
                self.out.sop1("s_mov_b32", d + 1, sgpr(e + 1));
            }
            self.out.sop1("s_mov_b32", e, sgpr(t0));
            self.out.sop1("s_mov_b32", e + 1, sgpr(t1));
            if !saves_old && let Some(d) = d {
                self.out.sop1("s_mov_b32", d, sgpr(t0));
                self.out.sop1("s_mov_b32", d + 1, sgpr(t1));
            }
            if live {
                // SCC: whether the new EXEC has any lane
                self.out.sop2("s_or_b32", t2, sgpr(t0), sgpr(t1));
            }
            return Ok(());
        }
        if name.ends_with("exec_b32") {
            return Err("a wave32 EXEC operation in a wave64 program");
        }
        if BY_DWORD.contains(&name) {
            let op32 = name.replace("_b64", "_b32");
            let d = scalar_dst(&dst)?;
            let sets_scc = crate::ir::machine_effects(inst, true, 0).is_some_and(|(_, w)| w.contains(&Reg::Scc));
            let (dl, dh) = if d == NULL {
                (t0, t1)
            } else {
                let d = x.scalar(d);
                (d, d + 1)
            };
            let pairs: Vec<(Src, Src)> = src.iter().map(|s| dword_pair(s, &x)).collect::<Result<_, _>>()?;
            for (k, dk) in [dl, dh].into_iter().enumerate() {
                let pick = |p: &(Src, Src)| if k == 0 { p.0 } else { p.1 };
                match (inst.encoding, pairs.as_slice()) {
                    (Encoding::Sop1, [a]) => self.out.sop1(&op32, dk, pick(a)),
                    (Encoding::Sop2, [a, b]) => self.out.sop2(&op32, dk, pick(a), pick(b)),
                    _ => return Err("a 64-bit operation of unexpected operands"),
                }
            }
            if sets_scc && live {
                self.out.sop2("s_or_b32", t2, sgpr(dl), sgpr(dh));
            }
            return Ok(());
        }
        if matches!(name, "s_bcnt1_i32_b64" | "s_bcnt0_i32_b64") {
            let (lo, hi) = dword_pair(first.ok_or("an operand")?, &x)?;
            let d = scalar_dst(&dst)?;
            if d == NULL {
                return Err("a bit count into null");
            }
            let d = x.scalar(d);
            let op32 = name.replace("_b64", "_b32");
            self.out.sop1(&op32, t0, lo);
            self.out.sop1(&op32, t1, hi);
            self.out.sop2("s_add_u32", d, sgpr(t0), sgpr(t1));
            if live {
                self.out.sopc("s_cmp_lg_u32", sgpr(d), int(0));
            }
            return Ok(());
        }
        if name == "s_ff1_i32_b64" {
            let (lo, hi) = dword_pair(first.ok_or("an operand")?, &x)?;
            let d = scalar_dst(&dst)?;
            if d == NULL {
                return Err("a first set bit into null");
            }
            let d = x.scalar(d);
            self.keep_scc(live);
            self.out.sop1("s_ff1_i32_b32", t0, lo);
            self.out.sop1("s_ff1_i32_b32", t1, hi);
            // (-1, no bit in the high dword, stays -1)
            self.out.sop2("s_or_b32", t1, sgpr(t1), int(32));
            self.out.sopc("s_cmp_lg_u32", lo, int(0));
            self.out.sop2("s_cselect_b32", d, sgpr(t0), sgpr(t1));
            self.bring_back_scc(live);
            return Ok(());
        }
        // Anything else is the console's operation with EXEC renamed. (A 64-bit operation left
        // whole on a mask reads it as a number; the translation of a wave32 program takes each
        // dword of it as a mask of its own, which E's two dwords are.)
        let mut w = inst.words.clone();
        let rename = |word: u32, shift: u32, bits: u32| -> Result<u32, Why> {
            let mask = (1u32 << bits) - 1;
            let c = word >> shift & mask;
            let renamed = match c {
                251 | 252 | 254 if bits == 8 => return Err("vccz, execz or lds_direct as an operand"),
                0..=127 => u32::from(x.scalar(c as u8)),
                _ => c,
            };
            Ok(word & !(mask << shift) | renamed << shift)
        };
        match inst.encoding {
            Encoding::Sop1 => {
                w[0] = rename(w[0], 16, 7)?;
                w[0] = rename(w[0], 0, 8)?;
            }
            Encoding::Sop2 => {
                w[0] = rename(w[0], 16, 7)?;
                w[0] = rename(w[0], 8, 8)?;
                w[0] = rename(w[0], 0, 8)?;
            }
            Encoding::Sopc => {
                w[0] = rename(w[0], 8, 8)?;
                w[0] = rename(w[0], 0, 8)?;
            }
            Encoding::Sopk => {
                w[0] = rename(w[0], 16, 7)?;
            }
            _ => return Err("a scalar instruction of another encoding"),
        }
        self.out.raw(&w);
        Ok(())
    }
}

/// Scalar registers no instruction of the program names: two even-aligned pairs, then five
/// more, from the trap temporaries first and then from the top of the SGPRs down.
fn spare_sgprs(list: &[Instruction]) -> Result<([u8; 2], [u8; 5]), Why> {
    let mut used = [false; 128];
    let mut mark = |o: &Operand| {
        if let Operand::Scalar { code, dwords } = *o
            && code < 128
        {
            for c in code..(code + dwords).min(128) {
                used[usize::from(c)] = true;
            }
        }
    };
    for inst in list {
        match inst.fields(true) {
            Fields::Sop { dst, src, .. } => dst.iter().chain(src.iter()).for_each(&mut mark),
            Fields::Smem { data, base, soffset, .. } => data.iter().chain([&base, &soffset]).for_each(&mut mark),
            Fields::Valu(v) => v.dst.iter().chain(v.carry.iter()).chain(v.src.iter()).for_each(&mut mark),
            Fields::Buffer { rsrc, soffset, .. } => [rsrc, soffset].iter().for_each(&mut mark),
            Fields::Image { rsrc, sampler, .. } => std::iter::once(&rsrc).chain(sampler.iter()).for_each(&mut mark),
            Fields::Flat { saddr, .. } => saddr.iter().for_each(&mut mark),
            _ => {}
        }
    }
    let order: Vec<u8> = (108..=123).chain((0..=105).rev()).collect();
    let mut pairs = [0u8; 2];
    for p in &mut pairs {
        let c = order
            .iter()
            .copied()
            .find(|&c| c % 2 == 0 && c < 124 && !used[usize::from(c)] && !used[usize::from(c + 1)])
            .ok_or("no spare scalar pair")?;
        used[usize::from(c)] = true;
        used[usize::from(c + 1)] = true;
        *p = c;
    }
    let mut rest = [0u8; 5];
    let mut found = 0;
    for &c in &order {
        if found == rest.len() {
            break;
        }
        if !used[usize::from(c)] {
            rest[found] = c;
            used[usize::from(c)] = true;
            found += 1;
        }
    }
    if found < rest.len() {
        return Err("no spare scalars");
    }
    Ok((pairs, rest))
}

/// What [`fold`] made of a program, for the log.
#[derive(Debug, Clone, Copy, Default)]
pub struct Folded {
    pub console_vgprs: u16,
    pub host_threads: u32,
}

/// The console's thread ids of both halves into v0..v2 and their high-half registers, and
/// E. `tmp` is the first of the rewrite's own VGPRs: the two halves' flat ids go there.
fn prologue(out: &mut Writer, x: &Spares, threads: [u32; 3], ids: u8, flat_x: bool, group: u32) {
    let n = x.n;
    let tmp = 2 * n;
    let (lo, hi) = (tmp, tmp + 1);
    let [tx, ty, tz] = threads;
    // host flat id h (the host group is one dimension): low half's console id
    // (h / 32) * 64 + h % 32, high half's that + 32
    out.vop1("v_mov_b32", hi, vgpr(0));
    out.vop3("v_lshrrev_b32", lo, 0, &[int(5), vgpr(hi)]);
    out.vop3("v_and_b32", hi, 0, &[int(31), vgpr(hi)]);
    out.vop3("v_lshl_or_b32", lo, 0, &[vgpr(lo), int(6), vgpr(hi)]);
    out.vop3("v_or_b32", hi, 0, &[int(32), vgpr(lo)]);
    for (flat, base) in [(lo, 0u8), (hi, n)] {
        if flat_x {
            out.vop1("v_mov_b32", base, vgpr(flat));
            continue;
        }
        let (bits_x, bits_y) = (tx.trailing_zeros() as i32, ty.trailing_zeros() as i32);
        if ids >= 2 {
            if tz == 1 {
                out.vop3("v_lshrrev_b32", base + 1, 0, &[int(bits_x), vgpr(flat)]);
            } else {
                out.vop3("v_bfe_u32", base + 1, 0, &[vgpr(flat), int(bits_x), int(bits_y)]);
            }
        }
        if ids >= 3 {
            out.vop3("v_lshrrev_b32", base + 2, 0, &[int(bits_x + bits_y), vgpr(flat)]);
        }
        out.vop3("v_bfe_u32", base, 0, &[vgpr(flat), int(0), int(bits_x)]);
    }
    let e = x.e;
    if group.is_multiple_of(64) {
        out.sop1("s_mov_b32", e, sgpr(EXEC_LO));
        out.sop1("s_mov_b32", e + 1, sgpr(EXEC_LO));
    } else {
        // the console's last wave is not full: its lanes past the group's end are not run
        out.vop3("v_cmp_gt_u32", e, 0, &[int(group as i32), vgpr(lo)]);
        out.vop3("v_cmp_gt_u32", e + 1, 0, &[int(group as i32), vgpr(hi)]);
    }
}

/// `native` (a console wave64 compute program) as a wave32 program of the same effects for a
/// host of 32-lane waves (see the module). Fails, with the console offset, on what the
/// rewrite does not cover.
pub fn fold(native: &NativeProgram) -> Result<(NativeProgram, Folded), (usize, Why)> {
    let StageIo::Cs(cs) = &native.io else {
        return Err((0, "not a compute program"));
    };
    if native.stage != HwStage::Cs || !native.wave64 {
        return Err((0, "not a wave64 compute program"));
    }
    if crate::spill::is_spilled(native) {
        return Err((0, "a spilled user-data table"));
    }
    let n = native.vgprs;
    if !fits(n) {
        return Err((0, "more VGPRs than two lanes a host lane can hold"));
    }
    let code = native.patched_code();
    let list = gfx10::decode(&code).map_err(|_| (0, "code that does not decode"))?;
    let threads = cs.threads;
    let [tx, ty, tz] = threads;
    let group = tx * ty * tz;
    if group == 0 {
        return Err((0, "an empty thread group"));
    }
    let ids = cs.thread_id_vgprs();
    let flat_x = ty * tz == 1;
    if !flat_x && !(tx.is_power_of_two() && (ty.is_power_of_two() || tz == 1)) {
        return Err((0, "a thread group whose sides are not powers of two"));
    }
    let host = group.div_ceil(64) * 32;

    // control flow: each instruction's successors, and where blocks start
    let index: HashMap<usize, usize> = list.iter().enumerate().map(|(i, inst)| (inst.offset, i)).collect();
    let mut next = Vec::with_capacity(list.len());
    let mut flows = Vec::with_capacity(list.len());
    let mut leaders: HashSet<usize> = HashSet::new();
    for inst in &list {
        let flow = gfx10::control(inst, code.len(), |at| list[..list.partition_point(|i| i.offset < at)].last())
            .map_err(|_| (inst.offset, "control flow that does not decode"))?;
        let after = || index.get(&(inst.offset + 4 * inst.words.len())).copied();
        let s: Vec<usize> = match flow {
            gfx10::Flow::Next => after().into_iter().collect(),
            gfx10::Flow::Stop => Vec::new(),
            gfx10::Flow::Jump(t) => index.get(&t).copied().into_iter().collect(),
            gfx10::Flow::Branch(t) => index.get(&t).copied().into_iter().chain(after()).collect(),
        };
        if let gfx10::Flow::Jump(t) | gfx10::Flow::Branch(t) = flow {
            leaders.insert(t);
        }
        if flow != gfx10::Flow::Next {
            leaders.insert(inst.offset + 4 * inst.words.len());
        }
        next.push(s);
        flows.push(flow);
    }
    let (live_before, live_after) = scc_liveness(&list, &next, n);

    let ([e, jump], rest) = spare_sgprs(&list).map_err(|w| (0, w))?;
    let x = Spares {
        n: n as u8,
        e,
        scc: rest[0],
        swap: rest[1],
        t: [rest[2], rest[3], rest[4]],
        jump,
    };
    // (words, getpc fix-ups, console instructions whose branches did not reach)
    type Written = (Vec<u32>, Vec<(usize, usize, usize)>, Vec<usize>);
    let write = |far: &HashSet<usize>| -> Result<Written, (usize, Why)> {
        let mut f = Rewrite {
            x,
            out: Writer::default(),
            run: Vec::new(),
            list: &list,
            getpc: Vec::new(),
            dirty: !group.is_multiple_of(64),
            e_written: false,
            far,
        };
        prologue(&mut f.out, &x, threads, ids, flat_x, group);
        let mut at: HashMap<usize, usize> = HashMap::new();
        for (i, inst) in list.iter().enumerate() {
            if leaders.contains(&inst.offset) {
                f.flush();
                // (a way in from elsewhere may bring host EXEC as a run left it)
                f.dirty = true;
            }
            at.insert(inst.offset, f.out.words.len());
            let name = inst.name().ok_or((inst.offset, "an unknown opcode"))?;
            let fail = |w: Why| (inst.offset, w);
            if matches!(name, "s_nop" | "s_inst_prefetch" | "s_clause" | "s_setprio" | "s_sleep" | "v_nop")
                || name.starts_with("s_waitcnt")
            {
                continue;
            }
            match inst.encoding {
                Encoding::Vop1 | Encoding::Vop2 | Encoding::Vopc | Encoding::Vop3 | Encoding::Vop3p => match name {
                    "v_readlane_b32" | "v_writelane_b32" | "v_readfirstlane_b32" => {
                        f.flush();
                        f.lane_access(inst, name, live_after[i]).map_err(fail)?;
                    }
                    "v_mbcnt_lo_u32_b32" | "v_mbcnt_hi_u32_b32" => {
                        let p = bit_count(inst, name, &x).map_err(fail)?;
                        f.push(p);
                    }
                    "v_pipeflush" | "v_clrexcp" => {}
                    _ => {
                        if name.starts_with("v_interp") || name.starts_with("v_movrel") || name == "v_swaprel_b32" {
                            return Err(fail("an interpolation or a relative register move"));
                        }
                        let mut p = Pair::default();
                        p.low = vector_copy(inst, name, Half::Low, &x, &mut p).map_err(fail)?;
                        p.high = match vector_copy(inst, name, Half::High, &x, &mut p) {
                            Err(SWAP_VCC) => {
                                p.swap = true;
                                p.alone = true;
                                vector_copy(inst, name, Half::HighSwapped, &x, &mut p).map_err(fail)?
                            }
                            other => other.map_err(fail)?,
                        };
                        f.push(p.ordered().map_err(fail)?);
                    }
                },
                Encoding::Ds
                | Encoding::Mubuf
                | Encoding::Mtbuf
                | Encoding::Mimg
                | Encoding::Flat
                | Encoding::Global
                | Encoding::Scratch => {
                    let p = Pair {
                        low: memory_copy(inst, name, Half::Low, &x).map_err(fail)?,
                        high: memory_copy(inst, name, Half::High, &x).map_err(fail)?,
                        alone: stores(inst, name),
                        ..Pair::default()
                    };
                    f.push(p);
                }
                Encoding::Vintrp | Encoding::Exp => return Err(fail("an interpolation or an export")),
                _ => {
                    // a scalar instruction that need not wait for the run goes ahead of it,
                    // which keeps runs long (fewer EXEC changes, less code)
                    if !f.goes_ahead(inst, name) {
                        f.flush();
                    }
                    f.settle(live_before[i]);
                    f.scalar_inst(i, name, live_after[i], flows[i]).map_err(fail)?;
                    let writes_exec = crate::ir::machine_effects(inst, true, n)
                        .is_some_and(|(_, w)| w.contains(&Reg::S(EXEC_LO)) || w.contains(&Reg::S(EXEC_HI)));
                    if writes_exec {
                        f.dirty = true;
                        f.e_written = true;
                    }
                }
            }
        }
        f.flush();
        let mut words = f.out.words;
        let mut short = Vec::new();
        for &(w, to, origin) in &f.out.branches {
            let dest = *at.get(&to).ok_or((to, "a branch to code the rewrite did not reach"))?;
            match i16::try_from(dest as i64 - (w as i64 + 1)) {
                Ok(d) => words[w] = words[w] & 0xFFFF_0000 | u32::from(d as u16),
                Err(_) => short.push(origin),
            }
        }
        for &(w, to) in &f.out.far {
            let dest = *at.get(&to).ok_or((to, "a branch to code the rewrite did not reach"))?;
            // from the address `s_getpc_b64` gives: its next instruction's
            let delta = 4 * dest as i64 - (4 * w as i64 + 4);
            words[w + 2] = delta as u32;
            let sign = if delta < 0 { 193 } else { 128 };
            words[w + 3] = words[w + 3] & !0xFF00 | sign << 8;
        }
        Ok((words, f.getpc, short))
    };
    let mut far = HashSet::new();
    let (mut words, getpc) = loop {
        let (words, getpc, short) = write(&far)?;
        if short.is_empty() {
            break (words, getpc);
        }
        if far.len() > list.len() {
            return Err((0, "branches whose distances do not settle"));
        }
        far.extend(short);
    };
    // The console's code after ours, for what its `s_getpc_b64` addresses read (constant
    // tables after its program).
    if !getpc.is_empty() {
        const CODE_END: u32 = 0xBF9F_0000;
        while !words.len().is_multiple_of(64) {
            words.push(CODE_END);
        }
        let base = 4 * words.len();
        for &(literal, offset, at) in &getpc {
            words[literal] = (base + offset).wrapping_sub(4 * at) as u32;
        }
        words.extend(code.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])));
    }
    let folded = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 2 * n + OWN_VGPRS,
        layout: native.layout.clone(),
        used: native.used.clone(),
        io: StageIo::Cs(ComputeIo { rsrc2: cs.rsrc2 & !(3 << 11), threads: [host, 1, 1] }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    Ok((folded, Folded { console_vgprs: n, host_threads: host }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spares() -> Spares {
        Spares { n: 10, e: 108, scc: 110, swap: 111, t: [112, 113, 114], jump: 116 }
    }

    #[test]
    fn registers_of_each_half() {
        let x = spares();
        assert_eq!(x.reg(3, Half::Low), Ok(3));
        assert_eq!(x.reg(3, Half::High), Ok(13));
        assert!(x.reg(10, Half::High).is_err());
        // EXEC: E outside the runs; the host's EXEC holds the half being run
        assert_eq!(x.scalar(EXEC_LO), 108);
        assert_eq!(x.scalar(EXEC_HI), 109);
        assert_eq!(x.data(EXEC_LO, Half::Low), EXEC_LO);
        assert_eq!(x.data(EXEC_HI, Half::Low), 109);
        assert_eq!(x.data(EXEC_LO, Half::High), 108);
        assert_eq!(x.data(EXEC_HI, Half::High), EXEC_LO);
        // a lane mask: one dword a half; VCC's swapped for the swapped copy
        assert_eq!(x.mask(VCC_LO, Half::Low), VCC_LO);
        assert_eq!(x.mask(VCC_LO, Half::High), VCC_HI);
        assert_eq!(x.mask(VCC_LO, Half::HighSwapped), VCC_LO);
        assert_eq!(x.mask(4, Half::High), 5);
        assert_eq!(x.mask(NULL, Half::High), NULL);
    }

    #[test]
    fn what_fits() {
        assert!(!fits(0));
        assert!(fits(1));
        assert!(fits(127));
        assert!(!fits(128));
    }

    #[test]
    fn inline_integers_and_literals() {
        assert_eq!(int(0), Src::Code(128));
        assert_eq!(int(64), Src::Code(192));
        assert_eq!(int(-1), Src::Code(193));
        assert_eq!(int(-16), Src::Code(208));
        assert_eq!(int(65), Src::Lit(65));
        assert_eq!(int(-17), Src::Lit(-17i32 as u32));
    }

    #[test]
    fn written_instructions_decode_as_written() {
        let mut w = Writer::default();
        w.sop1("s_mov_b32", 108, sgpr(EXEC_LO));
        w.sop2("s_or_b32", EXEC_LO, sgpr(108), sgpr(109));
        w.sopc("s_cmp_lg_u32", sgpr(108), int(0));
        w.vop1("v_mov_b32", 21, vgpr(0));
        w.vop3("v_lshl_or_b32", 20, 0, &[vgpr(20), int(6), vgpr(21)]);
        w.vop3("v_cmp_gt_u32", 108, 0, &[int(100), vgpr(20)]);
        w.vop3("v_readlane_b32", 4, 0, &[vgpr(13), int(5)]);
        w.sopp("s_endpgm", 0);
        let code: Vec<u8> = w.words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let list = gfx10::decode(&code).expect("decodes");
        let names: Vec<&str> = list.iter().map(|i| i.name().unwrap_or("?")).collect();
        assert_eq!(
            names,
            [
                "s_mov_b32",
                "s_or_b32",
                "s_cmp_lg_u32",
                "v_mov_b32",
                "v_lshl_or_b32",
                "v_cmp_gt_u32",
                "v_readlane_b32",
                "s_endpgm"
            ]
        );
        // the compare's literal is its third word
        assert_eq!(list[5].words.len(), 3);
        assert_eq!(list[5].words[2], 100);
        match list[3].fields(false) {
            Fields::Valu(v) => {
                assert_eq!(v.dst, Some(Operand::Vector { reg: 21, dwords: 1 }));
                assert_eq!(v.src.first(), Some(&Operand::Vector { reg: 0, dwords: 1 }));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_high_copy_of_a_compare_names_vcc_hi() {
        // v_cmp_gt_u32 vcc, v1, v2 (VOPC): the low copy as it is, the high one in VOP3 on
        // v11 and v12 into vcc_hi
        let inst = Instruction::new(0, Encoding::Vopc, 0xC4, vec![0x7D88_0501]);
        const ENDPGM: u32 = 0xBF81_0000;
        let x = spares();
        let mut p = Pair::default();
        let low = vector_copy(&inst, "v_cmp_gt_u32", Half::Low, &x, &mut p).expect("low");
        assert_eq!(low.words, inst.words);
        let high = vector_copy(&inst, "v_cmp_gt_u32", Half::High, &x, &mut p).expect("high");
        let code: Vec<u8> = high.words.iter().chain([&ENDPGM]).flat_map(|w| w.to_le_bytes()).collect();
        let list = gfx10::decode(&code).expect("decodes");
        assert_eq!(list[0].encoding, Encoding::Vop3);
        assert_eq!(list[0].name(), Some("v_cmp_gt_u32"));
        assert_eq!(high.words[0] & 0xFF, u32::from(VCC_HI));
        assert_eq!(high.words[1] & 0x1FF, 256 + 11);
        assert_eq!(high.words[1] >> 9 & 0x1FF, 256 + 12);
        assert_eq!(high.writes, vec![VCC_HI]);
    }

    #[test]
    fn a_small_program_folds() {
        // v_mov_b32 v1, v0; buffer-free: s_endpgm. Groups of 64 in x: one host wave of 32.
        let words = [0x7E02_0300u32, 0xBF81_0000];
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 2,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo { rsrc2: 0, threads: [64, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let (f, info) = fold(&native).expect("folds");
        assert_eq!(info.host_threads, 32);
        assert!(!f.wave64);
        assert_eq!(f.vgprs, 6);
        let list = gfx10::decode(&f.code).expect("decodes");
        let names: Vec<&str> = list.iter().map(|i| i.name().unwrap_or("?")).collect();
        // the prologue, the move once for each half under its EXEC, EXEC back to both halves
        let tail = &names[names.len() - 6..];
        assert_eq!(tail, ["s_mov_b32", "v_mov_b32", "s_mov_b32", "v_mov_b32", "s_or_b32", "s_endpgm"]);
        let last_move = &list[list.len() - 3];
        match last_move.fields(false) {
            Fields::Valu(v) => {
                assert_eq!(v.dst, Some(Operand::Vector { reg: 3, dwords: 1 }));
                assert_eq!(v.src.first(), Some(&Operand::Vector { reg: 2, dwords: 1 }));
            }
            other => panic!("{other:?}"),
        }
    }
}
