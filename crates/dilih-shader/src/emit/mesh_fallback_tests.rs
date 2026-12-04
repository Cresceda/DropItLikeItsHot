//! The mesh fallback ([`super::mesh_fallback`]) against the mesh pipeline it stands in for:
//! synthetic mesh programs translated both ways, validated by `dxil.dll` when present, and
//! run on the host GPU and on WARP. Where the device has mesh shaders the fallback's picture
//! is compared with the mesh pipeline's, texel by texel; either way it is compared with what
//! the program must draw, and the buffer its compute form wrote with the records the layout
//! promises.

use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::container::{self, SigElement};
use super::host::{Draw, Host, Root};
use super::mesh_fallback::{MeshFallback, SLOT_MESH_OUT, fallback_of};
use super::{HostShader, emit, link, validator};
use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, MeshIo, NativeProgram, PsInput, StageIo, Usage, VsOutput};
use crate::{ShaderError, io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;
/// A literal follows.
const LIT: u32 = 0xFF;
/// The float constants 0.5, 1.0 and -1.0 as operands.
const HALF: u32 = 0xF0;
const ONE: u32 = 0xF2;
const MINUS_ONE: u32 = 0xF3;

/// Triangle (0, 1, 2), each corner's 9-bit index in its 10-bit field; the culling bit.
const TRIANGLE: u32 = 1 << 10 | 2 << 20;
const CULL: u32 = 1 << 31;

/// An integer constant 0..=64 as an operand; a vector register as one.
const fn k(n: u32) -> u32 {
    128 + n
}
const fn v(n: u32) -> u32 {
    256 + n
}
const fn vop1(op: u32, vdst: u32, src0: u32) -> u32 {
    0x7E00_0000 | vdst << 17 | op << 9 | src0
}
const fn vop2(op: u32, vdst: u32, src0: u32, vsrc1: u32) -> u32 {
    op << 25 | vdst << 17 | vsrc1 << 9 | src0
}
const fn ds(op: u32, vdst: u32, addr: u32, data: u32) -> [u32; 2] {
    [0xD800_0000 | op << 18, vdst << 24 | data << 8 | addr]
}
/// `exp <target> v.., done?` of the first `count` registers of `regs`.
const fn exp(target: u32, count: u32, done: bool, regs: [u32; 4]) -> [u32; 2] {
    [
        0xF800_0000 | (done as u32) << 11 | target << 4 | ((1 << count) - 1),
        regs[0] | regs[1] << 8 | regs[2] << 16 | regs[3] << 24,
    ]
}

const MOV: u32 = 1;
const READFIRSTLANE: u32 = 2;
const CVT_F32_U32: u32 = 6;
const ADD_F32: u32 = 3;
const MUL_F32: u32 = 8;
const LSHLREV: u32 = 0x1A;
const AND: u32 = 0x1B;
const XOR: u32 = 0x1D;

/// What a test's mesh program does beyond the triangle.
#[derive(Clone, Copy, Default)]
struct Shape {
    /// The value every lane exports as its primitive.
    prim: u32,
    /// The program asks for these counts itself (`m0`: vertices in bits 0-11, primitives from
    /// bit 12); `None`: the declared maxima.
    counts: Option<u16>,
    /// The triangle moves right by its group's number, and the primitives' own output is the
    /// group's (times its lanes) instead of the lane's.
    by_group: bool,
    /// The vertices' first output channel is the neighbouring lane's number, handed over
    /// through group-shared memory behind a barrier.
    shared: bool,
    /// No per-primitive output.
    bare: bool,
}

/// A mesh program of one console wave (32 lanes, 32 vertices and primitives at most). Lane
/// `n` exports, as vertex `n`, the position `(n & 1 ? 3 : -1, n & 2 ? 3 : -1, 0.5, 1)` (the
/// triangle (0, 1, 2) covers the target) and TEXCOORD0 `(n & 1, n & 2, 0.5, 1)`; as
/// primitive `n`, `shape.prim` and the per-primitive TEXCOORD1 `n + 7`. See [`Shape`].
fn mesh(shape: Shape) -> NativeProgram {
    let mut w = Vec::new();
    if shape.by_group {
        w.push(vop1(READFIRSTLANE, 0, v(5))); // v_readfirstlane_b32 s0, v5: the group times 32
    }
    if let Some(counts) = shape.counts {
        w.push(0xB07C_0000 | u32::from(counts)); // s_movk_i32 m0, counts
        w.push(0xBF90_0009); // s_sendmsg sendmsg(MSG_GS_ALLOC_REQ)
    }
    w.extend([
        0xD765_0001, // v_mbcnt_lo_u32_b32 v1, -1, 0: the lane
        0x0001_00C1,
        vop2(AND, 2, k(1), 1),
        vop2(AND, 3, k(2), 1),
        vop1(CVT_F32_U32, 2, v(2)),
        vop1(CVT_F32_U32, 3, v(3)),
        vop2(MUL_F32, 4, LIT, 2), // v_mul_f32 v4, 4.0, v2
        4.0f32.to_bits(),
        vop2(ADD_F32, 4, MINUS_ONE, 4),
        vop2(MUL_F32, 5, LIT, 3), // v_mul_f32 v5, 2.0, v3 (v3 is 0 or 2)
        2.0f32.to_bits(),
        vop2(ADD_F32, 5, MINUS_ONE, 5),
        vop1(MOV, 6, HALF),
        vop1(MOV, 7, ONE),
        vop1(CVT_F32_U32, 8, v(1)), // the primitive's own: the lane
    ]);
    if shape.by_group {
        w.extend([
            vop1(MOV, 8, 0),            // v_mov_b32 v8, s0
            vop1(CVT_F32_U32, 8, v(8)), // the group times 32
            vop2(MUL_F32, 14, LIT, 8),  // v_mul_f32 v14, 1/32, v8: the group
            (1.0f32 / 32.0).to_bits(),
            vop2(ADD_F32, 4, v(14), 4), // x += group
        ]);
    }
    w.extend([vop2(ADD_F32, 8, LIT, 8), 7.0f32.to_bits()]); // v_add_f32 v8, 7.0, v8
    let mut first = 2;
    if shape.shared {
        w.extend([
            vop2(LSHLREV, 10, k(2), 1), // this lane's dword
            vop2(XOR, 11, k(1), 1),     // the neighbouring lane
            vop2(LSHLREV, 11, k(2), 11),
            vop1(CVT_F32_U32, 12, v(1)),
        ]);
        w.extend(ds(0x0D, 0, 10, 12)); // ds_write_b32 v10, v12
        w.push(0xBF8A_0000); // s_barrier
        w.extend(ds(0x36, 13, 11, 0)); // ds_read_b32 v13, v11
        first = 13;
    }
    w.extend(exp(32, 4, false, [first, 3, 6, 7])); // exp param0
    if !shape.bare {
        w.extend(exp(33, 1, false, [8, 0, 0, 0])); // exp param1 (per primitive)
    }
    w.extend([vop1(MOV, 9, LIT), shape.prim]);
    w.extend(exp(20, 1, true, [9, 0, 0, 0])); // exp prim v9 done
    w.extend(exp(12, 4, true, [4, 5, 6, 7])); // exp pos0 v4, v5, v6, v7 done
    w.push(S_ENDPGM);
    let output = |row: u8, param: u8| VsOutput { usage: Usage::Generic, row, param, fp16: false, pack2: false };
    NativeProgram {
        stage: HwStage::Ms,
        wave64: false,
        vgprs: 16,
        layout: vec![],
        used: vec![],
        io: StageIo::Ms(MeshIo {
            outputs: if shape.bare { vec![output(1, 0)] } else { vec![output(1, 0), output(2, 0x80 | 1)] },
            clip_cntl: 0,
            threads: 32,
            max_vertices: 32,
            max_primitives: 32,
            topology: 2,
            lds_bytes: if shape.shared { 512 } else { 0 },
        }),
        code: w.iter().flat_map(|x| x.to_le_bytes()).collect(),
    }
}

fn element(name: &str, index: u32, kind: u8, row: u32, cols: u8) -> SigElement {
    SigElement { name: name.into(), index, kind, comp: 9, interp: 0, row: Some(row), col: 0, cols, usage: 0, half: false }
}

/// The signatures of [`mesh`]'s program as a console container's parts.
fn mesh_container() -> Vec<u8> {
    let osg1 = container::signature(&[element("SV_Position", 0, 3, 0, 4), element("TEXCOORD", 0, 0, 1, 4)], false);
    let psg1 = container::signature(&[element("TEXCOORD", 1, 0, 2, 1)], false);
    crate::dxbc::build(&[(FourCC::OSG1, &osg1), (FourCC::PSG1, &psg1)])
}

/// `native` translated with the signatures in `container`; a mesh program that sends an
/// allocation request with the counts it asks for (`DILIH_MESH_COUNTS`, as a run has it: in
/// tests the switch is off unless a test turns it on for its thread).
fn translated(container: &[u8], native: &NativeProgram) -> Result<HostShader, ShaderError> {
    let c = Container::parse(container)?;
    let p = ir::build(&native.patched_code(), native.wave64, native.vgprs)?;
    let st = structure::structure(&p)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, native)?;
    let was = super::lower::TEST_MESH_COUNTS.replace(Some(true));
    let shader = emit(&c, native, &p, &st, &io, &res);
    super::lower::TEST_MESH_COUNTS.set(was);
    shader
}

