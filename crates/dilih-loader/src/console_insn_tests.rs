//! The decoder's and the emulation's behaviour, recorded on fixed inputs: what each byte
//! sequence decodes to (or that it is not one of ours), the bit fields EXTRQ / INSERTQ give,
//! and what emulating an instruction does to the registers, the memory and the code.
//!
//! Each decoded result is written as text, `what/length`, so that the table states behaviour
//! and not the shape of the decoder's types:
//! - `none`: not an instruction of ours (or its bytes run out);
//! - `clwb`, `clzero`, `clzero a32` (with an address-size prefix: the line at EAX), `rdpru`,
//!   `monitorx`, `mwaitx`, `ud2`;
//! - `clzero loop rN`: the whole zeroing loop, its limit in general register N;
//! - `rdpid rN`;
//! - `extrq xD len L idx I` / `insertq xD xS len L idx I`: the immediate forms, the two
//!   immediate bytes as encoded;
//! - `extrq xD by xS` / `insertq xD by xS`: the forms whose field comes from register xS.

use super::*;

fn describe(got: Option<(Op, usize)>) -> String {
    let Some((op, len)) = got else {
        return "none".into();
    };
    let what = match op {
        Op::WriteBack => "clwb".to_string(),
        Op::ZeroLine { addr32: true } => "clzero a32".into(),
        Op::ZeroLine { addr32: false } => "clzero".into(),
        Op::ZeroLoop { limit } => format!("clzero loop r{limit}"),
        Op::ReadPerfCounter => "rdpru".into(),
        Op::MonitorX => "monitorx".into(),
        Op::MWaitX => "mwaitx".into(),
        Op::ReadProcessorId(r) => format!("rdpid r{r}"),
        Op::Extract { dst, src, field: Field::Fixed { len: l, start } } => {
            assert_eq!(src, dst, "the immediate form has one register");
            format!("extrq x{dst} len {l} idx {start}")
        }
        Op::Extract { dst, src, field: Field::FromSource } => format!("extrq x{dst} by x{src}"),
        Op::Insert { dst, src, field: Field::Fixed { len: l, start } } => format!("insertq x{dst} x{src} len {l} idx {start}"),
        Op::Insert { dst, src, field: Field::FromSource } => format!("insertq x{dst} by x{src}"),
        Op::Trap => "ud2".into(),
    };
    format!("{what}/{len}")
}

/// The zeroing loop's last nine bytes against rdx (`cmp rax, rdx`).
const LOOP_RDX: [u8; 12] = [0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72, 0xF4];

