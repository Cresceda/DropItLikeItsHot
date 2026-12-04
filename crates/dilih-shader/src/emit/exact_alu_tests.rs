//! The four results of `lower/exact_alu.rs` (`DILIH_NAN_EXACT`, `DILIH_DIV_FIXUP_ZERO_FIRST`,
//! `DILIH_CVT_SATURATE`, `DILIH_SCALAR_SCC`): synthetic programs lowered with the switches on,
//! validated by `dxil.dll` when present and run on the host GPU and WARP, against what RDNA 2
//! computes; and each switch shown to change the translation.

use super::super::lower::exact_alu::TEST_EXACT_ALU;
use super::super::HostShader;
use super::{build_valu_cs, run_cases, sgpr, sop2, vgpr, vop1, vop3};

/// `body` lowered with the four switches as `on` (`[nan_exact, div_fixup_zero_first,
/// cvt_saturate, scalar_scc]`).
fn built(body: &[u32], on: [bool; 4]) -> HostShader {
    let was = TEST_EXACT_ALU.replace(on.map(Some));
    let shader = build_valu_cs(body);
    TEST_EXACT_ALU.set(was);
    shader
}

const ALL: [bool; 4] = [true; 4];

/// `[on with switch `index` off]`.
fn all_but(index: usize) -> [bool; 4] {
    let mut on = ALL;
    on[index] = false;
    on
}

// ---- scalar SCC ----

/// SOP2 `op s16, s0, s1`, then `v0 = SCC ? 1 : 0`.
fn scc_of(op: u8) -> Vec<u32> {
    vec![
        sop2(op, 16, 0, 1),
        sop2(0x0a, 18, 129, 128), // s_cselect_b32 s18, 1, 0
        vop1(1, 0, sgpr(18)),     // v_mov_b32 v0, s18
    ]
}

#[test]
fn scalar_min_and_max_set_scc_when_the_first_operand_wins() {
    let cases = [[7, 5, 0, 0], [5, 7, 0, 0], [3, 3, 0, 0], [0xFFFF_FFFF, 1, 0, 0], [1, 0xFFFF_FFFF, 0, 0], [0, 9, 0, 0]];
    // (opcode, name, whether s0 wins)
    let ops: [(u8, &str, fn(u32, u32) -> bool); 4] = [
        (0x06, "s_min_i32", |a, b| (a as i32) < (b as i32)),
        (0x07, "s_min_u32", |a, b| a < b),
        (0x08, "s_max_i32", |a, b| (a as i32) > (b as i32)),
        (0x09, "s_max_u32", |a, b| a > b),
    ];
    for (op, name, wins) in ops {
        let shader = built(&scc_of(op), ALL);
        run_cases(&shader, &cases, |backend, _, i, got| {
            assert_eq!(got, u32::from(wins(i[0], i[1])), "{backend}: {name} {:#x}, {:#x}", i[0], i[1]);
        });
    }
}

#[test]
fn scalar_shift_and_add_sets_scc_to_its_carry() {
    let cases = [
        [1, 1, 0, 0],                     // 5: no carry
        [0x4000_0000, 0, 0, 0],           // a bit shifted out (lshl2)
        [1, 0xFFFF_FFFC, 0, 0],           // 4 + 0xFFFFFFFC wraps
        [0x3FFF_FFFF, 3, 0, 0],           // 0xFFFFFFFC + 3: no carry
        [0, 0, 0, 0],
    ];
    for (op, n) in [(0x2e_u8, 1u32), (0x2f, 2), (0x30, 3), (0x31, 4)] {
        let shader = built(&scc_of(op), ALL);
        run_cases(&shader, &cases, |backend, _, i, got| {
            let sum = (u64::from(i[0]) << n) + u64::from(i[1]);
            assert_eq!(got, u32::from(sum >> 32 != 0), "{backend}: s_lshl{n}_add_u32 {:#x}, {:#x}", i[0], i[1]);
        });
    }
}

#[test]
fn scalar_scc_switch_changes_the_translation() {
    for op in [0x07, 0x2f] {
        let on = built(&scc_of(op), ALL);
        let off = built(&scc_of(op), all_but(3));
        assert_ne!(on.dxil, off.dxil, "DILIH_SCALAR_SCC=0 gives the same program (op {op:#x})");
    }
}