/// A pixel program for [`mesh`]'s outputs: the target takes TEXCOORD0's x and y as
/// interpolated, the primitive's TEXCOORD1 and 1. With `vertex` unset it reads the
/// primitive's output alone (x and y are then 1).
fn pixel(vertex: bool) -> HostShader {
    let mut w = Vec::new();
    if vertex {
        w.extend([
            0xC808_0000, // v_interp_p1_f32 v2, v0, attr0.x
            0xC809_0001, // v_interp_p2_f32 v2, v1, attr0.x
            0xC80C_0100, // v_interp_p1_f32 v3, v0, attr0.y
            0xC80D_0101, // v_interp_p2_f32 v3, v1, attr0.y
        ]);
    } else {
        w.extend([vop1(MOV, 2, ONE), vop1(MOV, 3, ONE)]);
    }
    w.extend([
        0xC812_0402, // v_interp_mov_f32 v4, p0, attr1.x
        vop1(MOV, 5, ONE),
        0xF800_180F, // exp mrt0 v2, v3, v4, v5 done vm
        0x0504_0302,
        S_ENDPGM,
    ]);
    let input = |row: u8, mask: u8, flat: bool| PsInput {
        usage: Usage::Generic,
        row,
        mask,
        attr: row - 1,
        flat,
        fp16: false,
        pack2: false,
        row2: row,
    };
    let native = NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 8,
        layout: vec![],
        used: vec![],
        io: StageIo::Ps {
            inputs: vec![input(1, 0b1111, false), input(2, 0b0001, true)],
            // PERSP_CENTER: the barycentrics in v0 and v1.
            input_addr: 1 << 1,
            db_shader_control: 0,
            patches: vec![],
        },
        code: w.iter().flat_map(|x| x.to_le_bytes()).collect(),
    };
    let mut target = element("SV_Target", 0, 16, 0, 4);
    target.usage = 15;
    let isg1 = container::signature(&[element("TEXCOORD", 0, 0, 1, 4), element("TEXCOORD", 1, 0, 2, 1)], true);
    let osg1 = container::signature(&[target], false);
    let bytes = crate::dxbc::build(&[(FourCC::ISG1, &isg1), (FourCC::OSG1, &osg1)]);
    translated(&bytes, &native).expect("the pixel program")
}

fn validate(what: &str, shader: &HostShader) {
    match validator::Validator::load(validator::Validator::default_path().as_deref()) {
        Ok(mut v) => v.validate(&mut shader.dxil.clone()).unwrap_or_else(|e| panic!("{what}: {e}")),
        Err(_) => eprintln!("no dxil.dll: {what} not validated"),
    }
}

