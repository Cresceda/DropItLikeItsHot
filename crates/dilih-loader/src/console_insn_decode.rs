//! Decoding the instructions the console's processor (Zen 2) runs and a PC's may not. Intel
//! processors have none of AMD's own (CLZERO, RDPRU, MONITORX / MWAITX, SSE4a's EXTRQ /
//! INSERTQ), and older ones lack CLWB and RDPID too; on those the title's code raises
//! STATUS_ILLEGAL_INSTRUCTION and the handler beside this file emulates what is decoded here.
//!
//! The layout is the one the processor manuals give for every instruction here: legacy
//! prefixes, an optional REX byte, the two-byte opcode map's escape `0F` and opcode, then a
//! ModRM byte (with SIB and displacement for a memory operand) and any immediates.
//!
//! | instruction | encoding |
//! |---|---|
//! | MONITORX / MWAITX / CLZERO / RDPRU | `0F 01 FA` / `FB` / `FC` / `FD` |
//! | UD2 | `0F 0B` |
//! | EXTRQ xmm, imm8, imm8 | `66 0F 78 /0 ib ib` (register operand) |
//! | EXTRQ xmm, xmm | `66 0F 79 /r` (register operands) |
//! | INSERTQ xmm, xmm, imm8, imm8 | `F2 0F 78 /r ib ib` (register operands) |
//! | INSERTQ xmm, xmm | `F2 0F 79 /r` (register operands) |
//! | CLWB m8 | `66 0F AE /6` (memory operand) |
//! | RDPID r64 | `F3 0F C7 /7` (register operand) |
//!
//! A faulting instruction is taken generously where nothing else shares its bytes: CLWB with
//! a 66 anywhere among its prefixes, RDPID with an F3 anywhere among them.

/// A general register by its encoding number: 0 rax, 1 rcx, 2 rdx, 3 rbx, 4 rsp, 5 rbp,
/// 6 rsi, 7 rdi, 8..=15 r8..r15.
pub type Gpr = u8;

/// An XMM register number, 0..=15.
pub type Xmm = u8;

/// Where EXTRQ / INSERTQ take the bit field from: its length and its lowest bit, six bits
/// each (a length of 0 is 64).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// The two immediate bytes, as encoded: the length, then the start.
    Fixed { len: u8, start: u8 },
    /// The source register: the length in bits 5:0 and the start in bits 13:8 of its low
    /// quadword for EXTRQ, of its high quadword for INSERTQ.
    FromSource,
}

/// A console-only instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// CLWB: write a cache line back to memory. The PC's memory is coherent: nothing to do.
    WriteBack,
    /// CLZERO: zero the 64-byte line rAX points into; at EAX after an address-size prefix.
    ZeroLine { addr32: bool },
    /// The loop the title zeroes blocks with, taken whole from its CLZERO:
    /// `clzero; add rax, 64; cmp rax, limit; jb <the clzero>`.
    ZeroLoop { limit: Gpr },
    /// RDPRU: ecx 0 reads MPERF, 1 APERF, into edx:eax.
    ReadPerfCounter,
    /// MONITORX: arm an address for MWAITX.
    MonitorX,
    /// MWAITX: wait for a write to the armed address (or a timer).
    MWaitX,
    /// RDPID: TSC_AUX, the processor number, into a register.
    ReadProcessorId(Gpr),
    /// EXTRQ: the destination's low quadword becomes its field, moved down to bit 0.
    /// The immediate form has one register, which is both `dst` and `src`.
    Extract { dst: Xmm, src: Xmm, field: Field },
    /// INSERTQ: the low bits of the source's low quadword replace the field in the
    /// destination's low quadword.
    Insert { dst: Xmm, src: Xmm, field: Field },
    /// UD2: the title's own deliberate trap, which is never emulated.
    Trap,
}

/// What the prefixes before an opcode say.
#[derive(Default)]
struct Prefixes {
    /// An operand-size prefix (66) is among them.
    operand_size: bool,
    /// An address-size prefix (67) is among them.
    address_size: bool,
    /// An F3 is among them.
    f3: bool,
    /// The later of F2 and F3, the one that picks an instruction's form when both are there.
    repeat: Option<u8>,
    /// The REX byte right before the opcode, 0 without one: anywhere else a REX is ignored.
    rex: u8,
}