/// Byte sequences and what they decode to.
const DECODED: &[(&[u8], &str)] = &[
    // --- 0F 01 /7 with a register ModRM: AMD's four ---
    (&[0x0F, 0x01, 0xFC], "clzero/3"),
    (&[0x0F, 0x01, 0xFD], "rdpru/3"),
    (&[0x0F, 0x01, 0xFA], "monitorx/3"),
    (&[0x0F, 0x01, 0xFB], "mwaitx/3"),
    (&[0x0F, 0x01, 0xF8], "none"), // swapgs
    (&[0x0F, 0x01, 0xF9], "none"), // rdtscp
    (&[0x0F, 0x01, 0xFE], "none"),
    (&[0x0F, 0x01, 0xFF], "none"),
    (&[0x0F, 0x01, 0xD0], "none"), // xgetbv
    (&[0x0F, 0x01], "none"),
    (&[0x0F], "none"),
    (&[], "none"),
    (&[0x0F, 0x01, 0xFC, 0x00], "clzero/3"),
    (&[0x66, 0x0F, 0x01, 0xFB], "mwaitx/4"),
    (&[0xF3, 0x0F, 0x01, 0xFA], "monitorx/4"),
    (&[0xF2, 0x0F, 0x01, 0xFD], "rdpru/4"),
    (&[0x48, 0x0F, 0x01, 0xFD], "rdpru/4"),
    (&[0x40, 0x41, 0x42, 0x0F, 0x01, 0xFD], "rdpru/6"),
    (&[0x66, 0x66, 0x66, 0x0F, 0x01, 0xFC], "clzero/6"),
    (&[0x2E, 0x3E, 0x26, 0x36, 0x64, 0x65, 0x0F, 0x01, 0xFC], "clzero/9"),
    (&[0x67, 0x0F, 0x01, 0xFC], "clzero a32/4"),
    (&[0x48, 0x67, 0x0F, 0x01, 0xFC], "clzero a32/5"),
    (&[0x67, 0x48, 0x0F, 0x01, 0xFC], "clzero a32/5"),
    (&[0x67, 0x0F, 0x01, 0xFD], "rdpru/4"),
    (&[0xF0, 0x0F, 0x01, 0xFC], "none"), // lock is not taken as a prefix here
    (&[0x90, 0x0F, 0x01, 0xFC], "none"),
    // --- the zeroing loop: clzero; add rax, 64; cmp rax, reg; jb back to the clzero ---
    (&LOOP_RDX, "clzero loop r2/12"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x4C, 0x39, 0xD0, 0x72, 0xF4], "clzero loop r10/12"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xC8, 0x72, 0xF4], "clzero loop r1/12"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x4C, 0x39, 0xC0, 0x72, 0xF4], "clzero loop r8/12"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x4C, 0x39, 0xE0, 0x72, 0xF4], "clzero loop r12/12"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x4C, 0x39, 0xF8, 0x72, 0xF4], "clzero loop r15/12"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xF8, 0x72, 0xF4], "clzero loop r7/12"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xC0, 0x72, 0xF4], "clzero loop r0/12"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72, 0xF4, 0x90], "clzero loop r2/12"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72], "clzero/3"),
    (&[0x66, 0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72, 0xF4], "clzero loop r2/13"),
    (&[0x48, 0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72, 0xF4], "clzero loop r2/13"),
    (&[0x67, 0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72, 0xF4], "clzero a32/4"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72, 0xF3], "clzero/3"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x73, 0xF4], "clzero/3"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x20, 0x48, 0x39, 0xD0, 0x72, 0xF4], "clzero/3"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC1, 0x40, 0x48, 0x39, 0xD0, 0x72, 0xF4], "clzero/3"),
    (&[0x0F, 0x01, 0xFC, 0x49, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72, 0xF4], "clzero/3"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x49, 0x39, 0xD0, 0x72, 0xF4], "clzero/3"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x4D, 0x39, 0xD0, 0x72, 0xF4], "clzero/3"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x3B, 0xC2, 0x72, 0xF4], "clzero/3"),
    // A compare of another register than rax, and one with a memory operand (whose bytes do
    // not even line up with the branch). Recorded as `clzero loop r2/12` each: the earlier
    // decoder did not look at the compare's ModRM mode and rm, and its emulation then counted
    // in rax all the same. Such a loop is not the title's, and is now a single clzero, which
    // is emulated exactly.
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD1, 0x72, 0xF4], "clzero/3"),
    (&[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0x10, 0x72, 0xF4], "clzero/3"),
    // --- ud2 ---
    (&[0x0F, 0x0B], "ud2/2"),
    (&[0x0F, 0x0B, 0x00, 0x00], "ud2/2"),
    (&[0x66, 0x0F, 0x0B], "ud2/3"),
    (&[0x41, 0x0F, 0x0B], "ud2/3"),
    // --- clwb: 66 0F AE /6 with a memory operand ---
    (&[0x66, 0x0F, 0xAE, 0x30], "clwb/4"),                         // [rax]
    (&[0x66, 0x0F, 0xAE, 0x31], "clwb/4"),                         // [rcx]
    (&[0x66, 0x0F, 0xAE, 0x37], "clwb/4"),                         // [rdi]
    (&[0x66, 0x0F, 0xAE, 0x71, 0x40], "clwb/5"),                   // [rcx+0x40]
    (&[0x66, 0x0F, 0xAE, 0x75, 0xF8], "clwb/5"),                   // [rbp-8]
    (&[0x66, 0x0F, 0xAE, 0xB1, 0x00, 0x01, 0x00, 0x00], "clwb/8"), // [rcx+0x100]
    (&[0x66, 0x0F, 0xAE, 0x34, 0x24], "clwb/5"),                   // [rsp]
    (&[0x66, 0x0F, 0xAE, 0x74, 0x24, 0x08], "clwb/6"),             // [rsp+8]
    (&[0x66, 0x0F, 0xAE, 0xB4, 0x24, 0x00, 0x01, 0x00, 0x00], "clwb/9"), // [rsp+0x100]
    (&[0x66, 0x0F, 0xAE, 0x34, 0xC8], "clwb/5"),                   // [rax+rcx*8]
    (&[0x66, 0x0F, 0xAE, 0x34, 0x25, 0x00, 0x10, 0x00, 0x00], "clwb/9"), // [disp32], no base
    (&[0x66, 0x0F, 0xAE, 0x34, 0xCD, 0x00, 0x10, 0x00, 0x00], "clwb/9"), // [rcx*8+disp32]
    (&[0x66, 0x0F, 0xAE, 0x35, 0x01, 0x02, 0x03, 0x04], "clwb/8"), // [rip+disp32]
    (&[0x66, 0x41, 0x0F, 0xAE, 0x30], "clwb/5"),                   // [r8]
    (&[0x66, 0x41, 0x0F, 0xAE, 0x75, 0x10], "clwb/6"),             // [r13+16]
    (&[0x66, 0x41, 0x0F, 0xAE, 0x35, 0x01, 0x02, 0x03, 0x04], "clwb/9"), // mode 0, rm 5 with REX.B: still rip+disp32
    (&[0x66, 0x41, 0x0F, 0xAE, 0x34, 0x24], "clwb/6"),             // [r12]
    (&[0x66, 0x67, 0x0F, 0xAE, 0x30], "clwb/5"),
    (&[0xF3, 0x66, 0x0F, 0xAE, 0x30], "clwb/5"),
    (&[0x66, 0xF2, 0x0F, 0xAE, 0x30], "clwb/5"),
    (&[0x66, 0x0F, 0xAE, 0x30, 0x90], "clwb/4"),
    (&[0x66, 0x0F, 0xAE, 0x38], "none"), // /7: clflushopt
    (&[0x66, 0x0F, 0xAE, 0xF0], "none"), // register operand
    (&[0x66, 0x0F, 0xAE, 0xF8], "none"),
    (&[0x0F, 0xAE, 0x30], "none"),       // no 66: xsaveopt
    (&[0xF3, 0x0F, 0xAE, 0x30], "none"),
    (&[0x0F, 0xAE, 0xF8], "none"),       // sfence
    (&[0x66, 0x0F, 0xAE], "none"),
    (&[0x66, 0x0F, 0xAE, 0x34], "none"), // the SIB byte missing
    (&[0x66, 0x0F, 0xAE, 0x70], "none"), // the displacement missing
    (&[0x66, 0x0F, 0xAE, 0x74, 0x24], "none"),
    (&[0x66, 0x0F, 0xAE, 0x35, 0x01, 0x02, 0x03], "none"),
    (&[0x66, 0x0F, 0xAE, 0x34, 0x25, 0x00, 0x10, 0x00], "none"),
    // --- rdpid: F3 0F C7 /7 with a register operand ---
    (&[0xF3, 0x0F, 0xC7, 0xF8], "rdpid r0/4"),
    (&[0xF3, 0x0F, 0xC7, 0xF9], "rdpid r1/4"),
    (&[0xF3, 0x0F, 0xC7, 0xFC], "rdpid r4/4"),
    (&[0xF3, 0x41, 0x0F, 0xC7, 0xF9], "rdpid r9/5"),
    (&[0xF3, 0x49, 0x0F, 0xC7, 0xFF], "rdpid r15/5"),
    (&[0xF3, 0x48, 0x0F, 0xC7, 0xFA], "rdpid r2/5"),
    (&[0xF3, 0x44, 0x0F, 0xC7, 0xF8], "rdpid r0/5"), // REX.R does not reach rm
    (&[0xF2, 0xF3, 0x0F, 0xC7, 0xF8], "rdpid r0/5"),
    (&[0xF3, 0xF2, 0x0F, 0xC7, 0xF8], "rdpid r0/5"),
    (&[0x66, 0xF3, 0x0F, 0xC7, 0xFA], "rdpid r2/5"),
    (&[0x41, 0xF3, 0x0F, 0xC7, 0xF9], "rdpid r1/5"), // a REX before a legacy prefix is ignored
    (&[0x0F, 0xC7, 0xF8], "none"),       // rdseed
    (&[0x66, 0x0F, 0xC7, 0xF8], "none"),
    (&[0xF3, 0x0F, 0xC7, 0xF0], "none"), // /6
    (&[0xF3, 0x0F, 0xC7, 0x38], "none"), // memory operand
    (&[0xF3, 0x0F, 0xC7], "none"),
    // --- SSE4a: 66 / F2 0F 78 / 79, register operands only ---
    (&[0xF2, 0x0F, 0x78, 0xC1, 0x08, 0x10], "insertq x0 x1 len 8 idx 16/6"),
    (&[0xF2, 0x0F, 0x78, 0xFF, 0x00, 0x00], "insertq x7 x7 len 0 idx 0/6"),
    (&[0xF2, 0x45, 0x0F, 0x78, 0xC1, 0x3F, 0x01], "insertq x8 x9 len 63 idx 1/7"),
    (&[0xF2, 0x45, 0x0F, 0x79, 0xC1], "insertq x8 by x9/5"),
    (&[0xF2, 0x4C, 0x0F, 0x79, 0xD9], "insertq x11 by x1/5"),
    (&[0xF2, 0x41, 0x0F, 0x79, 0xD9], "insertq x3 by x9/5"),
    (&[0xF2, 0x0F, 0x79, 0xC9], "insertq x1 by x1/4"),
    (&[0x66, 0x0F, 0x78, 0xC2, 0x04, 0x08], "extrq x2 len 4 idx 8/6"),
    (&[0x66, 0x0F, 0x78, 0xC1, 0xFF, 0xFF], "extrq x1 len 255 idx 255/6"),
    (&[0x66, 0x41, 0x0F, 0x78, 0xC7, 0x3F, 0x00], "extrq x15 len 63 idx 0/7"),
    (&[0x66, 0x44, 0x0F, 0x78, 0xC0, 0x01, 0x01], "extrq x0 len 1 idx 1/7"), // REX.R on the /0
    (&[0x66, 0x0F, 0x79, 0xCA], "extrq x1 by x2/4"),
    (&[0x66, 0x4D, 0x0F, 0x79, 0xFF], "extrq x15 by x15/5"),
    (&[0x66, 0x0F, 0x79, 0xC9], "extrq x1 by x1/4"),
    // the last of F2 / F3 decides, a 66 beside them does not; 67 and an early REX are ignored
    (&[0x66, 0xF2, 0x0F, 0x78, 0xC1, 0x10, 0x10], "insertq x0 x1 len 16 idx 16/7"),
    (&[0xF2, 0x66, 0x0F, 0x78, 0xC1, 0x10, 0x10], "insertq x0 x1 len 16 idx 16/7"),
    (&[0xF3, 0xF2, 0x0F, 0x78, 0xC1, 0x10, 0x10], "insertq x0 x1 len 16 idx 16/7"),
    (&[0x67, 0xF2, 0x0F, 0x78, 0xC1, 0x10, 0x10], "insertq x0 x1 len 16 idx 16/7"),
    (&[0x41, 0xF2, 0x0F, 0x78, 0xC1, 0x10, 0x10], "insertq x0 x1 len 16 idx 16/7"),
    (&[0xF2, 0x66, 0xF3, 0xF2, 0x0F, 0x79, 0xC1], "insertq x0 by x1/7"),
    (&[0xF2, 0xF3, 0x0F, 0x78, 0xC1, 0x10, 0x10], "none"),
    (&[0xF3, 0x66, 0x0F, 0x78, 0xC1, 0x10, 0x10], "none"),
    (&[0x66, 0xF3, 0x0F, 0x78, 0xC0, 0x10, 0x10], "none"),
    (&[0xF3, 0x0F, 0x79, 0xC1], "none"),
    (&[0x0F, 0x78, 0xC1, 0x08, 0x10], "none"), // vmread
    (&[0x0F, 0x79, 0xC1], "none"),             // vmwrite
    (&[0x66, 0x0F, 0x78, 0xCA, 0x01, 0x02], "none"), // extrq's ModRM reg must be /0
    (&[0x66, 0x0F, 0x78, 0x00, 0x01, 0x02], "none"), // memory operand
    (&[0xF2, 0x0F, 0x79, 0x08], "none"),
    (&[0xF2, 0x0F, 0x78, 0xC1, 0x08], "none"), // an immediate missing
    (&[0xF2, 0x0F, 0x78, 0xC1], "none"),
    (&[0x66, 0x0F, 0x78, 0xC2, 0x04], "none"),
    (&[0x66, 0x0F, 0x79], "none"),
    // --- anything else ---
    (&[0x48, 0x8B, 0x01], "none"),
    (&[0xC3], "none"),
    (&[0x66], "none"),
    (&[0x48], "none"),
    (&[0x67], "none"),
    (&[0x0F, 0x05], "none"),       // syscall
    (&[0x0F, 0xA2], "none"),       // cpuid
    (&[0x0F, 0x1F, 0x00], "none"), // nop
    (&[0x0F, 0x38, 0xF0, 0x01], "none"),
    (&[0x0F, 0x0F, 0xC1, 0x9E], "none"), // 3DNow!
];