/// [`mesh`]'s program both ways: for a mesh pipeline, and for a card without one.
fn both_ways(shape: Shape) -> (HostShader, MeshFallback) {
    let (container, native) = (mesh_container(), mesh(shape));
    let ms = translated(&container, &native).expect("the mesh program");
    let fallback = fallback_of(&ms, None, 0, || translated(&container, &native)).expect("its fallback");
    validate("the mesh program", &ms);
    validate("its compute form", &fallback.expand);
    validate("the vertex program", &fallback.vertex);
    (ms, fallback)
}

/// The stage a finished container is of, as its program header says (0 pixel, 1 vertex, 5
/// compute, 13 mesh).
fn stage_of(dxil: &[u8]) -> u32 {
    let c = Container::parse(dxil).unwrap();
    let program = c.part(FourCC::DXIL).unwrap().data;
    u32::from_le_bytes(program[..4].try_into().unwrap()) >> 16
}

fn signature_of(dxil: &[u8], part: FourCC) -> Vec<(String, u32, Option<u32>, u8)> {
    let c = Container::parse(dxil).unwrap();
    let Some(part) = c.part(part) else { return Vec::new() };
    super::signature(part.data).unwrap().into_iter().map(|e| (e.name, e.index, e.row, e.cols)).collect()
}

/// The compute form is a compute program with the mesh program's bindings and the buffer;
/// the vertex program declares the mesh program's per-vertex and per-primitive outputs in
/// their registers and reads the two ids; the layout is a record of the declared maxima.
#[test]
fn a_mesh_program_becomes_a_compute_and_a_vertex_program() {
    let (ms, f) = both_ways(Shape { prim: TRIANGLE, ..Shape::default() });
    assert_eq!(stage_of(&ms.dxil), 13);
    assert_eq!(stage_of(&f.expand.dxil), 5);
    assert_eq!(stage_of(&f.vertex.dxil), 1);
    assert_eq!(f.expand.stage, HwStage::Cs);
    assert_eq!(f.expand.root_uavs, [SLOT_MESH_OUT]);
    assert_eq!(f.expand.user_data, ms.user_data);
    assert_eq!(f.vertex.root_uavs, [SLOT_MESH_OUT]);
    assert!(signature_of(&f.expand.dxil, FourCC::OSG1).is_empty(), "a compute program has no outputs");
    let position = ("SV_Position".to_owned(), 0, Some(0), 4);
    let (vertex, primitive) = (("TEXCOORD".to_owned(), 0, Some(1), 4), ("TEXCOORD".to_owned(), 1, Some(2), 1));
    assert_eq!(signature_of(&ms.dxil, FourCC::OSG1), [position.clone(), vertex.clone()]);
    assert_eq!(signature_of(&ms.dxil, FourCC::PSG1), std::slice::from_ref(&primitive));
    assert_eq!(signature_of(&f.vertex.dxil, FourCC::OSG1), [position, vertex, primitive]);
    let ids: Vec<String> = signature_of(&f.vertex.dxil, FourCC::ISG1).into_iter().map(|e| e.0).collect();
    assert_eq!(ids, ["SV_VertexID", "SV_InstanceID"]);
    let l = &f.layout;
    assert_eq!((l.threads, l.max_vertices, l.max_primitives), (32, 32, 32));
    // Position and TEXCOORD0: eight dwords a vertex; the corners and TEXCOORD1: two a primitive.
    assert_eq!((l.vertex_dwords, l.primitive_dwords), (8, 2));
    assert_eq!((l.primitives_at(), l.vertices_at()), (4, 4 + 32 * 2));
    assert_eq!(l.group_bytes(), (4 + 32 * 2 + 32 * 8) * 4);
    assert_eq!(l.vertices_per_group(), 96);
    // Maxima past the lanes: no vertex place past them, no primitive drawn past them; the
    // primitives' places stay (the mesh program culls each of them).
    let wide = super::mesh_fallback::MeshLayout { threads: 32, max_vertices: 64, max_primitives: 128, ..l.clone() };
    assert_eq!((wide.vertex_slots(), wide.drawn_primitives(), wide.vertices_per_group()), (32, 32, 96));
    assert_eq!(wide.vertices_at(), 4 + 128 * 2);
    assert_eq!(wide.group_bytes(), (4 + 128 * 2 + 32 * 8) * 4);
    let narrow = super::mesh_fallback::MeshLayout { threads: 128, ..l.clone() };
    assert_eq!((narrow.vertex_slots(), narrow.drawn_primitives()), (32, 32), "never more than declared");
    assert_eq!(l.groups_in(1 << 20), (1 << 20) / l.group_bytes());
    assert_eq!(l.groups_in(u64::MAX), 65_535, "never more than a dispatch takes");
    assert_eq!(f.cut, 0);
}

/// Linked as `link_stages` links a mesh program to a pixel program that never reads
/// TEXCOORD0: the output is neither stored nor has a place in the record, and the vertex
/// program does not declare it.
#[test]
fn an_output_the_pixel_program_never_reads_has_no_place() {
    let (container, native) = (mesh_container(), mesh(Shape { prim: TRIANGLE, ..Shape::default() }));
    let ms = translated(&container, &native).unwrap();
    let ps = pixel(false);
    let (outputs, unread) = link::unread(&ms.dxil, &ps.dxil).unwrap().expect("an output to leave out");
    assert_eq!(outputs, [("TEXCOORD".to_owned(), 0)]);
    assert_eq!(unread, [("TEXCOORD".to_owned(), 0)]);
    let linked = link::Linked { inputs: Vec::new(), outputs };
    let f = fallback_of(&ms, None, 1, || link::with_linked(linked, || translated(&container, &native))).unwrap();
    validate("the linked compute form", &f.expand);
    validate("the linked vertex program", &f.vertex);
    assert_eq!((f.layout.vertex_dwords, f.layout.primitive_dwords), (4, 2));
    let rows: Vec<Option<u32>> = signature_of(&f.vertex.dxil, FourCC::OSG1).into_iter().map(|e| e.2).collect();
    assert_eq!(rows, [Some(0), Some(2)], "the position and the primitive's output keep their registers");
    // Whole, the pixel program reads every output: nothing to link.
    assert!(link::unread(&ms.dxil, &pixel(true).dxil).unwrap().is_none());
}