/// REX.R (bit 2 of a REX byte) as the fourth bit of a register number.
fn rex_r(rex: u8) -> u8 {
    if rex & 0b0100 != 0 { 8 } else { 0 }
}

/// REX.B (bit 0 of a REX byte) as the fourth bit of a register number.
fn rex_b(rex: u8) -> u8 {
    if rex & 0b0001 != 0 { 8 } else { 0 }
}

impl Prefixes {
    /// The prefixes at the start of `code`, and where the opcode starts.
    fn read(code: &[u8]) -> (Prefixes, usize) {
        let mut p = Prefixes::default();
        let mut at = 0;
        while let Some(&byte) = code.get(at) {
            match byte {
                0x66 => p.operand_size = true,
                0x67 => p.address_size = true,
                0xF2 => p.repeat = Some(0xF2),
                0xF3 => {
                    p.f3 = true;
                    p.repeat = Some(0xF3);
                }
                // segment overrides, which none of these instructions use
                0x26 | 0x2E | 0x36 | 0x3E | 0x64 | 0x65 => {}
                // REX: taken below, once it is known whether the opcode follows it
                0x40..=0x4F => {}
                _ => break,
            }
            at += 1;
        }
        p.rex = match at.checked_sub(1).map(|last| code[last]) {
            Some(rex @ 0x40..=0x4F) => rex,
            _ => 0,
        };
        (p, at)
    }

    /// The prefix that picks among an SSE opcode's forms: the later of F2 / F3 when there is
    /// one, else 66.
    fn mandatory(&self) -> Option<u8> {
        self.repeat.or(self.operand_size.then_some(0x66))
    }
}

/// A ModRM byte: mode (bits 7:6), reg (5:3) and rm (2:0).
#[derive(Clone, Copy)]
struct ModRm(u8);

impl ModRm {
    fn mode(self) -> u8 {
        self.0 >> 6
    }

    fn reg(self) -> u8 {
        (self.0 >> 3) & 7
    }

    fn rm(self) -> u8 {
        self.0 & 7
    }

    /// Mode 3: rm names a register, not memory.
    fn names_register(self) -> bool {
        self.mode() == 3
    }
}

/// How many bytes the operand that starts with the ModRM byte at `bytes[0]` takes: the ModRM,
/// a SIB byte when rm is 4, and a displacement of 0, 1 or 4 bytes. None when `bytes` ends
/// first.
fn operand_len(bytes: &[u8]) -> Option<usize> {
    let modrm = ModRm(*bytes.first()?);
    if modrm.names_register() {
        return Some(1);
    }
    let sib = modrm.rm() == 4;
    let base = if sib { *bytes.get(1)? & 7 } else { modrm.rm() };
    let displacement = match modrm.mode() {
        // mode 0 with base 5 has no base register but a disp32 (rip-relative without a SIB)
        0 if base == 5 => 4,
        0 => 0,
        1 => 1,
        _ => 4,
    };
    let len = 1 + usize::from(sib) + displacement;
    (len <= bytes.len()).then_some(len)
}

/// The console-only instruction at the start of `code`, and its length in bytes.
pub fn decode(code: &[u8]) -> Option<(Op, usize)> {
    let (p, at) = Prefixes::read(code);
    if *code.get(at)? != 0x0F {
        return None;
    }
    let opcode = *code.get(at + 1)?;
    // the byte after the opcode: the ModRM byte of those that have one
    let after = at + 2;
    match opcode {
        0x01 => group7(code, &p, after),
        0x0B => Some((Op::Trap, after)),
        0x78 | 0x79 => sse4a(code, &p, opcode == 0x78, after),
        0xAE => {
            let modrm = ModRm(*code.get(after)?);
            if !p.operand_size || modrm.reg() != 6 || modrm.names_register() {
                return None;
            }
            Some((Op::WriteBack, after + operand_len(&code[after..])?))
        }
        0xC7 => {
            let modrm = ModRm(*code.get(after)?);
            (p.f3 && modrm.reg() == 7 && modrm.names_register())
                .then(|| (Op::ReadProcessorId(modrm.rm() | rex_b(p.rex)), after + 1))
        }
        _ => None,
    }
}

