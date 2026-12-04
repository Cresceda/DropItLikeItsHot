//! End-to-end tests of `DILIH_PLACED_OFFSET`: raw reads and writes through a table's
//! view at the host's placed words of its slot, lowered to DXIL, validated by `dxil.dll`
//! when present, and run on the host GPU and WARP.

use windows::Win32::Graphics::Direct3D12::*;

use super::host::{Dispatch, Host, Root, Stride, View};
use super::{
    HostShader, PLACED_LEAN_FOR_TESTS, PLACED_OFFSET_FOR_TESTS, PLACED_WORDS_AT, SLOT_TABLE_STRIDES, lower, validator,
};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

/// The table at s[2:3]; its first entry's descriptor (a buffer of dwords) in s[8:11], its
/// third's (a raw UAV) in s[20:23]. Then, each stored to the UAV a dword after the other:
/// four dwords of one load from the buffer's byte 8, the dword at its byte 0, four dwords
/// of a scalar load from byte 4, and the dword of element 1. `branch` 1: the last two loads
/// and the stores in a block of their own (after a branch to the next instruction); 2: every
/// load and store in a block after the one that loads the descriptors.
fn program(branch: u8) -> Vec<u32> {
    let mut words = vec![
        0xBE82_0300u32, // s_mov_b32 s2, s0
        0xBE83_0380,    // s_mov_b32 s3, 0
        0xF408_0501,    // s_load_dwordx4 s[20:23], s[2:3], 64
        0xFA00_0040,
        0xF408_0201, // s_load_dwordx4 s[8:11], s[2:3], 0
        0xFA00_0000,
    ];
    if branch == 2 {
        words.push(0xBF82_0000); // s_branch to the next instruction
    }
    words.extend([
        0xE038_0008, // buffer_load_dwordx4 v[4:7], off, s[8:11], 0 offset:8
        0x8002_0400,
        0xE030_0000, // buffer_load_dword v8, off, s[8:11], 0
        0x8002_0800,
    ]);
    if branch == 1 {
        words.push(0xBF82_0000); // s_branch to the next instruction
    }
    words.extend([
        0xF428_0604, // s_buffer_load_dwordx4 s[24:27], s[8:11], 0x4
        0xFA00_0004,
        0x7E12_0218, // v_mov_b32 v9, s24
        0x7E14_0219, // v_mov_b32 v10, s25
        0x7E16_021A, // v_mov_b32 v11, s26
        0x7E18_021B, // v_mov_b32 v12, s27
        0x7E06_0281, // v_mov_b32 v3, 1
        0xE030_2000, // buffer_load_dword v13, v3, s[8:11], 0 idxen
        0x8002_0D03,
    ]);
    for k in 0..10u32 {
        // buffer_store_dword v<4 + k>, off, s[20:23], 0 offset:4k
        words.extend([0xE070_0000 | (4 * k), 0x8005_0000 | ((4 + k) << 8)]);
    }
    words.push(0xBF81_0000); // s_endpgm
    words
}

/// [`program`] lowered with the switch as `on`.
fn build(on: bool) -> HostShader {
    build_with(on, false, 0)
}

/// [`program`] (with a `branch` or not) lowered with `DILIH_PLACED_OFFSET` as `on` and
/// `DILIH_PLACED_LEAN` as `lean`.
fn build_with(on: bool, lean: bool, branch: u8) -> HostShader {
    PLACED_OFFSET_FOR_TESTS.with(|s| s.set(Some(on)));
    PLACED_LEAN_FOR_TESTS.with(|s| s.set(Some(lean)));
    let param = RootParam {
        root: RootType::Table,
        table_offset_dwords: 0,
        sgprs: 1,
        base_register: 0,
        user_data: 0,
        slot: 0,
    };
    let range = |kind, table_offset_dwords, stride| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords,
        lower_bound: 0,
        stride,
        dwords: 4,
        user_data: 0,
        slot: 0,
    };
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 32,
        layout: vec![param],
        used: vec![range(ResourceType::Srv, 0, 4), range(ResourceType::Uav, 16, 0)],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 1 << 1,
            threads: [1, 1, 1],
        }),
        code: program(branch).iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let lowered = lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    });
    PLACED_OFFSET_FOR_TESTS.with(|s| s.set(None));
    PLACED_LEAN_FOR_TESTS.with(|s| s.set(None));
    let lowered = lowered.expect("translates");
    let shader = HostShader {
        stage: HwStage::Cs,
        dxil: lowered.dxil,
        user_data: lowered.user_data,
        samplers: lowered.samplers,
        static_samplers: Vec::new(),
        root_cbvs: lowered.root_cbvs,
        root_srvs: lowered.root_srvs,
        root_uavs: lowered.root_uavs,
        root_indexed_views: Vec::new(),
        ray_queries: Default::default(),
        half_views: Vec::new(),
        table_reads: None,
    };
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        v.validate(&mut shader.dxil.clone()).expect("DXIL validation failed");
    } else {
        eprintln!("no dxil.dll; validation skipped");
    }
    shader
}