/// A pipeline without a pixel program (depth alone) keeps no arbitrary per-vertex output:
/// the record holds positions, and the vertex program declares the position and the
/// primitive's own output.
#[test]
fn a_pipeline_without_a_pixel_program_keeps_the_position_alone() {
    use super::mesh_fallback::unread_of;
    let (container, native) = (mesh_container(), mesh(Shape { prim: TRIANGLE, ..Shape::default() }));
    let ms = translated(&container, &native).unwrap();
    let (outputs, unread) = unread_of(&ms.dxil, None).unwrap().expect("an arbitrary output");
    assert_eq!(outputs, [("TEXCOORD".to_owned(), 0)]);
    assert!(unread.is_empty());
    let linked = link::Linked { inputs: Vec::new(), outputs };
    let f = fallback_of(&ms, None, 1, || link::with_linked(linked, || translated(&container, &native))).unwrap();
    validate("the compute form without a pixel program", &f.expand);
    validate("its vertex program", &f.vertex);
    assert_eq!(f.layout.vertex_dwords, 4);
    // With a pixel program that reads everything there is nothing to leave out.
    assert!(unread_of(&ms.dxil, Some(&pixel(true).dxil)).unwrap().is_none());
    // A mesh program of the position alone has nothing either.
    let osg1 = container::signature(&[element("SV_Position", 0, 3, 0, 4)], false);
    let bare = HostShader { dxil: crate::dxbc::build(&[(FourCC::OSG1, &osg1)]), ..ms.clone() };
    assert!(unread_of(&bare.dxil, None).unwrap().is_none());
}

/// Outside [`super::mesh_fallback::expanded`] a mesh program stays a mesh program, and what
/// is not a mesh program is refused.
#[test]
fn only_a_mesh_program_asked_for_is_expanded() {
    let (container, native) = (mesh_container(), mesh(Shape { prim: TRIANGLE, ..Shape::default() }));
    let ms = translated(&container, &native).unwrap();
    assert_eq!(stage_of(&ms.dxil), 13);
    let ps = pixel(true);
    let refused = fallback_of(&ps, None, 0, || Ok(ps.clone()));
    assert!(matches!(refused, Err(ShaderError::Unsupported { .. })), "{refused:?}");
    assert!(super::mesh_fallback(&[], &ps, None, true).is_err(), "a pixel program's fallback");
}