// ---- v_div_fixup_f32 ----

const NAN: u32 = 0x7FC0_0000;
const INF: u32 = 0x7F80_0000;

/// `v0 = v_div_fixup_f32(q = s0, den = s1, num = s2)`.
fn div_fixup() -> Vec<u32> {
    vop3(0x15F, 0, vgpr(1), vgpr(2), vgpr(3)).to_vec()
}

#[test]
fn div_fixup_gives_zero_for_zero_cases_even_with_a_nan_quotient() {
    let two = 2.0f32.to_bits();
    let one = 1.0f32.to_bits();
    // (q, den, num) -> result
    let cases: [([u32; 4], u32); 8] = [
        ([NAN, two, 0, 0], 0),                                  // 0 / 2, quotient NaN
        ([NAN, (-2.0f32).to_bits(), 0, 0], 0x8000_0000),        // 0 / -2: -0
        ([NAN, INF, one, 0], 0),                                // 1 / inf
        ([NAN, two, one, 0], INF),                              // no zero case: infinity
        ([0.5f32.to_bits(), two, one, 0], 0.5f32.to_bits()),    // the quotient
        ([0.5f32.to_bits(), 0, one, 0], INF),                   // 1 / 0
        ([0.5f32.to_bits(), 0, 0, 0], 0xFFC0_0000),             // 0 / 0
        ([0.5f32.to_bits(), two, 0x7FA0_0000, 0], 0x7FE0_0000), // a NaN numerator, quieted
    ];
    let shader = built(&div_fixup(), ALL);
    let inputs = cases.map(|(i, _)| i);
    let is_nan = |x: u32| x & 0x7FFF_FFFF > INF;
    run_cases(&shader, &inputs, |backend, k, i, got| {
        let what = format!("{backend}: v_div_fixup_f32 q {:#x} den {:#x} num {:#x}: {got:#x}", i[0], i[1], i[2]);
        if is_nan(cases[k].1) {
            // (a NaN's payload is the host's to keep or not)
            assert!(is_nan(got), "{what}");
        } else {
            assert_eq!(got, cases[k].1, "{what}");
        }
    });
    let off = built(&div_fixup(), all_but(1));
    assert_ne!(shader.dxil, off.dxil, "DILIH_DIV_FIXUP_ZERO_FIRST=0 gives the same program");
}

// ---- float to int conversions ----

#[test]
fn float_to_int_conversions_saturate_and_make_nan_zero() {
    let f = |x: f32| x.to_bits();
    // (opcode, name, [(input, result)])
    let ops: [(u16, &str, Vec<(u32, u32)>); 4] = [
        (0x08, "v_cvt_i32_f32", vec![
            (NAN, 0),
            (INF, 0x7FFF_FFFF),
            (INF | 0x8000_0000, 0x8000_0000),
            (f(3e9), 0x7FFF_FFFF),
            (f(-3e9), 0x8000_0000),
            (f(2_147_483_648.0), 0x7FFF_FFFF),
            (f(-2_147_483_648.0), 0x8000_0000),
            (f(-1.5), (-1i32) as u32),
            (f(1.5), 1),
        ]),
        (0x07, "v_cvt_u32_f32", vec![
            (NAN, 0),
            (f(-1.0), 0),
            (f(5e9), u32::MAX),
            (f(4_294_967_296.0), u32::MAX),
            (INF, u32::MAX),
            (f(3.7), 3),
        ]),
        (0x0D, "v_cvt_flr_i32_f32", vec![(NAN, 0), (f(-1.5), (-2i32) as u32), (f(3e9), 0x7FFF_FFFF), (f(2.9), 2)]),
        (0x0C, "v_cvt_rpi_i32_f32", vec![(NAN, 0), (f(2.5), 3), (f(-2.5), (-2i32) as u32), (f(-3e9), 0x8000_0000)]),
    ];
    for (op, name, expect) in ops {
        let shader = built(&[vop1(op, 0, vgpr(1))], ALL);
        let inputs: Vec<[u32; 4]> = expect.iter().map(|&(x, _)| [x, 0, 0, 0]).collect();
        run_cases(&shader, &inputs, |backend, k, i, got| {
            assert_eq!(got, expect[k].1, "{backend}: {name} of {:#x}", i[0]);
        });
    }
    let on = built(&[vop1(0x08, 0, vgpr(1))], ALL);
    let off = built(&[vop1(0x08, 0, vgpr(1))], all_but(2));
    assert_ne!(on.dxil, off.dxil, "DILIH_CVT_SATURATE=0 gives the same program");
}

