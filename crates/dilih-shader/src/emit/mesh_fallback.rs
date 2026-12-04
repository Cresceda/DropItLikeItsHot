//! Mesh programs on a card without mesh shaders (`DILIH_MESH_FALLBACK` in `dilih-gpu`; D3D12
//! `MeshShaderTier` not supported: GTX 10 series, GTX 16 series on old drivers, RX 5000,
//! Vega): the title draws much of its world with them, and without a mesh pipeline every such
//! draw is dropped.
//!
//! [`mesh_fallback`] gives a mesh program and its pixel program as three programs that any
//! card of shader model 6.6 runs:
//!
//! 1. **The expansion** ([`MeshFallback::expand`], `cs_6_6`): the mesh program itself, lowered
//!    as it is for a mesh pipeline (same thread group, same group-shared memory and barriers,
//!    same bindings, the group id from `SV_GroupID`), with its outputs stored to a raw buffer
//!    of ours instead of handed to the rasteriser (`bitcode::unmesh`). The host dispatches it
//!    with the title's group count, `Dispatch(x, 1, 1)` for `DispatchMesh(x, 1, 1)`, the
//!    buffer bound as the root UAV `u<SLOT_MESH_OUT>` in [`super::ROOT_CBV_SPACE`].
//! 2. **The vertex program** ([`MeshFallback::vertex`], `vs_6_6`, ours): it binds that buffer
//!    alone (the same root UAV, read) and no vertex input. Drawn as triangle lists with
//!    `DrawInstanced(MeshLayout::vertices_per_group(), groups, 0, 0)`: the instance is the
//!    thread group, vertex `3p + c` corner `c` of the group's primitive `p`. It reads the
//!    primitive's corner, then that vertex's outputs and the primitive's own, and writes them
//!    under the signature the mesh program declared, per-vertex and per-primitive elements
//!    together (the per-primitive ones constant), so the title's pixel program links as it
//!    does to the mesh program.
//! 3. **The pixel program**: the title's, as translated for the mesh pipeline.
//!
//! What the mesh stage's own rules come to:
//! - **Limits.** The buffer holds a record of the declared maxima for every group
//!   ([`MeshLayout`]): nothing is cut to D3D12's 32 KiB of mesh outputs, though the maxima
//!   the lowering brought down to the lane count for it stay down (lane `n` writes only
//!   vertex and primitive `n`).
//! - **Counts.** `SetMeshOutputCounts` becomes the group's two counts in its record; the
//!   vertex program draws nothing for a primitive at or past the count (a place of an
//!   earlier draw's data).
//! - **Culling.** The console culls with its primitive export (bit 31), which the lowering
//!   turns into corners (0, 0, 0): three times one vertex, no area, here as in a mesh
//!   pipeline. `SV_CullPrimitive` is never exported by the console's programs.
//! - **`SV_PrimitiveID`.** Never exported by the console's mesh programs either (and a pixel
//!   program that reads it is not translated); the id the input assembler makes is the
//!   primitive's place in its group.
//! - **Group-shared memory, barriers.** As lowered: the expansion is a thread group like the
//!   mesh program's.
//! - **Amplification stages** are not translated at all (the title has none).
//!
//! Not a switch of the shared translations: the host asks for these three per pipeline, as
//! it does for linked stages (`link_stages`), so the shader cache's entries are those of any
//! other run.

use std::cell::RefCell;

use super::bitcode::unmesh::Rewrite;
use super::bitcode::{Attr, Bin, Cast, Term, V, pred};
use super::container::SigElement;
use super::shader::Shader;
use super::{HostShader, link, translate};
use crate::ShaderError;
use crate::native::HwStage;

/// The root UAV `u<SLOT_MESH_OUT>` in [`super::ROOT_CBV_SPACE`]: the buffer a mesh program's
/// compute form writes its outputs to and the vertex program of [`mesh_fallback`] reads them
/// from ([`MeshLayout`]). The host's, never the title's.
pub const SLOT_MESH_OUT: u8 = 217;