fn transition(r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer; the barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(r) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// The dword a buffer of the fallback's is filled with before a draw: what an earlier draw
/// may have left anywhere (every corner 511, every count far past the maxima).
const STALE: u32 = 0xFFFF_FFFF;

/// The fallback's two passes on `host` as the layer runs them, into a `size` target: the
/// compute form dispatched `(groups, 1, 1)` into a buffer full of [`STALE`], a wait for its
/// stores, then the vertex and pixel programs drawn, an instance a group. With `indirect`
/// both read their counts from arguments laid out as the layer's clamp leaves a mesh record
/// (the groups, and 16 bytes on the draw of them), as the title's indirect mesh draws do. The
/// target's texels and the buffer's dwords afterwards.
fn run_fallback(
    host: &Host,
    f: &MeshFallback,
    ps: &HostShader,
    groups: u32,
    size: (u32, u32),
    indirect: bool,
) -> Result<(Vec<[f32; 4]>, Vec<u32>), String> {
    let err = |e: windows::core::Error| e.message().to_string();
    let compute_root = host.root_signature_for(&[(&f.expand, D3D12_SHADER_VISIBILITY_ALL)])?;
    let compute = host.compute_pipeline_with(&compute_root, &f.expand.dxil)?;
    let draw_root =
        host.root_signature_for(&[(&f.vertex, D3D12_SHADER_VISIBILITY_VERTEX), (ps, D3D12_SHADER_VISIBILITY_PIXEL)])?;
    let draw = host.pipeline_with(&draw_root, &f.vertex.dxil, &ps.dxil)?;
    let dev = &host.device;
    let (w, h) = size;
    let bytes = u64::from(f.layout.group_bytes()) * u64::from(groups.max(1));
    // SAFETY: D3D12 calls with descriptions that outlive them; resources are kept alive
    // until the fence says the GPU is done.
    unsafe {
        let queue: ID3D12CommandQueue = dev
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
            .map_err(err)?;
        let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(err)?;
        let list: ID3D12GraphicsCommandList =
            dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).map_err(err)?;
        let sample = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 };
        let buffer_desc = |size: u64, flags| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: sample,
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
            ..Default::default()
        };
        let make = |heap: D3D12_HEAP_TYPE, desc: &D3D12_RESOURCE_DESC, state, clear: Option<&D3D12_CLEAR_VALUE>| {
            let mut r: Option<ID3D12Resource> = None;
            dev.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                desc,
                state,
                clear.map(|c| c as *const _),
                &mut r,
            )
            .map_err(err)?;
            r.ok_or_else(|| "no resource".to_string())
        };
        let target = make(
            D3D12_HEAP_TYPE_DEFAULT,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(w),
                Height: h,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                SampleDesc: sample,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            Some(&D3D12_CLEAR_VALUE { Format: DXGI_FORMAT_R32G32B32A32_FLOAT, Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.0; 4] } }),
        )?;
        let heap = |ty| -> Result<ID3D12DescriptorHeap, String> {
            dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: ty,
                NumDescriptors: 1,
                Flags: if ty == D3D12_DESCRIPTOR_HEAP_TYPE_RTV {
                    D3D12_DESCRIPTOR_HEAP_FLAG_NONE
                } else {
                    D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE
                },
                ..Default::default()
            })
            .map_err(err)
        };
        let rtv_heap = heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV)?;
        let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
        dev.CreateRenderTargetView(&target, None, rtv);
        let (views, samplers) = (heap(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)?, heap(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER)?);
        // The buffer, stale all over.
        let buffer = make(
            D3D12_HEAP_TYPE_DEFAULT,
            &buffer_desc(bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
        )?;
        let stale = make(D3D12_HEAP_TYPE_UPLOAD, &buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_GENERIC_READ, None)?;
        let mut p = std::ptr::null_mut();
        stale.Map(0, None, Some(&mut p)).map_err(err)?;
        std::slice::from_raw_parts_mut(p.cast::<u32>(), (bytes / 4) as usize).fill(STALE);
        stale.Unmap(0, None);
        list.CopyBufferRegion(&buffer, 0, &stale, 0, bytes);
        list.ResourceBarrier(&[transition(&buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        let at = buffer.GetGPUVirtualAddress();
        // (heaps before a root signature that indexes them directly)
        list.SetDescriptorHeaps(&[Some(views.clone()), Some(samplers.clone())]);
        // The expansion: user data is root parameter 0, the buffer 1.
        list.SetComputeRootSignature(&compute_root);
        list.SetPipelineState(&compute);
        list.SetComputeRoot32BitConstants(0, 1, std::ptr::from_ref(&0u32).cast(), 0);
        list.SetComputeRootUnorderedAccessView(1, at);
        // (indirect) The record as clamped, and the draw beside it.
        let arguments = make(D3D12_HEAP_TYPE_UPLOAD, &buffer_desc(32, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_GENERIC_READ, None)?;
        let mut p = std::ptr::null_mut();
        arguments.Map(0, None, Some(&mut p)).map_err(err)?;
        let record = [groups, 1, 1, 0, f.layout.vertices_per_group(), groups, 0, 0];
        std::ptr::copy_nonoverlapping(record.as_ptr(), p.cast::<u32>(), record.len());
        arguments.Unmap(0, None);
        let signature = |kind: D3D12_INDIRECT_ARGUMENT_TYPE, stride: u32| -> Result<ID3D12CommandSignature, String> {
            let argument = D3D12_INDIRECT_ARGUMENT_DESC { Type: kind, ..Default::default() };
            let desc = D3D12_COMMAND_SIGNATURE_DESC { ByteStride: stride, NumArgumentDescs: 1, pArgumentDescs: &argument, NodeMask: 0 };
            let mut made: Option<ID3D12CommandSignature> = None;
            dev.CreateCommandSignature(&desc, None::<&ID3D12RootSignature>, &mut made).map_err(err)?;
            made.ok_or_else(|| "no command signature".to_string())
        };
        let (dispatches, draws) = (signature(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, 12)?, signature(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW, 16)?);
        if indirect {
            list.ExecuteIndirect(&dispatches, 1, &arguments, 0, None::<&ID3D12Resource>, 0);
        } else {
            list.Dispatch(groups, 1, 1);
        }
        // The draw reads what the dispatch stored: a wait for the buffer's unordered accesses.
        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::transmute_copy(&buffer) }),
            },
        }]);
        // The draw: user data of the vertex stage 0 and of the pixel stage 1, the buffer 2.
        list.SetGraphicsRootSignature(&draw_root);
        list.SetPipelineState(&draw);
        for param in 0..2 {
            list.SetGraphicsRoot32BitConstants(param, 1, std::ptr::from_ref(&0u32).cast(), 0);
        }
        list.SetGraphicsRootUnorderedAccessView(2, at);
        list.OMSetRenderTargets(1, Some(&rtv), false, None);
        list.RSSetViewports(&[D3D12_VIEWPORT { Width: w as f32, Height: h as f32, MaxDepth: 1.0, ..Default::default() }]);
        list.RSSetScissorRects(&[windows::Win32::Foundation::RECT { right: w as i32, bottom: h as i32, ..Default::default() }]);
        list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        if indirect {
            list.ExecuteIndirect(&draws, 1, &arguments, 16, None::<&ID3D12Resource>, 0);
        } else {
            list.DrawInstanced(f.layout.vertices_per_group(), groups, 0, 0);
        }
        // Both read back.
        list.ResourceBarrier(&[
            transition(&target, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE),
            transition(&buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
        ]);
        let pitch = (w as usize * 16).next_multiple_of(256);
        let texels_back = make(
            D3D12_HEAP_TYPE_READBACK,
            &buffer_desc((pitch * h as usize) as u64, D3D12_RESOURCE_FLAG_NONE),
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
        )?;
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&texels_back),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                        Width: w,
                        Height: h,
                        Depth: 1,
                        RowPitch: pitch as u32,
                    },
                },
            },
        };
        let src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&target),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        let words_back =
            make(D3D12_HEAP_TYPE_READBACK, &buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COPY_DEST, None)?;
        list.CopyBufferRegion(&words_back, 0, &buffer, 0, bytes);
        list.Close().map_err(err)?;
        queue.ExecuteCommandLists(&[Some(list.cast().map_err(err)?)]);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err)?;
        queue.Signal(&fence, 1).map_err(err)?;
        while fence.GetCompletedValue() < 1 {
            if let Err(e) = dev.GetDeviceRemovedReason() {
                return Err(format!("device removed: {}", err(e)));
            }
            std::thread::yield_now();
        }
        if let Err(e) = dev.GetDeviceRemovedReason() {
            return Err(format!("device removed: {}", err(e)));
        }
        let mut p = std::ptr::null_mut();
        texels_back.Map(0, None, Some(&mut p)).map_err(err)?;
        let mut texels = Vec::with_capacity((w * h) as usize);
        for y in 0..h as usize {
            texels.extend_from_slice(std::slice::from_raw_parts(p.cast::<u8>().add(y * pitch).cast::<[f32; 4]>(), w as usize));
        }
        texels_back.Unmap(0, None);
        let mut p = std::ptr::null_mut();
        words_back.Map(0, None, Some(&mut p)).map_err(err)?;
        let words = std::slice::from_raw_parts(p.cast::<u32>(), (bytes / 4) as usize).to_vec();
        words_back.Unmap(0, None);
        drop((stale, views, samplers, rtv_heap, arguments, dispatches, draws));
        Ok((texels, words))
    }
}