#[test]
fn decodes_as_recorded() {
    let mut wrong = Vec::new();
    for &(code, want) in DECODED {
        let got = describe(decode::decode(code));
        if got != want {
            wrong.push(format!("{code:02x?}: {got}, recorded {want}"));
        }
    }
    assert!(wrong.is_empty(), "{} of {}:\n{}", wrong.len(), DECODED.len(), wrong.join("\n"));
}

/// (value, length byte, index byte, the field EXTRQ gives)
const EXTRACTED: &[(u64, u8, u8, u64)] = &[
    (0x1234_5678_9ABC_DEF0, 8, 16, 0xBC),
    (0x1234_5678_9ABC_DEF0, 0, 0, 0x1234_5678_9ABC_DEF0),
    (0x1234_5678_9ABC_DEF0, 64, 0, 0x1234_5678_9ABC_DEF0), // 64 is 0 in six bits
    (0x1234_5678_9ABC_DEF0, 4, 0, 0),
    (0x1234_5678_9ABC_DEF0, 4, 4, 0xF),
    (0x1234_5678_9ABC_DEF0, 0xC8, 0x50, 0xBC), // only the low six bits count
    (0x1234_5678_9ABC_DEF0, 0, 32, 0x1234_5678), // past bit 63: what the shift leaves
    (0x1234_5678_9ABC_DEF0, 32, 48, 0x1234),
    (0x8000_0000_0000_0000, 1, 63, 1),
    (u64::MAX, 63, 1, 0x7FFF_FFFF_FFFF_FFFF),
    (u64::MAX, 1, 0, 1),
    (0xFF00, 8, 8, 0xFF),
    (0, 0, 0, 0),
];