/// The dwords before a group's primitive records: its primitives, its vertices, two unused.
const HEADER_DWORDS: u32 = 4;

thread_local! {
    /// While some: a mesh program finished on this thread is finished as its compute form
    /// ([`expand`]), and each one's container and layout are noted here ([`note`]).
    static EXPANDING: RefCell<Option<Vec<(Vec<u8>, MeshLayout)>>> = const { RefCell::new(None) };
}

const NOT_TAKEN: ShaderError = ShaderError::Unsupported {
    offset: 0,
    what: "a mesh program the fallback for cards without mesh shaders does not take",
};

/// Where a mesh program's outputs lie in the buffer its compute form writes
/// ([`SLOT_MESH_OUT`]): one record per thread group, group `g` of the dispatch at byte
/// `g * group_bytes()`.
///
/// | dwords                 | what                                                           |
/// |------------------------|----------------------------------------------------------------|
/// | 0, 1                   | the primitives and the vertices the group asks for             |
/// | 2, 3                   | nothing                                                        |
/// | from `primitives_at()` | `max_primitives` records of `primitive_dwords`: the corners (ten bits each; 0: culled), then the per-primitive outputs |
/// | from `vertices_at()`   | `vertex_slots()` records of `vertex_dwords`: the per-vertex outputs, element after element, a dword a column |
///
/// Lane `n` of the group writes vertex `n` and primitive `n` alone, so a program whose
/// maxima pass its lanes has no vertex past them (the lowering culls every primitive that
/// names one) and only culled primitives past them: the record keeps no vertex place past
/// the lanes, and the host draws no primitive past them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshLayout {
    /// The thread group's lanes (`[numthreads(threads, 1, 1)]`).
    pub threads: u32,
    pub max_vertices: u32,
    pub max_primitives: u32,
    pub vertex_dwords: u32,
    pub primitive_dwords: u32,
    /// The per-vertex output elements as the mesh program declares them, each with its first
    /// dword in a vertex record.
    pub(crate) vertex: Vec<(SigElement, u32)>,
    /// The per-primitive ones, each with its first dword in a primitive record.
    pub(crate) primitive: Vec<(SigElement, u32)>,
}

impl MeshLayout {
    pub(crate) fn of(
        threads: u32,
        max_vertices: u32,
        max_primitives: u32,
        outputs: &[SigElement],
        prims: &[SigElement],
    ) -> MeshLayout {
        let place = |elements: &[SigElement], first: u32| {
            let mut at = first;
            let placed: Vec<(SigElement, u32)> = elements
                .iter()
                .map(|e| {
                    let here = at;
                    at += u32::from(e.cols);
                    (e.clone(), here)
                })
                .collect();
            (placed, at)
        };
        let (vertex, vertex_dwords) = place(outputs, 0);
        // (a primitive's corners first)
        let (primitive, primitive_dwords) = place(prims, 1);
        MeshLayout { threads, max_vertices, max_primitives, vertex_dwords, primitive_dwords, vertex, primitive }
    }

    /// The dword a group's primitive records begin at.
    pub fn primitives_at(&self) -> u32 {
        HEADER_DWORDS
    }

    /// The dword its vertex records begin at.
    pub fn vertices_at(&self) -> u32 {
        HEADER_DWORDS + self.max_primitives * self.primitive_dwords
    }

    /// The vertices a group's record has places for: the declared maximum, and no more than
    /// the group has lanes.
    pub fn vertex_slots(&self) -> u32 {
        self.max_vertices.min(self.threads)
    }

    /// The primitives of a group that can be other than culled: likewise.
    pub fn drawn_primitives(&self) -> u32 {
        self.max_primitives.min(self.threads)
    }

