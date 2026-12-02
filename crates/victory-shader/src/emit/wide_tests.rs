//! (`VICTORY_WIDE_SPLIT`) A compute program dispatched as rows of 65,535 groups standing
//! for one row of the title's ([`super::USER_WIDE_GROUPS_X`]): lowered to DXIL, validated
//! by `dxil.dll` when present, and run on the host GPU (and WARP for the small cases).

use super::host::{Dispatch, Host, Root, View};
use super::{HostShader, lower, validator};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

/// One thread a group, the table of views at s0 (a raw UAV first), the heap at
/// s1, the groups along X and Y in s2 and s3: stores `y + 1` at dword `x + 8 * y`.
const PROGRAM: &[u32] = &[
    0xBE86_0300, // s_mov_b32 s6, s0
    0xBE87_0380, // s_mov_b32 s7, 0
    0xF408_0503, // s_load_dwordx4 s[20:23], s[6:7], 0
    0xFA00_0000,
    0x7E08_0202, // v_mov_b32 v4, s2
    0x7E0A_0203, // v_mov_b32 v5, s3
    0x340C_0A83, // v_lshlrev_b32 v6, 3, v5
    0x4A0C_0D04, // v_add_nc_u32 v6, v4, v6
    0x3402_0C82, // v_lshlrev_b32 v1, 2, v6
    0x4A04_0A81, // v_add_nc_u32 v2, 1, v5
    0xE070_1000, // buffer_store_dword v2, v1, s[20:23], 0 offen
    0x8005_0201,
    0xBF81_0000, // s_endpgm
];

/// [`PROGRAM`] lowered with `VICTORY_WIDE_SPLIT` `on`; `group_x`: the console enables the
/// group along X (rsrc2 bit 7; Y, bit 8, always).
fn build(on: bool, group_x: bool) -> HostShader {
    let param = |root, user_data| RootParam {
        root,
        table_offset_dwords: 0,
        sgprs: 1,
        base_register: 0,
        user_data,
        slot: 0,
    };
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 16,
        layout: vec![param(RootType::Table, 0), param(RootType::ResourceHeap, 1)],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 0,
            slot: 0,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 2 << 1 | u32::from(group_x) << 7 | 1 << 8,
            threads: [1, 1, 1],
        }),
        code: PROGRAM.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource");
    let io = io::raise(&p, &native).expect("io");
    let was = lower::TEST_WIDE_SPLIT.replace(Some(on));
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
    lower::TEST_WIDE_SPLIT.set(was);
    let lowered = lowered.unwrap_or_else(|e| panic!("lower: {e}"));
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
        v.validate(&mut shader.dxil.clone()).unwrap_or_else(|e| panic!("DXIL validation: {e}"));
    }
    shader
}

fn wide_word(shader: &HostShader) -> Option<u32> {
    shader.user_data.iter().find(|u| u.root == RootType::Other(super::USER_WIDE_GROUPS_X)).map(|u| u.index)
}

/// Only with the switch on, and only a program that reads its group along X, asks for the
/// title's count.
#[test]
fn the_count_is_asked_for_by_programs_that_read_their_group_along_x() {
    assert!(wide_word(&build(true, true)).is_some());
    assert!(wide_word(&build(false, true)).is_none(), "asked for with the switch off");
    assert!(wide_word(&build(true, false)).is_none(), "asked for without the group along X");
}

/// Runs `shader` as `groups` with the title's count `count` on `host`; the UAV's `dwords`.
fn run(host: &Host, shader: &HostShader, groups: [u32; 3], count: u32, dwords: u32) -> Vec<u32> {
    let (root, pso) = host.compute_pipeline(shader).unwrap_or_else(|e| panic!("compute_pipeline: {e}"));
    let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
    if let Some(at) = wide_word(shader) {
        ud[at as usize] = count;
    }
    let out = host
        .dispatch(&root, &pso, &Dispatch { roots: vec![(0, Root::Constants(ud))], views: &[View::RawUav(dwords)], samplers: &[], groups })
        .unwrap_or_else(|e| panic!("dispatch {groups:?}: {e}"));
    out[0].clone()
}

/// The word 0: the groups are the host's (`x + 8 * y` holds `y + 1`); the title's count:
/// a row of `x + y * 65,535`, and nothing past the count.
#[test]
fn a_wide_dispatch_runs_its_groups_as_one_row() {
    let shader = build(true, true);
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let Ok(host) = Host::new(warp) else {
            eprintln!("no {label} device; skipped");
            continue;
        };
        let got = run(&host, &shader, [5, 3, 1], 0, 32);
        for (i, &v) in got.iter().enumerate() {
            let (x, y) = (i % 8, i / 8);
            let want = if x < 5 && y < 3 { y as u32 + 1 } else { 0 };
            assert_eq!(v, want, "{label}: word 0, dword {i}");
        }
        // A small row in rows of 65,535: 7 groups asked, (65,535, 1) run, the last
        // 65,528 leave.
        let got = run(&host, &shader, [super::WIDE_ROW, 1, 1], 7, super::WIDE_ROW);
        assert!(got[..7].iter().all(|&v| v == 1), "{label}: {:?}", &got[..8]);
        assert!(got[7..].iter().all(|&v| v == 0), "{label}: groups past the count ran");
        if warp {
            continue;
        }
        // The title's tile list: 67,440 groups as (65,535, 2).
        let asked = 67_440u32;
        let room = 2 * super::WIDE_ROW + 16;
        let got = run(&host, &shader, [super::WIDE_ROW, asked.div_ceil(super::WIDE_ROW), 1], asked, room);
        let ran = got.iter().take_while(|&&v| v == 1).count();
        assert_eq!(ran, asked as usize, "{label}: the row's groups");
        assert!(got[ran..].iter().all(|&v| v == 0), "{label}: groups past the count ran");
        eprintln!("{label}: 67,440 groups as (65,535, 2): one row of 67,440, nothing past it");
    }
}