/// (destination, source, length byte, index byte, what INSERTQ leaves in the destination)
const INSERTED: &[(u64, u64, u8, u8, u64)] = &[
    (u64::MAX, 0xAB, 8, 8, 0xFFFF_FFFF_FFFF_ABFF),
    (0, 0x1FF, 4, 60, 0xF000_0000_0000_0000),
    (0x1111, 0xDEAD_BEEF_0000_0000, 0, 0, 0xDEAD_BEEF_0000_0000),
    (0, u64::MAX, 8, 60, 0xF000_0000_0000_0000), // the field cut at bit 63
    (u64::MAX, 0, 1, 63, 0x7FFF_FFFF_FFFF_FFFF),
    (0x1234_5678_9ABC_DEF0, 0x5, 4, 0, 0x1234_5678_9ABC_DEF5),
    (0, 0xFFFF_FFFF, 16, 16, 0xFFFF_0000),
    (0xAAAA, 0x1, 0x41, 0x42, 0xAAAE), // only the low six bits count
    (u64::MAX, 0, 0, 32, 0x0000_0000_FFFF_FFFF),
    (0xF0, 0xF0, 4, 4, 0),
];

#[test]
fn bit_fields_as_recorded() {
    for &(v, len, idx, want) in EXTRACTED {
        assert_eq!(decode::extract_field(v, len, idx), want, "extract {v:#x} {len} {idx}");
    }
    for &(d, s, len, idx, want) in INSERTED {
        assert_eq!(decode::insert_field(d, s, len, idx), want, "insert {s:#x} into {d:#x} {len} {idx}");
    }
    // a field put in and taken out again is the low bits it was made of
    for (v, len, idx) in [(0x0123_4567_89AB_CDEFu64, 12u8, 20u8), (u64::MAX, 63, 1), (0x55, 3, 0)] {
        let field = decode::insert_field(0, v, len, idx);
        assert_eq!(decode::extract_field(field, len, idx), decode::extract_field(v, len, 0));
    }
    // a field given in a register: bits 5:0 the length, 13:8 the start, the rest ignored
    assert_eq!(decode::field_in(0x0810), (16, 8));
    assert_eq!(decode::field_in(0xFFFF_FFFF_FFFF_C0C0), (0, 0));
    assert_eq!(decode::field_in(0x3F3F), (63, 63));
    assert_eq!(decode::field_in(0x7F7F), (63, 63));
}

