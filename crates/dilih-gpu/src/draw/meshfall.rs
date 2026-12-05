//! Mesh draws of a pipeline made for a card without mesh shaders (`crate::meshfall`,
//! `crate::pipeline::host::Fallback`): the mesh program's compute form dispatched with the
//! title's group count, a wait, then the draw of what it wrote with the title's pixel
//! program.

use std::sync::atomic::Ordering;

use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST};
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
#[cfg(feature = "diagnostics")]
use windows::core::Interface;

use super::{DRAWN, GivenRoot, State, TRIANGLE_FAN, mesh_kept, mesh_test};
use crate::host::HostList;
use crate::indirect::batch;
use crate::meshfall::{CUT, DIRECT, INDIRECT, SHAPE, UNPLACED, note};
use crate::object::This;
use crate::pipeline::host::{Fallback, HostPipeline};

/// The PC's indirect argument kinds of the two executions a mesh record becomes, and of the
/// mesh record itself.
const DRAW: u32 = 0;
const DISPATCH: u32 = 2;
const MESH: u32 = 10;

/// The mark of a host list's first fallback draw (`HostList::first_use`).
const HALF_USE: usize = usize::MAX - 0x79;

/// Where a fallback draw's group count is.
enum Groups<'a> {
    /// A direct mesh dispatch's.
    Known(u32),
    /// An indirect one's: the scratch buffer of a batch, and the place of the clamped record
    /// in it (the draw's arguments [`batch::MESH_DRAW_AT`] after it).
    Clamped(&'a ID3D12Resource, u64),
}

impl State {
    /// The bound pipeline and its fallback, if it is a mesh pipeline made for a card without
    /// mesh shaders (the variant for the bound target formats, as a draw takes it).
    fn mesh_fallback(&self) -> Option<(&'static HostPipeline, &'static Fallback)> {
        let p: &'static HostPipeline = crate::pipeline::host_pipeline_for(self.pipeline as This, &self.target_formats)?;
        Some((p, p.fallback.as_deref()?))
    }

    /// A direct mesh dispatch of `x` groups, if the bound pipeline is drawn by the fallback:
    /// whether it ran. `None`: not a fallback pipeline (the caller dispatches the mesh
    /// program, or drops the draw for want of a pipeline).
    pub(super) fn fallback_dispatch_mesh(&mut self, list: &HostList, x: u32) -> Option<bool> {
        let (p, f) = self.mesh_fallback()?;
        if mesh_test() == 1 || !mesh_kept(self.pipeline) {
            return Some(false);
        }
        // (no group: nothing to write and nothing to draw)
        if x == 0 {
            return Some(true);
        }
        if x > f.groups {
            note(CUT);
            once!(target: "dilih_gpu::meshfall", x, room = f.groups, "mesh fallback: a mesh dispatch of more groups than half the buffer holds: cut (DILIH_MESH_FALLBACK_MB)");
        }
        let ran = self.fallback_run(list, p, f, Groups::Known(x.min(f.groups)));
        note(if ran { DIRECT } else { UNPLACED });
        Some(ran)
    }

    /// An indirect mesh execution (`max` records `stride` bytes apart at title address
    /// `arguments`, `counted`: with a count buffer) of a pipeline drawn by the fallback:
    /// whether it ran. One record without a count buffer, clamped in a batch (whatever
    /// `DILIH_INDIRECT_BATCH` says: the batch's pass makes the draw's arguments); anything
    /// else is not drawn.
    pub(super) fn fallback_execute_indirect(
        &mut self,
        list: &HostList,
        (stride, max): (u32, u32),
        arguments: u64,
        counted: bool,
    ) -> bool {
        let Some((p, f)) = self.mesh_fallback() else {
            return false;
        };
        if mesh_test() == 1 || !mesh_kept(self.pipeline) {
            return false;
        }
        if counted || max != 1 {
            note(SHAPE);
            once!(target: "dilih_gpu::meshfall", max, counted, "mesh fallback: an indirect mesh draw of several records or with a count buffer is not drawn");
            return false;
        }
        let len = u64::from(stride.max(12));
        let Some(args) = crate::shadow::find_any(arguments, len) else {
            return false;
        };
        #[cfg(feature = "diagnostics")]
        crate::host::refresh_kind(6);
        args.refresh(list, arguments, len);
        // The record clamped with the draw it becomes beside it: the vertices of an
        // instance and the groups the buffer has room for are the job's.
        let extra = batch::mesh_draw(f.vertices, f.groups);
        let Some((scratch, at)) = self.batched(list, &args, arguments, MESH, extra) else {
            note(UNPLACED);
            once!(target: "dilih_gpu::meshfall", "mesh fallback: an indirect mesh draw whose record could not be clamped in a batch is not drawn");
            return false;
        };
        self.window = None;
        let ran = self.fallback_run(list, p, f, Groups::Clamped(&scratch, at));
        note(if ran { INDIRECT } else { UNPLACED });
        ran
    }