/// The mesh pipeline's picture of `ms` and `ps`, where `host` has mesh shaders.
fn run_mesh(host: &Host, ms: &HostShader, ps: &HostShader, groups: u32, size: (u32, u32)) -> Option<Vec<[f32; 4]>> {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
    // SAFETY: the query writes the structure of the given size.
    let queried = unsafe {
        host.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS7, (&raw mut options).cast(), size_of_val(&options) as u32)
    };
    if queried.is_err() || options.MeshShaderTier == D3D12_MESH_SHADER_TIER_NOT_SUPPORTED {
        return None;
    }
    let root = host
        .root_signature_for(&[(ms, D3D12_SHADER_VISIBILITY_MESH), (ps, D3D12_SHADER_VISIBILITY_PIXEL)])
        .expect("the mesh pipeline's root signature");
    let pso = host.mesh_pipeline_with(&root, &ms.dxil, &ps.dxil).expect("the mesh pipeline");
    let draw = Draw {
        roots: vec![(0, Root::Constants(vec![0])), (1, Root::Constants(vec![0]))],
        textures: &[],
        samplers: &[],
        vertices: &[],
        stride: 0,
        size,
        mesh_groups: groups,
    };
    Some(host.draw(&root, &pso, &draw).expect("the mesh draw"))
}

const SIZE: (u32, u32) = (16, 16);

/// What [`pixel`] writes at texel (`x`, `y`) of a [`SIZE`] target for the triangle of
/// [`mesh`]: TEXCOORD0's x and y interpolated at the texel's centre (x runs 0 to 1 over
/// four units of clip space from -1, y 0 to 2), the primitive's `own` output, 1.
fn expected(x: u32, y: u32, own: f32) -> [f32; 4] {
    let ndc_x = (x as f32 + 0.5) / SIZE.0 as f32 * 2.0 - 1.0;
    let ndc_y = 1.0 - (y as f32 + 0.5) / SIZE.1 as f32 * 2.0;
    [(ndc_x + 1.0) / 4.0, (ndc_y + 1.0) / 4.0 * 2.0, own, 1.0]
}

fn near(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 1e-4)
}

/// Every device there is to try: the host GPU and WARP.
fn hosts() -> Vec<(&'static str, Host)> {
    [("hardware", false), ("warp", true)].into_iter().filter_map(|(label, warp)| Some((label, Host::new(warp).ok()?))).collect()
}

/// The fallback's picture of [`mesh`]'s `shape` with `groups` groups on every device, checked
/// by `texel` (x, y, the texel) and, with `native`, against the mesh pipeline's where the
/// device has one; the buffer of each device, for the caller.
fn pictures(
    shape: Shape,
    groups: u32,
    native: bool,
    texel: impl Fn(u32, u32, [f32; 4]) -> bool,
) -> Vec<(MeshFallback, Vec<u32>)> {
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let (ms, f) = both_ways(shape);
    let ps = pixel(true);
    validate("the pixel program", &ps);
    let mut out = Vec::new();
    for (label, host) in hosts() {
        let (texels, words) = run_fallback(&host, &f, &ps, groups, SIZE, false).unwrap_or_else(|e| panic!("{label}: the fallback: {e}"));
        let wrong: Vec<(u32, u32, [f32; 4])> = (0..SIZE.0 * SIZE.1)
            .map(|n| (n % SIZE.0, n / SIZE.0))
            .map(|(x, y)| (x, y, texels[(y * SIZE.0 + x) as usize]))
            .filter(|&(x, y, t)| !texel(x, y, t))
            .collect();
        assert!(wrong.is_empty(), "{label}: {} texels of the fallback are wrong, the first {:?}", wrong.len(), wrong[0]);
        match native.then(|| run_mesh(&host, &ms, &ps, groups, SIZE)).flatten() {
            Some(mesh) => {
                let differ = texels.iter().zip(&mesh).filter(|(a, b)| a != b).count();
                assert_eq!(differ, 0, "{label}: texels differ between the fallback and the mesh pipeline");
                eprintln!("{label}: the fallback drew what the mesh pipeline drew");
            }
            None => eprintln!("{label}: the fallback checked on its own"),
        }
        out.push((f.clone(), words));
    }
    if out.is_empty() {
        eprintln!("no SM 6.6 device; skipped");
    }
    out
}

/// The dwords of group `g`'s record.
fn record<'a>(f: &MeshFallback, words: &'a [u32], g: u32) -> &'a [u32] {
    let dwords = (f.layout.group_bytes() / 4) as usize;
    &words[g as usize * dwords..][..dwords]
}

/// A program that asks for three vertices and one primitive: the fallback draws that one
/// triangle with its vertices' outputs interpolated and its own output constant, as the mesh
/// pipeline does, and the record holds the counts, the primitive and the three vertices;
/// every place past the counts keeps what an earlier draw left there, and is not drawn.
#[test]
fn the_fallback_draws_the_one_primitive_a_program_asks_for() {
    let shape = Shape { prim: TRIANGLE, counts: Some(0x1003), ..Shape::default() };
    for (f, words) in pictures(shape, 1, true, |x, y, t| near(t, expected(x, y, 7.0))) {
        let l = &f.layout;
        let r = record(&f, &words, 0);
        assert_eq!(r[..2], [1, 3], "the primitives and the vertices asked for");
        let (prims, verts) = (l.primitives_at() as usize, l.vertices_at() as usize);
        assert_eq!(r[prims..prims + 2], [TRIANGLE, 7.0f32.to_bits()], "primitive 0: its corners and its own output");
        assert!(r[prims + 2..verts].iter().all(|&w| w == STALE), "a primitive past the count was written");
        let float = |x: f32| x.to_bits();
        for (n, at) in [(0u32, (-1.0f32, -1.0f32)), (1, (3.0, -1.0)), (2, (-1.0, 3.0))] {
            let vertex = &r[verts + n as usize * 8..][..8];
            let (bit_x, bit_y) = ((n & 1) as f32, (n & 2) as f32);
            assert_eq!(
                vertex,
                [float(at.0), float(at.1), float(0.5), float(1.0), float(bit_x), float(bit_y), float(0.5), float(1.0)],
                "vertex {n}"
            );
        }
        assert!(r[verts + 3 * 8..].iter().all(|&w| w == STALE), "a vertex past the count was written");
    }
}