// --- emulation ---

use windows_sys::Win32::System::Diagnostics::Debug::M128A;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_READONLY, VirtualAlloc, VirtualFree, VirtualProtect,
};

/// Fresh pages of our own (readable, writable and runnable), freed on drop.
struct Pages(usize);

impl Pages {
    fn new(bytes: usize) -> Pages {
        // SAFETY: asks for fresh memory anywhere.
        let at = unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as usize;
        assert_ne!(at, 0);
        Pages(at)
    }

    fn with(code: &[u8]) -> Pages {
        let pages = Pages::new(4096);
        // SAFETY: inside the page just made.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), pages.0 as *mut u8, code.len()) };
        pages
    }

    fn bytes(&self, from: usize, n: usize) -> Vec<u8> {
        // SAFETY: inside the pages, which the tests keep readable where they look.
        unsafe { std::slice::from_raw_parts((self.0 + from) as *const u8, n).to_vec() }
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        // SAFETY: memory this owns.
        unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
    }
}

fn xmm(ctx: &mut CONTEXT) -> &mut [M128A; 16] {
    // SAFETY: the saved XMM registers are plain data in either view of the union.
    unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters }
}

fn reg(low: u64, high: i64) -> M128A {
    M128A { Low: low, High: high }
}

fn regs(ctx: &CONTEXT) -> [u64; 16] {
    [
        ctx.Rax, ctx.Rcx, ctx.Rdx, ctx.Rbx, ctx.Rsp, ctx.Rbp, ctx.Rsi, ctx.Rdi, ctx.R8, ctx.R9, ctx.R10, ctx.R11, ctx.R12, ctx.R13, ctx.R14,
        ctx.R15,
    ]
}