    /// The two passes of a fallback draw of the pipeline `p` (see the module notes). False,
    /// with nothing drawn, if the buffer or a signature is missing or a bind fails.
    fn fallback_run(&mut self, list: &HostList, p: &HostPipeline, f: &Fallback, groups: Groups) -> bool {
        let Some(buffer) = crate::meshfall::buffer() else {
            return false;
        };
        let signatures = match groups {
            Groups::Known(_) => None,
            Groups::Clamped(..) => match (super::host_signature(DISPATCH, 12), super::host_signature(DRAW, 16)) {
                (Some(dispatch), Some(draw)) => Some((dispatch, draw)),
                _ => return false,
            },
        };
        #[cfg(feature = "diagnostics")]
        let timed = if signatures.is_some() { crate::host::passtimes::Kind::IndirectMesh } else { crate::host::passtimes::Kind::Mesh };
        // The expansion: the mesh stage's bindings are the title's graphics root arguments,
        // given to a compute root signature.
        std::mem::swap(&mut self.graphics, &mut self.compute);
        let mut bound = self.bind(list, &f.expand, true);
        if bound && self.planes_due(list) {
            bound = self.bind(list, &f.expand, true);
        }
        std::mem::swap(&mut self.graphics, &mut self.compute);
        if !bound {
            return false;
        }
        let l = &list.list;
        // The other half of the buffer than the fallback draw before this one in the host
        // list took: this dispatch writes where no draw still reads. A host list's first
        // (a new list after a cut, or this one after its reset) knows of no draw before it:
        // it waits for whatever still reads the buffer.
        let first = list.first_use(HALF_USE);
        let out = buffer.half(self.mesh_half);
        self.mesh_half = !self.mesh_half;
        if !self.same_root(true, f.expand_out, GivenRoot::View(2, out)) {
            // SAFETY: an open list with the expansion's root signature; the buffer lives as
            // long as the process.
            unsafe { l.SetComputeRootUnorderedAccessView(f.expand_out, out) };
        }
        #[cfg(feature = "diagnostics")]
        {
            list.note_op(|| format!("mesh fallback: the compute form of {}", p.name));
            if signatures.is_some() {
                list.ran_indirect(f.expand.pso.as_raw() as usize, &f.expand.name, DISPATCH, 1, &self.user);
            }
            list.pass_begin(timed, || crate::pipeline::label(self.pipeline as This));
        }
        // SAFETY: an open list with everything set; the scratch buffer is kept alive by the
        // list and readable as arguments (`crate::indirect`), the signatures are cached.
        unsafe {
            if first {
                l.ResourceBarrier(&[buffer.wait()]);
            }
            match (&groups, &signatures) {
                (Groups::Clamped(scratch, at), Some((dispatch, _))) => l.ExecuteIndirect(dispatch, 1, *scratch, *at, None::<&ID3D12Resource>, 0),
                (Groups::Known(x), _) => l.Dispatch(*x, 1, 1),
                _ => {}
            }
            // (what the groups stored, before the draw reads it)
            l.ResourceBarrier(&[buffer.wait()]);
        }
        #[cfg(feature = "diagnostics")]
        list.pass_end();
        // What the mesh program itself stores to buffers (if anything) may be arguments.
        if f.expand.stages.iter().any(|stage| stage.translated().stores) {
            self.uav_clean = false;
            self.quiet_since_wait = false;
            self.dispatched(&f.expand);
        }
        // The draw: the title's targets and state, its pixel stage's bindings, the buffer.
        if !self.prepare_for(list, false, true) {
            return false;
        }
        if !self.same_root(false, f.draw_out, GivenRoot::View(2, out)) {
            // SAFETY: an open list with the draw's root signature.
            unsafe { l.SetGraphicsRootUnorderedAccessView(f.draw_out, out) };
        }
        #[cfg(feature = "diagnostics")]
        {
            list.note_op(|| self.op_text("mesh fallback: the draw".to_owned(), false));
            if signatures.is_some() {
                list.ran_indirect(p.pso.as_raw() as usize, &p.name, DRAW, 1, &self.user);
            }
        }
        self.mesh_scissor(list, true);
        #[cfg(feature = "diagnostics")]
        list.pass_begin(timed, || crate::pipeline::label(self.pipeline as This));
        // SAFETY: as above. Triangle lists, whatever the title's last topology was (a mesh
        // pipeline has none); the title's is set again after.
        unsafe {
            l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            match (&groups, &signatures) {
                (Groups::Clamped(scratch, at), Some((_, draw))) => {
                    l.ExecuteIndirect(draw, 1, *scratch, *at + u64::from(batch::MESH_DRAW_AT), None::<&ID3D12Resource>, 0)
                }
                (Groups::Known(x), _) => l.DrawInstanced(f.vertices, *x, 0, 0),
                _ => {}
            }
            if self.topology_set {
                let host = match self.topology {
                    super::RECTANGLES | TRIANGLE_FAN | super::LINE_LOOP | super::QUADS | super::QUAD_STRIP => 4,
                    t => t,
                };
                l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32));
            }
        }
        #[cfg(feature = "diagnostics")]
        list.pass_end();
        self.mesh_scissor(list, false);
        self.drew(Some(p));
        DRAWN.fetch_add(1, Ordering::Relaxed);
        true
    }
}