    /// The bytes of a group's record (a multiple of 16).
    pub fn group_bytes(&self) -> u32 {
        (self.vertices_at() + self.vertex_slots() * self.vertex_dwords).next_multiple_of(4) * 4
    }

    /// The vertices the host draws for each group (instance): three per primitive that can
    /// be other than culled.
    pub fn vertices_per_group(&self) -> u32 {
        3 * self.drawn_primitives()
    }

    /// The groups a buffer of `bytes` has room for, at most what a dispatch takes (65,535).
    pub fn groups_in(&self, bytes: u64) -> u32 {
        (bytes / u64::from(self.group_bytes().max(1))).min(65_535) as u32
    }
}

/// [`Shader::finish`]'s part: inside [`expanded`], a mesh program becomes its compute form
/// before it is written; its layout, for [`note`] once the container is made. `None`: the
/// program is finished as it is (not a mesh program, not asked for, or outputs stored in a
/// way the buffer has no place for).
pub(super) fn expand(s: &mut Shader) -> Option<MeshLayout> {
    let mesh = s.mesh?;
    if !EXPANDING.with_borrow(Option::is_some) {
        return None;
    }
    let threads = s.threads?[0];
    let layout = MeshLayout::of(threads, mesh.max_vertices, mesh.max_primitives, &s.outputs, &s.prims);
    if !s.m.mesh_outputs_fit(&layout) {
        return None;
    }
    // The buffer and the group's place in it, before anything else of the entry block.
    let entry = s.entry;
    let from = s.m.body_len(entry);
    let handle = s.root_uav_handle(SLOT_MESH_OUT);
    let (zero, i32t) = (s.m.i32(0), s.t.i32);
    let group = s.op(entry, "groupId.i32", Attr::ReadNone, i32t, 94, &[zero]);
    let bytes = s.m.i32(layout.group_bytes());
    let base = s.m.bin(entry, Bin::Mul, group, bytes);
    s.m.bring_forward(entry, from);
    s.m.mesh_to_buffer(&Rewrite { handle, base, layout: &layout });
    // A compute program from here on: no mesh state, no signatures.
    s.mesh = None;
    s.outputs.clear();
    s.prims.clear();
    Some(layout)
}

/// [`Shader::finish`]'s other part: the finished `container` is the compute form of a mesh
/// program whose outputs lie as `layout` says.
pub(super) fn note(container: &[u8], layout: MeshLayout) {
    EXPANDING.with_borrow_mut(|made| {
        if let Some(made) = made {
            made.push((container.to_vec(), layout));
        }
    });
}

/// The mesh program `translate` translates, as its compute form: as translated (its stage
/// still the mesh stage, its bindings the mesh program's, without [`SLOT_MESH_OUT`]) and its
/// layout. `translate` runs with every mesh program finished so; an error if what it returns
/// is not one of them.
pub(crate) fn expanded(
    translate: impl FnOnce() -> Result<HostShader, ShaderError>,
) -> Result<(HostShader, MeshLayout), ShaderError> {
    let outer = EXPANDING.replace(Some(Vec::new()));
    let translated = translate();
    let made = EXPANDING.replace(outer).unwrap_or_default();
    let shader = translated?;
    // (a program may be lowered more than once before one form is kept: the kept one's)
    let layout = made.into_iter().rev().find(|(container, _)| *container == shader.dxil).ok_or(NOT_TAKEN)?.1;
    Ok((shader, layout))
}

/// A mesh program and its pixel program for a pipeline on a card without mesh shaders
/// ([`mesh_fallback`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshFallback {
    /// The mesh program as a compute program: dispatched `(groups, 1, 1)` with the mesh
    /// stage's bindings (those of its shared translation) and the buffer at
    /// [`SLOT_MESH_OUT`], which is in its `root_uavs`.
    pub expand: HostShader,
    /// The vertex program that reads the buffer (its only binding, [`SLOT_MESH_OUT`]).
    pub vertex: HostShader,
    /// The pixel program translated for this pipeline, where it leaves inputs out
    /// (`link_stages`); `None`: the shared translation.
    pub pixel: Option<HostShader>,
    pub layout: MeshLayout,
    /// The per-vertex output elements left out because the pixel program never reads them.
    pub cut: usize,
}