/// `emulate` on `code`, in a page of its own, with the context `set` prepares: what it
/// returned, the context after (its Rip made relative to the code) and the page.
fn run(code: &[u8], set: impl FnOnce(&mut CONTEXT)) -> (i32, CONTEXT, Pages) {
    let page = Pages::with(code);
    // SAFETY: plain data.
    let mut ctx: CONTEXT = unsafe { std::mem::zeroed() };
    set(&mut ctx);
    ctx.Rip = page.0 as u64;
    // SAFETY: a context of our own; the code it points at is readable.
    let r = unsafe { emulate(&mut ctx) };
    ctx.Rip -= page.0 as u64;
    (r, ctx, page)
}

const STEPPED: i32 = CONTINUE_EXECUTION;
const PASSED: i32 = 0;

/// (code, xmm registers before as (number, low, high), the same after, the length stepped)
type Sse4aCase = (&'static [u8], &'static [(usize, u64, i64)], &'static [(usize, u64, i64)], u64);

const SSE4A: &[Sse4aCase] = &[
    // extrq xmm2, 4, 8: the high quadword zeroed
    (&[0x66, 0x0F, 0x78, 0xC2, 0x04, 0x08], &[(2, 0x1234_5678_9ABC_DEF0, 0x55)], &[(2, 0xE, 0)], 6),
    // extrq xmm1, xmm2: length 16 and index 8 from xmm2's low quadword, which stays
    (&[0x66, 0x0F, 0x79, 0xCA], &[(1, 0x1234_5678_9ABC_DEF0, 7), (2, 0x0810, 3)], &[(1, 0xBCDE, 0), (2, 0x0810, 3)], 4),
    // extrq xmm1, xmm1
    (&[0x66, 0x0F, 0x79, 0xC9], &[(1, 0x0408, 0)], &[(1, 0x40, 0)], 4),
    // extrq xmm15, 63, 0
    (&[0x66, 0x41, 0x0F, 0x78, 0xC7, 0x3F, 0x00], &[(15, u64::MAX, -1)], &[(15, 0x7FFF_FFFF_FFFF_FFFF, 0)], 7),
    // insertq xmm0, xmm1, 8, 16
    (&[0xF2, 0x0F, 0x78, 0xC1, 0x08, 0x10], &[(0, u64::MAX, 9), (1, 0xAB, 5)], &[(0, 0xFFFF_FFFF_FFAB_FFFF, 0), (1, 0xAB, 5)], 6),
    // insertq xmm8, xmm9: length 16 and index 4 from xmm9's high quadword
    (&[0xF2, 0x45, 0x0F, 0x79, 0xC1], &[(8, 0, 1), (9, 0xABCD, 0x0410)], &[(8, 0xA_BCD0, 0), (9, 0xABCD, 0x0410)], 5),
    // insertq xmm1, xmm1: the source read before the destination is written
    (&[0xF2, 0x0F, 0x79, 0xC9], &[(1, 0xF0, 0x0404)], &[(1, 0, 0)], 4),
    // a length of 0 is 64: the whole source quadword
    (&[0xF2, 0x0F, 0x78, 0xC1, 0x00, 0x00], &[(0, 0x1111, 2), (1, 0xDEAD_BEEF_0000_0000, 0)], &[(0, 0xDEAD_BEEF_0000_0000, 0)], 6),
];

#[test]
fn sse4a_emulates_as_recorded() {
    for &(code, before, after, len) in SSE4A {
        let (r, mut ctx, _page) = run(code, |ctx| {
            for &(n, low, high) in before {
                xmm(ctx)[n] = reg(low, high);
            }
        });
        assert_eq!((r, ctx.Rip), (STEPPED, len), "{code:02x?}");
        for &(n, low, high) in after {
            let x = xmm(&mut ctx)[n];
            assert_eq!((x.Low, x.High), (low, high), "{code:02x?}: xmm{n}");
        }
    }
}

#[test]
fn rdpru_and_rdpid_emulate_as_recorded() {
    // an unknown counter (ecx 2) reads as zero; the flags stay
    let (r, ctx, _page) = run(&[0x0F, 0x01, 0xFD], |ctx| {
        (ctx.Rcx, ctx.Rax, ctx.Rdx, ctx.EFlags) = (2, 0x1111, 0x2222, 0x246);
    });
    assert_eq!((r, ctx.Rip, ctx.Rax, ctx.Rdx, ctx.EFlags), (STEPPED, 3, 0, 0, 0x246));
    // ecx 0 (rcx's high half does not count): a counter in edx:eax, each zero-extended
    let (r, ctx, _page) = run(&[0x0F, 0x01, 0xFD], |ctx| {
        (ctx.Rcx, ctx.EFlags) = (0x1_0000_0000, 0x246);
    });
    assert_eq!((r, ctx.Rip, ctx.EFlags), (STEPPED, 3, 0x246));
    assert!(ctx.Rax <= u32::MAX as u64 && ctx.Rdx <= u32::MAX as u64 && ctx.Rax | ctx.Rdx != 0);
    // rdpid r9: the processor number there, every other register as it was
    let sentinel = 0x5A5A_5A5A_5A5A_5A5A;
    let (r, ctx, _page) = run(&[0xF3, 0x41, 0x0F, 0xC7, 0xF9], |ctx| {
        ctx.Rax = sentinel;
        (ctx.Rcx, ctx.Rdx, ctx.Rbx, ctx.Rsp, ctx.Rbp, ctx.Rsi, ctx.Rdi) = (sentinel, sentinel, sentinel, sentinel, sentinel, sentinel, sentinel);
        (ctx.R8, ctx.R9, ctx.R10, ctx.R11, ctx.R12, ctx.R13, ctx.R14, ctx.R15) =
            (sentinel, sentinel, sentinel, sentinel, sentinel, sentinel, sentinel, sentinel);
    });
    assert_eq!((r, ctx.Rip), (STEPPED, 5));
    for (n, v) in regs(&ctx).into_iter().enumerate() {
        if n == 9 {
            assert!(v < 0x1_0000, "a processor number: {v:#x}");
        } else {
            assert_eq!(v, sentinel, "r{n}");
        }
    }
    let (r, ctx, _page) = run(&[0xF2, 0xF3, 0x0F, 0xC7, 0xF8], |ctx| ctx.Rax = sentinel);
    assert_eq!((r, ctx.Rip), (STEPPED, 5));
    assert!(ctx.Rax < 0x1_0000);
}

#[test]
fn what_is_not_emulated_passes() {
    for code in [&[0x0Fu8, 0x0B][..], &[0x48, 0x8B, 0x01], &[0xF3, 0x0F, 0x79, 0xC1], &[0x66, 0x0F, 0xAE, 0x38]] {
        let (r, ctx, page) = run(code, |_| {});
        assert_eq!((r, ctx.Rip), (PASSED, 0), "{code:02x?}");
        assert_eq!(page.bytes(0, code.len()), code, "left as it was");
    }
}

#[test]
fn clwb_becomes_nops() {
    for code in [&[0x66u8, 0x0F, 0xAE, 0x30][..], &[0x66, 0x0F, 0xAE, 0x74, 0x24, 0x08], &[0x66, 0x41, 0x0F, 0xAE, 0x35, 1, 2, 3, 4]] {
        let mut with_next = code.to_vec();
        with_next.push(0xCC);
        let (r, ctx, page) = run(&with_next, |_| {});
        assert_eq!((r, ctx.Rip), (STEPPED, code.len() as u64), "{code:02x?}");
        let mut nops = vec![0x90; code.len()];
        nops.push(0xCC);
        assert_eq!(page.bytes(0, code.len() + 1), nops, "{code:02x?}");
    }
}

#[test]
fn waits_with_a_prefix_are_stepped_and_left() {
    for code in [[0x66u8, 0x0F, 0x01, 0xFA], [0xF3, 0x0F, 0x01, 0xFB]] {
        let (r, ctx, page) = run(&code, |_| {});
        assert_eq!((r, ctx.Rip), (STEPPED, 4), "{code:02x?}");
        assert_eq!(page.bytes(0, 4), code, "four bytes: not replaced");
    }
}

#[test]
fn clzero_zeroes_its_line() {
    let mut block = vec![0xAAu8; 64 * 4];
    let first = (block.as_ptr() as usize).next_multiple_of(64);
    let at = first - block.as_ptr() as usize;
    // rax inside the second line: that whole line, nothing else
    let (r, ctx, _page) = run(&[0x0F, 0x01, 0xFC], |ctx| ctx.Rax = first as u64 + 64 + 8);
    assert_eq!((r, ctx.Rip, ctx.Rax), (STEPPED, 3, first as u64 + 72));
    assert!(block[at + 64..at + 128].iter().all(|&b| b == 0));
    assert!(block[..at + 64].iter().chain(&block[at + 128..]).all(|&b| b == 0xAA));
    block.fill(0xAA);
    // memory that cannot be written: left to the next handler, as the real one faults
    let (r, ctx, _page) = run(&[0x0F, 0x01, 0xFC], |ctx| ctx.Rax = 0x10);
    assert_eq!((r, ctx.Rip), (PASSED, 0));
    // with an address-size prefix the line is at EAX: here 0, which cannot be written
    let (r, ctx, _page) = run(&[0x67, 0x0F, 0x01, 0xFC], |ctx| ctx.Rax = 0xFFFF_FFFF_0000_0010);
    assert_eq!((r, ctx.Rip), (PASSED, 0));
    assert!(block.iter().all(|&b| b == 0xAA));
}

#[test]
fn clzero_loops_emulate_as_recorded() {
    let mut block = vec![0xAAu8; 64 * 8 + 64];
    let first = (block.as_ptr() as usize).next_multiple_of(64);
    let at = first - block.as_ptr() as usize;
    // a limit not above the start: one pass, the flags as `cmp rax, limit` leaves them
    let (r, ctx, _page) = run(&LOOP_RDX, |ctx| {
        (ctx.Rax, ctx.Rdx, ctx.EFlags) = (first as u64, first as u64, 0x202);
    });
    assert_eq!((r, ctx.Rip, ctx.Rax), (STEPPED, 12, first as u64 + 64));
    assert_eq!(ctx.EFlags, 0x202 | crate::crash::cmp_flags(first as u64 + 64, first as u64));
    assert!(block[at..at + 64].iter().all(|&b| b == 0) && block[at + 64..].iter().all(|&b| b == 0xAA));
    block.fill(0xAA);
    // from inside the first line to inside the third: two passes, so two whole lines, and
    // rax past the limit
    let (r, ctx, _page) = run(&LOOP_RDX, |ctx| {
        (ctx.Rax, ctx.Rdx, ctx.EFlags) = (first as u64 + 8, first as u64 + 130, 0x202);
    });
    assert_eq!((r, ctx.Rip, ctx.Rax), (STEPPED, 12, first as u64 + 8 + 128));
    assert_eq!(ctx.EFlags, 0x202 | crate::crash::cmp_flags(first as u64 + 136, first as u64 + 130));
    assert!(block[at..at + 128].iter().all(|&b| b == 0) && block[at + 128..].iter().all(|&b| b == 0xAA));
    assert!(block[..at].iter().all(|&b| b == 0xAA));
    // against r10, with a prefix before the clzero: 13 bytes stepped
    let mut code = vec![0x66];
    code.extend([0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x4C, 0x39, 0xD0, 0x72, 0xF4]);
    block.fill(0xAA);
    let (r, ctx, _page) = run(&code, |ctx| {
        (ctx.Rax, ctx.R10, ctx.Rdx) = (first as u64, first as u64 + 128, first as u64 + 512);
    });
    assert_eq!((r, ctx.Rip, ctx.Rax), (STEPPED, 13, first as u64 + 128));
    assert!(block[at..at + 128].iter().all(|&b| b == 0) && block[at + 128..].iter().all(|&b| b == 0xAA));
    // nothing writable at the start: left to the next handler
    let (r, ctx, _page) = run(&LOOP_RDX, |ctx| {
        (ctx.Rax, ctx.Rdx) = (0x40, 0x400);
    });
    assert_eq!((r, ctx.Rip, ctx.Rax), (PASSED, 0, 0x40));
}

/// A block whose second page cannot be written: the first is zeroed, rax moves to the second
/// and the loop is run again from there (where the real one faults).
#[test]
fn a_clzero_loop_stops_where_memory_cannot_be_written() {
    let block = Pages::new(8192);
    let mut old = 0;
    // SAFETY: the block's own memory, filled and then the second page made read-only.
    unsafe {
        std::ptr::write_bytes(block.0 as *mut u8, 0xAA, 8192);
        assert_ne!(VirtualProtect((block.0 + 4096) as *const _, 4096, PAGE_READONLY, &mut old), 0);
    }
    let (r, ctx, _page) = run(&LOOP_RDX, |ctx| {
        (ctx.Rax, ctx.Rdx, ctx.EFlags) = (block.0 as u64, block.0 as u64 + 8192, 0x202);
    });
    assert_eq!((r, ctx.Rip, ctx.Rax, ctx.EFlags), (STEPPED, 0, block.0 as u64 + 4096, 0x202));
    assert!(block.bytes(0, 4096).iter().all(|&b| b == 0));
    assert!(block.bytes(4096, 4096).iter().all(|&b| b == 0xAA));
}