// ---- float compares ----

/// `v_cmp_<op>_f32 vcc, v1, v2`, then `v0 = vcc ? 1 : 0`.
fn compare(op: u32) -> Vec<u32> {
    vec![
        vop1(1, 5, 129),                                   // v_mov_b32 v5, 1
        0x7C00_0000 | op << 17 | 2 << 9 | u32::from(vgpr(1)), // v_cmp_<op>_f32 vcc, v1, v2
        0x0200_0000 | 5 << 9 | 128,                        // v_cndmask_b32 v0, 0, v5, vcc
    ]
}

#[test]
fn float_compares_keep_the_nan_case() {
    let (n, one, two, three) = (NAN, 1.0f32.to_bits(), 2.0f32.to_bits(), 3.0f32.to_bits());
    let cases = [[n, one, 0, 0], [one, n, 0, 0], [n, n, 0, 0], [one, two, 0, 0], [two, two, 0, 0], [three, two, 0, 0]];
    // (opcode, name, the ordered relation, whether a NaN makes it true)
    type Rel = fn(f32, f32) -> bool;
    let ops: [(u32, &str, Rel, bool); 14] = [
        (0x01, "lt", |a, b| a < b, false),
        (0x02, "eq", |a, b| a == b, false),
        (0x03, "le", |a, b| a <= b, false),
        (0x04, "gt", |a, b| a > b, false),
        (0x05, "lg", |a, b| a != b, false),
        (0x06, "ge", |a, b| a >= b, false),
        (0x07, "o", |_, _| true, false),
        (0x08, "u", |_, _| false, true),
        (0x09, "nge", |a, b| a < b, true),
        (0x0a, "nlg", |a, b| a == b, true),
        (0x0b, "ngt", |a, b| a <= b, true),
        (0x0c, "nle", |a, b| a > b, true),
        (0x0d, "neq", |a, b| a != b, true),
        (0x0e, "nlt", |a, b| a >= b, true),
    ];
    for (op, name, rel, unordered) in ops {
        let shader = built(&compare(op), ALL);
        run_cases(&shader, &cases, |backend, _, i, got| {
            let (a, b) = (f32::from_bits(i[0]), f32::from_bits(i[1]));
            let want = if a.is_nan() || b.is_nan() { unordered } else { rel(a, b) };
            assert_eq!(got, u32::from(want), "{backend}: v_cmp_{name}_f32 {a}, {b}");
        });
    }
    let on = built(&compare(0x08), ALL);
    let off = built(&compare(0x08), all_but(0));
    assert_ne!(on.dxil, off.dxil, "DILIH_NAN_EXACT=0 gives the same program");
    // (`DILIH_NAN_JOINED=1`) the NaN case asked once, of the larger magnitude: the same
    // results, another program
    use super::super::lower::exact_alu::TEST_NAN_JOINED;
    let infinity = INF;
    let more = [[n, one, 0, 0], [one, n, 0, 0], [n, n, 0, 0], [one, two, 0, 0], [two, two, 0, 0], [three, two, 0, 0], [infinity, n | 0x8000_0000, 0, 0], [infinity, infinity, 0, 0], [infinity | 0x8000_0000, one, 0, 0], [0x7F80_0001, one, 0, 0]];
    for (op, name, rel, unordered) in ops {
        TEST_NAN_JOINED.set(true);
        let shader = built(&compare(op), ALL);
        TEST_NAN_JOINED.set(false);
        assert_ne!(shader.dxil, built(&compare(op), ALL).dxil, "DILIH_NAN_JOINED=1 gives the same program (v_cmp_{name}_f32)");
        run_cases(&shader, &more, |backend, _, i, got| {
            let (a, b) = (f32::from_bits(i[0]), f32::from_bits(i[1]));
            let want = if a.is_nan() || b.is_nan() { unordered } else { rel(a, b) };
            assert_eq!(got, u32::from(want), "{backend}: joined v_cmp_{name}_f32 {a}, {b}");
        });
    }
}
