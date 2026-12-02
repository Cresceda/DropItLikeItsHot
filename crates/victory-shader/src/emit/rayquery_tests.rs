//! (`VICTORY_RT_INJECT`, ported from Prometheus 0.6-exp1's `rayquery_tests.rs`, GPL-3.0) The
//! rewrite of the title's 64-bit walk loops (`lower/rayquery.rs`): synthetic walks in the title's
//! forms ([`crate::hwrt::tests::walk_program`]) translate with the switch on to DXIL that drives
//! the walk with an inline ray query over the splices' top levels A and B and passes the validator
//! (`dxil.dll`, when present); without the switch, or for shapes the recognition refuses, the walk
//! stays the emulated one.

use super::lower::rayquery::{EMITTED, take_took};
use super::{lower, validator};
use crate::hwrt::tests::{Form, walk_program};
use crate::{io, ir, resource, structure};

/// Runs `f` with [`super::hwrt`] as `on` and [`super::hwrt_skip`] as `skip` on this thread.
fn with_hwrt<T>(on: bool, skip: bool, f: impl FnOnce() -> T) -> T {
    let before = super::HWRT_FOR_TESTS.with(|c| c.replace(Some(on)));
    let skip_before = super::HWRT_SKIP_FOR_TESTS.with(|c| c.replace(Some(skip)));
    let out = f();
    super::HWRT_FOR_TESTS.with(|c| c.set(before));
    super::HWRT_SKIP_FOR_TESTS.with(|c| c.set(skip_before));
    out
}

/// The form lowered: whether the rewrite took it, the root views it binds, and the ray-query
/// calls it emitted (`TraceRayInline`, `Proceed`, `CommitNonOpaqueTriangleHit`, same-instance
/// checks, -). Validated when the validator is there.
fn lowered(form: Form, on: bool, skip: bool) -> (bool, Vec<u8>, [u32; 5]) {
    let native = walk_program(form);
    with_hwrt(on, skip, || {
        EMITTED.with(|e| e.set([0; 5]));
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
        let io = io::raise(&p, &native).expect("io::raise");
        let l = lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .unwrap_or_else(|e| panic!("{form:?}: {e}"));
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = l.dxil.clone();
            v.validate(&mut copy)
                .unwrap_or_else(|e| panic!("{form:?} (inject {on}, skip {skip}): DXIL validation failed: {e}"));
        }
        (take_took(), l.root_srvs.clone(), EMITTED.with(|e| e.get()))
    })
}

#[test]
fn the_walk_forms_are_driven_by_a_ray_query_over_the_splices_top_levels() {
    use crate::emit::{SLOT_DXR_MAP, SLOT_DXR_MAP_B, SLOT_DXR_NODES, SLOT_DXR_TLAS, SLOT_DXR_TLAS_B};
    for form in [Form::Title, Form::Direct, Form::Fixed] {
        let (took, srvs, [traces, proceeds, commits, checks, leaves]) = lowered(form, true, false);
        assert!(took, "{form:?}");
        // The splices' bindings, which the host binds for any program that names them.
        for slot in [SLOT_DXR_TLAS, SLOT_DXR_TLAS_B, SLOT_DXR_MAP, SLOT_DXR_MAP_B, SLOT_DXR_NODES] {
            assert!(srvs.contains(&slot), "{form:?}: slot {slot} in {srvs:?}");
        }
        // One trace a top level (A, B), the first Proceed on entry, the next at the way out; a
        // commit where the title narrows its extent; no table reads (Prometheus's v3 leaves).
        assert_eq!((traces, proceeds, checks, leaves), (2, 2, 0, 0), "{form:?}");
        assert_eq!(commits, u32::from(form != Form::Fixed), "{form:?}");
    }
}

#[test]
fn the_skip_asks_the_next_candidate_s_instance() {
    for form in [Form::Title, Form::Direct, Form::Fixed] {
        let (took, _, [_, _, _, checks, _]) = lowered(form, true, true);
        assert!(took, "{form:?}");
        assert_eq!(checks, 1, "{form:?}");
    }
}

#[test]
fn without_the_switch_or_the_shape_the_walk_is_emulated() {
    for form in [Form::Title, Form::Direct, Form::Fixed, Form::Twice, Form::Unshifted] {
        let (took, _, emitted) = lowered(form, false, true);
        assert_eq!((took, emitted), (false, [0; 5]), "{form:?}");
    }
    for form in [Form::Twice, Form::Unshifted] {
        let (took, _, emitted) = lowered(form, true, true);
        assert_eq!((took, emitted), (false, [0; 5]), "{form:?}");
    }
}