/// With the declared maxima every lane's primitive is drawn, 32 times the one triangle, the
/// last of them on top: the primitives' order is the mesh pipeline's.
#[test]
fn the_fallback_draws_every_primitive_in_order() {
    let shape = Shape { prim: TRIANGLE, ..Shape::default() };
    for (f, words) in pictures(shape, 1, true, |x, y, t| near(t, expected(x, y, 38.0))) {
        let r = record(&f, &words, 0);
        assert_eq!(r[..2], [32, 32], "the declared maxima");
        let prims = f.layout.primitives_at() as usize;
        for n in 0..32 {
            assert_eq!(r[prims + 2 * n..][..2], [TRIANGLE, (n as f32 + 7.0).to_bits()], "primitive {n}");
        }
        assert_eq!(r[2..4], [STALE; 2], "the two dwords of the header nothing uses");
        assert!(r[prims..].iter().all(|&w| w != STALE), "a place of the record was not written");
    }
}

/// A culled primitive (the console's bit 31) has no area: nothing is drawn.
#[test]
fn the_fallback_draws_no_culled_primitive() {
    let nothing = |_: u32, _: u32, t: [f32; 4]| t == [0.0; 4];
    for (f, words) in pictures(Shape { prim: TRIANGLE | CULL, ..Shape::default() }, 1, true, nothing) {
        let r = record(&f, &words, 0);
        let prims = f.layout.primitives_at() as usize;
        assert!((0..32).all(|n| r[prims + 2 * n] == 0), "a culled primitive's corners are all vertex 0");
    }
}

/// A program that asks for vertices and no primitive: the group's record says so, no
/// primitive's place is written (each keeps what an earlier draw left: corners far past the
/// record) and nothing is drawn. The fallback on its own: the mesh pipeline of this program
/// (per-primitive outputs, no primitive) lost the device on the development card.
#[test]
fn the_fallback_draws_nothing_for_no_primitive() {
    let nothing = |_: u32, _: u32, t: [f32; 4]| t == [0.0; 4];
    for (f, words) in pictures(Shape { prim: TRIANGLE, counts: Some(0x0003), ..Shape::default() }, 1, false, nothing) {
        let r = record(&f, &words, 0);
        assert_eq!(r[..2], [0, 3], "no primitive asked for");
        let (prims, verts) = (f.layout.primitives_at() as usize, f.layout.vertices_at() as usize);
        assert!(r[prims..verts].iter().all(|&w| w == STALE), "a primitive past the count was written");
    }
}

/// Two groups, each its own instance: the second group's triangle lies one unit of clip
/// space to the right (it covers the target's right half), and its primitive's output is the
/// group's. Each group's record is its own.
#[test]
fn the_fallback_draws_each_group_from_its_own_record() {
    let shape = Shape { prim: TRIANGLE, counts: Some(0x1003), by_group: true, ..Shape::default() };
    let texel = |x: u32, y: u32, t: [f32; 4]| {
        // (group 0's triangle everywhere; group 1's over it from the middle on, its
        // TEXCOORD0 one unit further left at each texel)
        let (left, right) = (expected(x, y, 7.0), expected(x, y, 39.0));
        let right = [right[0] - 0.25, right[1], right[2], right[3]];
        near(t, if x < SIZE.0 / 2 { left } else { right })
    };
    for (f, words) in pictures(shape, 2, true, texel) {
        let (prims, verts) = (f.layout.primitives_at() as usize, f.layout.vertices_at() as usize);
        for (g, own, x) in [(0, 7.0f32, -1.0f32), (1, 39.0, 0.0)] {
            let r = record(&f, &words, g);
            assert_eq!(r[..2], [1, 3], "group {g}");
            assert_eq!(r[prims..prims + 2], [TRIANGLE, own.to_bits()], "group {g}'s primitive");
            assert_eq!(r[verts], x.to_bits(), "group {g}'s first vertex");
        }
    }
}

/// Group-shared memory behind a barrier: each lane's vertex carries the neighbouring lane's
/// number, as in the mesh pipeline (the compute form is the same thread group).
#[test]
fn the_fallback_shares_memory_across_the_group() {
    let shape = Shape { prim: TRIANGLE, counts: Some(0x1003), shared: true, ..Shape::default() };
    // TEXCOORD0.x is 1, 0 and 3 at the three vertices: 1 - u + 2 v' over the triangle, u and
    // v' the weights of vertices 1 and 2 (`expected` gives u for x and 2 v' for y).
    let texel = |x: u32, y: u32, t: [f32; 4]| {
        let e = expected(x, y, 7.0);
        near(t, [1.0 - e[0] + e[1], e[1], e[2], e[3]])
    };
    for (f, words) in pictures(shape, 1, true, texel) {
        let verts = f.layout.vertices_at() as usize;
        let r = record(&f, &words, 0);
        for n in 0..3u32 {
            assert_eq!(r[verts + n as usize * 8 + 4], ((n ^ 1) as f32).to_bits(), "vertex {n}: its neighbour's number");
        }
    }
}