/// The mesh program `ms` (container `ms_container`, `ms` its shared translation) for a
/// pipeline on a card without mesh shaders, with the pixel program `ps` drawn with it, if
/// any (container and shared translation). With `link` the pair is linked as `link_stages`
/// links it where that changes neither program's bindings: outputs the pixel program never
/// reads are neither computed nor stored, which is most of what a group's record costs; and
/// a pipeline without a pixel program (depth alone) keeps no arbitrary output at all.
///
/// An error if the mesh program does not translate, stores its outputs in a way the buffer
/// has no place for, or binds anything differently from its shared translation (the
/// pipeline's root signatures are made from the shared ones).
pub fn mesh_fallback(
    ms_container: &[u8],
    ms: &HostShader,
    ps: Option<(&[u8], &HostShader)>,
    link: bool,
) -> Result<MeshFallback, ShaderError> {
    if ms.stage != HwStage::Ms {
        return Err(NOT_TAKEN);
    }
    if link && let Ok(Some(done)) = linked(ms_container, ms, ps) {
        return Ok(done);
    }
    fallback_of(ms, None, 0, || translate(ms_container))
}

/// What a pipeline of the emitted mesh program `ms` and the emitted pixel program `ps`
/// (`None`: a pipeline without one) leaves out when its stages are linked, by name and
/// index: the mesh program's arbitrary outputs nothing reads, and the pixel program's
/// inputs it never reads. `None`: nothing to leave out.
pub(crate) fn unread_of(ms: &[u8], ps: Option<&[u8]>) -> Result<Option<(link::Names, link::Names)>, ShaderError> {
    match ps {
        Some(ps) => link::unread(ms, ps),
        None => {
            let outputs = link::arbitrary_outputs(ms)?;
            Ok((!outputs.is_empty()).then_some((outputs, Vec::new())))
        }
    }
}

/// [`mesh_fallback`] of the two linked; `None` where linking would leave them as they are.
fn linked(
    ms_container: &[u8],
    ms: &HostShader,
    ps: Option<(&[u8], &HostShader)>,
) -> Result<Option<MeshFallback>, ShaderError> {
    if ps.is_some_and(|(_, ps)| ps.stage != HwStage::Ps) {
        return Ok(None);
    }
    let Some((outputs, unread)) = unread_of(&ms.dxil, ps.map(|(_, ps)| &ps.dxil[..]))? else {
        return Ok(None);
    };
    let cut = outputs.len();
    let pixel = match ps {
        Some((ps_container, ps)) if !unread.is_empty() => {
            let linked = link::with_linked(link::Linked { inputs: unread, outputs: Vec::new() }, || translate(ps_container))?;
            if !same_bindings(ps, &linked) {
                return Ok(None);
            }
            Some(linked)
        }
        _ => None,
    };
    let for_pipeline = link::Linked { inputs: Vec::new(), outputs };
    fallback_of(ms, pixel, cut, || link::with_linked(for_pipeline, || translate(ms_container))).map(Some)
}

/// Whether two translations of one program bind the same (everything but their code).
fn same_bindings(a: &HostShader, b: &HostShader) -> bool {
    HostShader { dxil: Vec::new(), ..a.clone() } == HostShader { dxil: Vec::new(), ..b.clone() }
}