/// The ten dwords [`program`] stored, on each device there is: `views` in the heap from
/// slot 0 on, and `placed` the placed words (byte the title's view begins at, its bytes)
/// of the slots that have some.
fn run(shader: &HostShader, views: &[View], placed: &[(u32, u32, u32)]) -> Vec<(&'static str, Vec<u32>)> {
    let mut table = vec![0u32; PLACED_WORDS_AT as usize + 2 * views.len()];
    for &(slot, base, bytes) in placed {
        let at = (PLACED_WORDS_AT + 2 * slot) as usize;
        (table[at], table[at + 1]) = (base, !bytes);
    }
    let mut out = Vec::new();
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let host = match Host::new(warp) {
            Ok(host) => host,
            Err(e) => {
                eprintln!("no SM 6.6 {label} device ({e}); skipped");
                continue;
            }
        };
        let (root, pso) = host.compute_pipeline(shader).unwrap_or_else(|e| panic!("{label}: {e}"));
        let ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
        let mut roots = vec![(0, Root::Constants(ud))];
        if shader.root_srvs.contains(&SLOT_TABLE_STRIDES) {
            assert_eq!(shader.root_srvs, [SLOT_TABLE_STRIDES]);
            roots.push((1, Root::View { srv: true, data: table.clone() }));
        }
        let samplers: [D3D12_SAMPLER_DESC; 0] = [];
        let words = host
            .dispatch(&root, &pso, &Dispatch { roots, views, samplers: &samplers, groups: [1, 1, 1] })
            .unwrap_or_else(|e| panic!("{label}: dispatch failed: {e}"));
        out.push((label, words[0][..10].to_vec()));
    }
    out
}