/// Two groups through indirect arguments laid out as the layer's clamp leaves a mesh record
/// (`dilih-gpu`'s `indirect::batch`: the groups to dispatch, and 16 bytes on the draw of
/// them, an instance a group): the picture and the records of the same draw made directly.
#[test]
fn the_fallback_draws_from_indirect_arguments() {
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let (_, f) = both_ways(Shape { prim: TRIANGLE, counts: Some(0x1003), by_group: true, ..Shape::default() });
    let ps = pixel(true);
    for (label, host) in hosts() {
        let direct = run_fallback(&host, &f, &ps, 2, SIZE, false).unwrap_or_else(|e| panic!("{label}: direct: {e}"));
        let indirect = run_fallback(&host, &f, &ps, 2, SIZE, true).unwrap_or_else(|e| panic!("{label}: indirect: {e}"));
        assert!(direct.0.iter().any(|t| t[3] != 0.0), "{label}: nothing drawn");
        assert!(direct.0 == indirect.0, "{label}: the pictures differ");
        assert_eq!(direct.1, indirect.1, "{label}: the records differ");
        // The second group's record is its own (its primitive's output is the group's).
        assert_eq!(record(&f, &indirect.1, 1)[f.layout.primitives_at() as usize + 1], 39.0f32.to_bits(), "{label}");
    }
}

/// A pixel program that reads the primitive's output alone, linked: the record has no place
/// for TEXCOORD0 and the picture is the primitive's output everywhere.
#[test]
fn the_fallback_draws_a_linked_pair() {
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let (container, native) = (mesh_container(), mesh(Shape { prim: TRIANGLE, counts: Some(0x1003), ..Shape::default() }));
    let ms = translated(&container, &native).unwrap();
    let ps = pixel(false);
    let (outputs, unread) = link::unread(&ms.dxil, &ps.dxil).unwrap().unwrap();
    // The pixel program without the input it never reads, as `link_stages` gives it.
    let ps = {
        let linked = link::Linked { inputs: unread, outputs: Vec::new() };
        link::with_linked(linked, || Ok::<_, ShaderError>(pixel(false))).unwrap()
    };
    let linked = link::Linked { inputs: Vec::new(), outputs };
    let f = fallback_of(&ms, None, 1, || link::with_linked(linked, || translated(&container, &native))).unwrap();
    for (label, host) in hosts() {
        let (texels, words) = run_fallback(&host, &f, &ps, 1, SIZE, false).unwrap_or_else(|e| panic!("{label}: {e}"));
        assert!(texels.iter().all(|t| *t == [1.0, 1.0, 7.0, 1.0]), "{label}: {:?}", texels[0]);
        let r = record(&f, &words, 0);
        assert_eq!(r[..2], [1, 3]);
        assert_eq!(r[f.layout.vertices_at() as usize..][..4], [(-1.0f32).to_bits(), (-1.0f32).to_bits(), 0.5f32.to_bits(), 1.0f32.to_bits()]);
    }
}

/// One group of the mesh program `ms` drawn by the device's own mesh pipeline with `ps`: the
/// texels of the target.
fn mesh_draw_of(host: &Host, ms: &HostShader, ps: &HostShader) -> Result<usize, String> {
    let root = host.root_signature_for(&[(ms, D3D12_SHADER_VISIBILITY_MESH), (ps, D3D12_SHADER_VISIBILITY_PIXEL)])?;
    let pso = host.mesh_pipeline_with(&root, &ms.dxil, &ps.dxil)?;
    let draw = Draw {
        roots: vec![(0, Root::Constants(vec![0])), (1, Root::Constants(vec![0]))],
        textures: &[],
        samplers: &[],
        vertices: &[],
        stride: 0,
        size: SIZE,
        mesh_groups: 1,
    };
    host.draw(&root, &pso, &draw).map(|t| t.len())
}

/// A tool, not a test of the translator: which mesh programs that ask for no primitive the
/// card's own mesh pipeline survives (`--ignored no_primitive_on_the_card --nocapture`).
/// Found with the fallback's tests. On the development card (RTX 5080, December 2026) the
/// mesh pipeline of [`mesh`]'s program stopped the card (device removed, "the GPU will not
/// respond to more commands") where the program asked for no primitive and had a
/// per-primitive output, with 3 vertices and with none; with one primitive it drew, and
/// without the per-primitive output it drew nothing, as the program of a position alone
/// does (`a_mesh_program_draws_what_it_asks_for`). WARP drew nothing where the card stopped.
/// Why the card stops is not known: the lowering leaves out the stores past a program's own
/// counts, so nothing is written out of range, and dxil.dll takes each program. The fallback
/// is no part of it (its tests of no primitive run on their own).
/// One fresh device a variant, and a pause after a lost one: each loss is a reset of the
/// driver, and Windows stops a PC that resets it five times in a minute.
#[test]
#[ignore = "a tool: each variant may reset the display driver"]
fn mesh_programs_of_no_primitive_on_the_card() {
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let ps = super::host::stub_ps();
    let variants = [
        ("3 vertices, 1 primitive, a per-primitive output", Shape { prim: TRIANGLE, counts: Some(0x1003), ..Shape::default() }),
        ("0 vertices, 0 primitives, a per-primitive output", Shape { prim: TRIANGLE, counts: Some(0x0000), ..Shape::default() }),
        ("3 vertices, 0 primitives, no per-primitive output", Shape { prim: TRIANGLE, counts: Some(0x0003), bare: true, ..Shape::default() }),
        ("3 vertices, 0 primitives, a per-primitive output", Shape { prim: TRIANGLE, counts: Some(0x0003), ..Shape::default() }),
    ];
    for (what, shape) in variants {
        let osg1 = container::signature(&[element("SV_Position", 0, 3, 0, 4), element("TEXCOORD", 0, 0, 1, 4)], false);
        let prim = [element("TEXCOORD", 1, 0, 2, 1)];
        let psg1 = container::signature(if shape.bare { &[][..] } else { &prim[..] }, false);
        let bytes = crate::dxbc::build(&[(FourCC::OSG1, &osg1), (FourCC::PSG1, &psg1)]);
        let ms = translated(&bytes, &mesh(shape)).expect("the mesh program");
        validate(what, &ms);
        let Ok(host) = Host::new(false) else {
            eprintln!("{what}: no device");
            continue;
        };
        let done = mesh_draw_of(&host, &ms, &ps);
        eprintln!("NO-PRIMITIVE {what}, a pixel program that reads nothing: {done:?}");
        if done.is_err() {
            std::thread::sleep(std::time::Duration::from_secs(25));
        }
    }
}