/// The fallback of the mesh program `translate` translates, whose shared translation is `ms`.
pub(crate) fn fallback_of(
    ms: &HostShader,
    pixel: Option<HostShader>,
    cut: usize,
    translate: impl FnOnce() -> Result<HostShader, ShaderError>,
) -> Result<MeshFallback, ShaderError> {
    let (mut expand, layout) = expanded(translate)?;
    if !same_bindings(ms, &expand) {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "a mesh program whose compute form binds otherwise than its shared translation",
        });
    }
    expand.stage = HwStage::Cs;
    expand.root_uavs.push(SLOT_MESH_OUT);
    let vertex = pass_through(&layout)?;
    Ok(MeshFallback { expand, vertex, pixel, layout, cut })
}

/// The position of every corner of a primitive that is not drawn (culled by the group's own
/// count): one point for all three, left of the view.
const NOT_DRAWN: [f32; 4] = [-2.0, -2.0, 0.0, 1.0];

/// The vertex program that reads a group's record back ([`MeshLayout`]): see the module
/// notes. Its inputs are the vertex and instance ids alone.
pub(crate) fn pass_through(layout: &MeshLayout) -> Result<HostShader, ShaderError> {
    let refuse = |what| Err(ShaderError::Unsupported { offset: 0, what });
    if layout.vertex_slots() == 0 || layout.drawn_primitives() == 0 {
        return refuse("a mesh program of no vertices or no primitives");
    }
    let elements = || layout.vertex.iter().chain(&layout.primitive).map(|(e, _)| e);
    if !layout.vertex.iter().any(|(e, _)| e.kind == 3 && e.comp == 9 && e.cols == 4) {
        return refuse("a mesh program without a position");
    }
    if elements().any(|e| e.row.is_none() || e.cols == 0 || e.col + e.cols > 4) {
        return refuse("a mesh output without a register");
    }
    // (per-vertex and per-primitive elements share the vertex program's one signature)
    let all: Vec<&SigElement> = elements().collect();
    let overlap = |a: &SigElement, b: &SigElement| a.row == b.row && a.col < b.col + b.cols && b.col < a.col + a.cols;
    if (0..all.len()).any(|i| (0..i).any(|j| overlap(all[i], all[j]))) {
        return refuse("per-vertex and per-primitive mesh outputs in one register");
    }

    let mut s = Shader::new(false);
    let e = s.entry;
    let (i32t, void, res) = (s.t.i32, s.t.void, s.t.res_ret);
    let id = |name: &str, kind: u8, row: u32| SigElement {
        name: name.into(),
        index: 0,
        kind,
        comp: 5,
        interp: 0,
        row: Some(row),
        col: 0,
        cols: 1,
        usage: 1,
        half: false,
    };
    s.inputs = vec![id("SV_VertexID", 1, 0), id("SV_InstanceID", 2, 1)];
    let input = |s: &mut Shader, element: u32| {
        let args = [s.m.i32(element), s.m.i32(0), s.m.i8(0), s.m.undef(i32t)];
        s.op(e, "loadInput.i32", Attr::ReadNone, i32t, 4, &args)
    };
    let (vertex, group) = (input(&mut s, 0), input(&mut s, 1));
    let buffer = s.root_uav_handle(SLOT_MESH_OUT);
    // `n` dwords from byte `at`, as floats (four a read).
    let read = |s: &mut Shader, at: V, n: u32| -> Vec<V> {
        let mut words = Vec::with_capacity(n as usize);
        for first in (0..n).step_by(4) {
            let here = if first == 0 {
                at
            } else {
                let plus = s.m.i32(first * 4);
                s.m.bin(e, Bin::Add, at, plus)
            };
            let count = (n - first).min(4);
            let (undef, mask, align) = (s.m.undef(i32t), s.m.i8((1u8 << count) - 1), s.m.i32(4));
            let r = s.op(e, "rawBufferLoad.f32", Attr::ReadOnly, res, 139, &[buffer, here, undef, mask, align]);
            words.extend((0..count).map(|k| s.m.extract(e, r, k)));
        }
        words
    };
    let k = |s: &mut Shader, v: u32| s.m.i32(v);

    // The primitive and its corner this vertex is, and the group's record.
    let three = k(&mut s, 3);
    let primitive = s.m.bin(e, Bin::UDiv, vertex, three);
    let whole = s.m.bin(e, Bin::Mul, primitive, three);
    let corner = s.m.bin(e, Bin::Sub, vertex, whole);
    let group_bytes = k(&mut s, layout.group_bytes());
    let base = s.m.bin(e, Bin::Mul, group, group_bytes);
    // Drawn: below the primitives the group asked for.
    let asked = read(&mut s, base, 1)[0];
    let asked = s.m.cast(e, Cast::Bitcast, asked, i32t);
    let drawn = s.m.cmp(e, pred::IULT, primitive, asked);
    // The primitive's record: its corners, then its own outputs.
    let (stride, first) = (k(&mut s, layout.primitive_dwords * 4), k(&mut s, layout.primitives_at() * 4));
    let within = s.m.bin(e, Bin::Mul, primitive, stride);
    let records = s.m.bin(e, Bin::Add, base, first);
    let at = s.m.bin(e, Bin::Add, records, within);
    let own = read(&mut s, at, layout.primitive_dwords);
    let corners = s.m.cast(e, Cast::Bitcast, own[0], i32t);
    let (ten, nine_bits, zero) = (k(&mut s, 10), k(&mut s, 0x1FF), k(&mut s, 0));
    let shift = s.m.bin(e, Bin::Mul, corner, ten);
    let index = s.m.bin(e, Bin::LShr, corners, shift);
    let index = s.m.bin(e, Bin::And, index, nine_bits);
    // A place nothing wrote in this draw (a primitive not drawn) names any vertex: the
    // record's first, and never one past the record.
    let index = s.m.select(e, drawn, index, zero);
    let last = k(&mut s, layout.vertex_slots() - 1);
    let index = s.op(e, "binary.i32", Attr::ReadNone, i32t, 40, &[index, last]);
    let (stride, first) = (k(&mut s, layout.vertex_dwords * 4), k(&mut s, layout.vertices_at() * 4));
    let within = s.m.bin(e, Bin::Mul, index, stride);
    let records = s.m.bin(e, Bin::Add, base, first);
    let at = s.m.bin(e, Bin::Add, records, within);
    let corner_words = read(&mut s, at, layout.vertex_dwords);

    let not_drawn = NOT_DRAWN.map(|x| s.m.f32(x.to_bits()));
    let nothing = s.m.f32(0);
    let mut outputs = Vec::with_capacity(all.len());
    for (words, placed) in [(&corner_words, &layout.vertex), (&own, &layout.primitive)] {
        for (element, first) in placed {
            let sig = outputs.len() as u32;
            for column in 0..element.cols {
                // (a column the mesh program never writes: nothing, not an earlier draw's)
                let written = element.usage >> column & 1 != 0;
                let word = if written { words[(first + u32::from(column)) as usize] } else { nothing };
                let (suffix, value) = match (element.kind, element.comp) {
                    (3, _) => (".f32", s.m.select(e, drawn, word, not_drawn[usize::from(column)])),
                    (_, 9) => (".f32", word),
                    _ => (".i32", s.m.cast(e, Cast::Bitcast, word, i32t)),
                };
                let args = [s.m.i32(sig), s.m.i32(0), s.m.i8(column), value];
                s.op(e, &format!("storeOutput{suffix}"), Attr::NoUnwind, void, 5, &args);
            }
            outputs.push(SigElement { usage: (1 << element.cols) - 1, half: false, ..element.clone() });
        }
    }
    s.outputs = outputs;
    s.m.terminate(e, Term::Ret);
    Ok(HostShader {
        stage: HwStage::Vs,
        dxil: s.finish(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: vec![SLOT_MESH_OUT],
        root_indexed_views: Vec::new(),
        ray_queries: Default::default(),
        half_views: Vec::new(),
        table_reads: None,
    })
}