/// `0F 01` with a register ModRM of reg 7 (`F8`..`FF`): AMD's four at rm 2 to 5.
fn group7(code: &[u8], p: &Prefixes, after: usize) -> Option<(Op, usize)> {
    let end = after + 1;
    let op = match *code.get(after)? {
        0xFA => Op::MonitorX,
        0xFB => Op::MWaitX,
        0xFC => {
            let addr32 = p.address_size;
            return Some(zero_loop(code, p, end).unwrap_or((Op::ZeroLine { addr32 }, end)));
        }
        0xFD => Op::ReadPerfCounter,
        _ => return None,
    };
    Some((op, end))
}

/// The title's zeroing loop, when the nine bytes after its CLZERO (which ends at `from`) are
///
/// ```text
/// 48 83 C0 40       add rax, 64
/// 48|4C 39 /r       cmp rax, r64      (mode 3 and rm 0; REX.R picks r8..r15)
/// 72 F4             jb -12            (back onto the CLZERO's 0F)
/// ```
///
/// Not after an address-size prefix: that CLZERO zeroes at EAX while the loop counts in rax,
/// and is emulated one pass at a time.
fn zero_loop(code: &[u8], p: &Prefixes, from: usize) -> Option<(Op, usize)> {
    if p.address_size {
        return None;
    }
    let tail = code.get(from..from + 9)?;
    let &[
        0x48,
        0x83,
        0xC0,
        0x40,
        rex @ (0x48 | 0x4C),
        0x39,
        modrm,
        0x72,
        0xF4,
    ] = tail
    else {
        return None;
    };
    let cmp = ModRm(modrm);
    if !cmp.names_register() || cmp.rm() != 0 {
        return None;
    }
    let limit = cmp.reg() | rex_r(rex);
    Some((Op::ZeroLoop { limit }, from + 9))
}

/// EXTRQ (66) and INSERTQ (F2) at `0F 78` (`immediate`, with two immediate bytes) and `0F 79`.
/// Both take register operands only; an F3 form or one without a prefix is not SSE4a.
fn sse4a(code: &[u8], p: &Prefixes, immediate: bool, after: usize) -> Option<(Op, usize)> {
    let modrm = ModRm(*code.get(after)?);
    if !modrm.names_register() {
        return None;
    }
    let (reg, rm) = (modrm.reg() | rex_r(p.rex), modrm.rm() | rex_b(p.rex));
    let mandatory = p.mandatory()?;
    let (field, end) = if immediate {
        (
            Field::Fixed {
                len: *code.get(after + 1)?,
                start: *code.get(after + 2)?,
            },
            after + 3,
        )
    } else {
        (Field::FromSource, after + 1)
    };
    let op = match mandatory {
        // the immediate form's ModRM.reg is an opcode extension, /0
        0x66 if immediate && modrm.reg() != 0 => return None,
        0x66 if immediate => Op::Extract {
            dst: rm,
            src: rm,
            field,
        },
        0x66 => Op::Extract {
            dst: reg,
            src: rm,
            field,
        },
        0xF2 => Op::Insert {
            dst: reg,
            src: rm,
            field,
        },
        _ => return None,
    };
    Some((op, end))
}

/// The width a six-bit length encodes: 1..=63 as written, 0 for 64.
fn width(len: u8) -> u32 {
    match len & 63 {
        0 => 64,
        n => u32::from(n),
    }
}

/// A mask of the low `width` bits, 1..=64.
fn low_bits(width: u32) -> u64 {
    u64::MAX >> (64 - width)
}

/// The length and start of a field given in a register: bits 5:0 and 13:8 of `word`.
pub fn field_in(word: u64) -> (u8, u8) {
    ((word as u8) & 63, ((word >> 8) as u8) & 63)
}

/// EXTRQ's result: `len` bits of `value` from bit `start`, moved down to bit 0. A field that
/// runs past bit 63 is undefined on the console; here it ends at bit 63.
pub fn extract_field(value: u64, len: u8, start: u8) -> u64 {
    (value >> (start & 63)) & low_bits(width(len))
}

/// INSERTQ's result: `into` with the `len` bits from bit `start` replaced by the low bits of
/// `bits`. A field that runs past bit 63 ends there.
pub fn insert_field(into: u64, bits: u64, len: u8, start: u8) -> u64 {
    let start = start & 63;
    let place = low_bits(width(len)) << start;
    (into & !place) | ((bits << start) & place)
}