/// With the switch off nothing of it is in the translation; with it on the program reads
/// the placed words.
#[test]
fn only_a_translation_with_the_switch_reads_placed_words() {
    let (off, on) = (build(false), build(true));
    assert!(!off.root_srvs.contains(&SLOT_TABLE_STRIDES));
    assert!(on.root_srvs.contains(&SLOT_TABLE_STRIDES));
    assert_ne!(off.dxil, on.dxil);
    // (Unset is off.)
    PLACED_OFFSET_FOR_TESTS.with(|s| assert_eq!(s.get(), None));
    assert_eq!(super::PLACED_UNBASED.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// A view of four dwords at dword 8 of a buffer reads the same through a view of just
/// those dwords and through a view of the whole buffer with the slot's placed words: the
/// dwords inside, and zeros past the title's view's end (also where the whole buffer goes
/// on). Without words a slot reads as its own view does.
#[test]
fn a_whole_view_with_placed_words_reads_as_the_views_own() {
    let data: Vec<u32> = (100..164).collect();
    let texel = [[0.0; 4]; 1];
    let raw = |data| View::Buffer { data, stride: Stride::Raw };
    let own = [raw(&data[8..12]), View::Texture(1, 1, &texel), View::RawUav(10)];
    let whole = [raw(&data[..]), View::Texture(1, 1, &texel), View::RawUav(10)];
    let want = [110, 111, 0, 0, 108, 109, 110, 111, 0, 109];
    let (off, on) = (build(false), build(true));
    for (label, got) in run(&off, &own, &[]) {
        assert_eq!(got, want, "{label}: as before");
    }
    for (label, got) in run(&on, &own, &[]) {
        assert_eq!(got, want, "{label}: the view's own, no words");
    }
    for (label, got) in run(&on, &whole, &[(0, 32, 16)]) {
        assert_eq!(got, want, "{label}: the whole view with words");
    }
    // Without words the whole view is read whole.
    for (label, got) in run(&on, &whole, &[]) {
        assert_eq!(got, [102, 103, 104, 105, 100, 101, 102, 103, 104, 101], "{label}");
    }
    // A view at the buffer's end: nothing past it either way.
    for (label, got) in run(&on, &whole, &[(0, 4 * 62, 8)]) {
        assert_eq!(got, [0, 0, 0, 0, 162, 163, 0, 0, 0, 163], "{label}");
    }
}

/// Stores through a view with placed words land at the host's offset, and those outside
/// the title's view are dropped.
#[test]
fn stores_through_placed_words_stay_inside_the_titles_view() {
    let data: Vec<u32> = (100..164).collect();
    let texel = [[0.0; 4]; 1];
    let views = [View::Buffer { data: &data, stride: Stride::Raw }, View::Texture(1, 1, &texel), View::RawUav(10)];
    let on = build(true);
    // The UAV's title view: its dwords 2 and 3. The stores at bytes 0 and 4 land there.
    for (label, got) in run(&on, &views, &[(2, 8, 8)]) {
        assert_eq!(got, [0, 0, 102, 103, 0, 0, 0, 0, 0, 0], "{label}");
    }
}

/// `DILIH_PLACED_LEAN` changes nothing without `DILIH_PLACED_OFFSET`, and with it the
/// translation is another, shorter one that still reads the placed words.
#[test]
fn lean_is_another_translation_only_with_the_switch() {
    for branch in [0, 1, 2] {
        let (off, off_lean) = (build_with(false, false, branch), build_with(false, true, branch));
        assert_eq!(off.dxil, off_lean.dxil, "nothing of it without DILIH_PLACED_OFFSET");
        let (on, lean) = (build_with(true, false, branch), build_with(true, true, branch));
        assert!(lean.root_srvs.contains(&SLOT_TABLE_STRIDES));
        assert_ne!(on.dxil, lean.dxil);
        assert!(lean.dxil.len() < on.dxil.len(), "branch {branch}: {} against {}", lean.dxil.len(), on.dxil.len());
    }
    assert_eq!(super::PLACED_UNBASED.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// With `DILIH_PLACED_LEAN` every read through placed words gives what it gives without:
/// the cases of [`a_whole_view_with_placed_words_reads_as_the_views_own`], in one block
/// and in two (the words read once, in the first), and the title's view at many places
/// and of many lengths (a dword, less than a load, bytes that are no whole dwords, none,
/// the buffer's end), where the two translations must read the same ten dwords.
#[test]
fn lean_reads_what_the_placed_words_read() {
    let data: Vec<u32> = (100..164).collect();
    let texel = [[0.0; 4]; 1];
    let raw = |data| View::Buffer { data, stride: Stride::Raw };
    let own = [raw(&data[8..12]), View::Texture(1, 1, &texel), View::RawUav(10)];
    let whole = [raw(&data[..]), View::Texture(1, 1, &texel), View::RawUav(10)];
    let want = [110, 111, 0, 0, 108, 109, 110, 111, 0, 109];
    let on = build_with(true, false, 0);
    for branch in [0, 1, 2] {
        let lean = build_with(true, true, branch);
        for (label, got) in run(&lean, &own, &[]) {
            assert_eq!(got, want, "{label}, branch {branch}: the view's own, no words");
        }
        for (label, got) in run(&lean, &whole, &[(0, 32, 16)]) {
            assert_eq!(got, want, "{label}, branch {branch}: the whole view with words");
        }
        for (label, got) in run(&lean, &whole, &[]) {
            assert_eq!(got, [102, 103, 104, 105, 100, 101, 102, 103, 104, 101], "{label}, branch {branch}");
        }
        for (label, got) in run(&lean, &whole, &[(0, 4 * 62, 8)]) {
            assert_eq!(got, [0, 0, 0, 0, 162, 163, 0, 0, 0, 163], "{label}, branch {branch}");
        }
    }
    let lean = build_with(true, true, 2);
    let places = [
        (0, 4),
        (0, 8),
        (0, 12),
        (0, 16),
        (0, 20),
        (0, 24),
        (0, 28),
        (16, 6),
        (16, 7),
        (16, 11),
        (16, 3),
        (16, 1),
        (16, 0),
        (4 * 60, 16),
        (4 * 61, 12),
        (4 * 63, 4),
        (4 * 64, 4),
        (8, u32::MAX),
        (0, u32::MAX - 3),
        (0, 0x8000_0000),
    ];
    for (base, bytes) in places {
        let words = [(0, base, bytes)];
        let (plain, got) = (run(&on, &whole, &words), run(&lean, &whole, &words));
        assert_eq!(plain.len(), got.len());
        for ((label, plain), (_, got)) in plain.into_iter().zip(got) {
            assert_eq!(got, plain, "{label}: words ({base}, {bytes})");
        }
    }
}

/// With `DILIH_PLACED_LEAN` a handle of an unordered view reads no words (the host gives
/// such a slot none: it serves shader views only): its stores land as without
/// `DILIH_PLACED_OFFSET` whatever the slot's words say, while the reads of the shader
/// view beside it still go by theirs.
#[test]
fn lean_stores_through_unordered_views_read_no_words() {
    let data: Vec<u32> = (100..164).collect();
    let texel = [[0.0; 4]; 1];
    let views = [View::Buffer { data: &data, stride: Stride::Raw }, View::Texture(1, 1, &texel), View::RawUav(10)];
    let want = [110, 111, 0, 0, 108, 109, 110, 111, 0, 109];
    for branch in [0, 1, 2] {
        let lean = build_with(true, true, branch);
        for (label, got) in run(&lean, &views, &[(0, 32, 16)]) {
            assert_eq!(got, want, "{label}, branch {branch}");
        }
        // (Words the host never writes for such a slot: not read.)
        for (label, got) in run(&lean, &views, &[(0, 32, 16), (2, 8, 8)]) {
            assert_eq!(got, want, "{label}, branch {branch}: the unordered slot's words are not read");
        }
    }
}
