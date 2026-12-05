//! (`DILIH_HW_RT_POSITION_FETCH=1`, dev only, off by default) A lifted query's hit triangle
//! read straight from the bottom level: `RayQuery::CommittedTriangleObjectPositions` /
//! `CandidateTriangleObjectPositions` (HLSL proposal 0041, shader model 6.10 preview), in place
//! of `DILIH_HW_RT_REAL_VERTS`' vertex store and instance records. A program that reads one is
//! emitted as shader model 6.10 / DXIL 1.10; every other program stays 6.6.
//!
//! The host (`dilih-gpu` `hwrt/posfetch.rs`) loads the preview runtime, turns the experimental
//! features on and builds every bottom level with `ALLOW_DATA_ACCESS`; where the card or the
//! runtime cannot, it says so ([`set_host_position_fetch`]) and translations go on as without the
//! switch (the stand-in, or the store with `DILIH_HW_RT_REAL_VERTS=1`).

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use super::super::{Lower, V, pred};
use crate::emit::bitcode::Attr;
use crate::emit::shader::{Shader, rq_op};

/// What the host found ([`set_host_position_fetch`]); true until it has said.
static HOST_OK: AtomicBool = AtomicBool::new(true);

#[cfg(test)]
thread_local! {
    /// A test's choice for [`hw_rt_position_fetch`], for its thread only.
    pub(crate) static TEST_POSITION_FETCH: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `DILIH_HW_RT_POSITION_FETCH=1` as set, whatever the host can do.
pub fn hw_rt_position_fetch_asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_HW_RT_POSITION_FETCH").is_some_and(|v| v == "1"))
}

/// Whether lifted hits read their triangle's positions from the bottom level: asked
/// ([`hw_rt_position_fetch_asked`]) and the host has not said it cannot. Part of the
/// translation: the shader cache keys on it.
pub fn hw_rt_position_fetch() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_POSITION_FETCH.get() {
        return on;
    }
    hw_rt_position_fetch_asked() && HOST_OK.load(Relaxed)
}

/// The host's word on [`hw_rt_position_fetch`], before anything is translated: false when
/// the preview runtime, the experimental features or shader model 6.10 are missing.
pub fn set_host_position_fetch(ok: bool) {
    HOST_OK.store(ok, Relaxed);
}

/// The operations (DXIL's experimental range) as DXC 1.10.2605.37-preview emits them.
const CANDIDATE: (u32, &str) = (0x8000_0008, "rayQuery_CandidateTriangleObjectPosition.f32");
const COMMITTED: (u32, &str) = (0x8000_0009, "rayQuery_CommittedTriangleObjectPosition.f32");

/// The hit triangle of ray query `rq` as `<9 x float>`: vertex 0's x, y, z, then 1's and 2's,
/// in object space with any geometry transform of the build applied (as the vertex store keeps
/// them), in the order the bottom level was built from. Makes the program 6.10.
pub(crate) fn triangle_positions(s: &mut Shader, block: usize, rq: V, candidate: bool) -> V {
    let (op, name) = if candidate { CANDIDATE } else { COMMITTED };
    let v9 = s.m.vector(9, s.t.f32);
    s.sm610 = true;
    s.op(block, name, Attr::ReadOnly, v9, op, &[rq])
}

impl Lower<'_> {
    /// Vertex `idx` of the hit triangle from the bottom level ([`triangle_positions`]), or
    /// `stand_in` where the read is not defined: a committed hit that is not a triangle
    /// (status 1), a candidate that is not a non-opaque triangle (type 0). Straight-line.
    pub(in super::super) fn fetched_tri_vertex(&mut self, rq: V, candidate: bool, idx: u8, stand_in: [V; 3]) -> [V; 3] {
        let c = self.cur;
        let (state, want) = if candidate { (rq_op::CANDIDATE_TYPE, 0) } else { (rq_op::COMMITTED_STATUS, 1) };
        let got = self.s.ray_query_state_i32(c, rq, state);
        let want = self.s.m.i32(want);
        let ok = self.s.m.cmp(c, pred::EQ, got, want);
        let p = triangle_positions(&mut self.s, c, rq, candidate);
        let first = 3 * u32::from(idx.min(2));
        [0, 1, 2].map(|k| {
            let f = self.s.m.extract(c, p, first + k);
            let i = self.as_int(f);
            self.s.m.select(c, ok, i, stand_in[k as usize])
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::Term;

    /// The switch: off unless asked; the host's "cannot" turns it off; a test's choice wins.
    #[test]
    fn the_switch_needs_the_ask_and_the_host() {
        assert_eq!(hw_rt_position_fetch(), hw_rt_position_fetch_asked());
        TEST_POSITION_FETCH.set(Some(true));
        assert!(hw_rt_position_fetch());
        TEST_POSITION_FETCH.set(None);
        set_host_position_fetch(false);
        assert!(!hw_rt_position_fetch(), "the host's fallback");
        set_host_position_fetch(true);
    }

    /// A compute program that traces one ray and stores its committed triangle's vertex 1:
    /// shader model 6.10, DXIL 1.10, a `<9 x float>` read; plain programs stay 6.6.
    fn program(fetch: bool) -> Vec<u8> {
        let mut s = Shader::new(false);
        s.threads = Some([1, 1, 1]);
        let b = s.entry;
        let rq = s.allocate_ray_query(b, 0);
        let tlas = s.root_tlas_handle(crate::emit::SLOT_HW_TLAS_FIRST);
        let (zero, one, far) = (s.m.f32(0), s.m.f32(1.0f32.to_bits()), s.m.f32(1e9f32.to_bits()));
        let (flags, mask) = (s.m.i32(0), s.m.i32(0xff));
        s.ray_query_trace_inline(b, rq, tlas, flags, mask, [zero; 3], zero, [zero, zero, one], far);
        s.ray_query_proceed(b, rq);
        let y = if fetch {
            let p = triangle_positions(&mut s, b, rq, false);
            s.m.extract(b, p, 4)
        } else {
            zero
        };
        let out = s.root_uav_handle(0);
        let (at, iu) = (s.m.i32(0), s.m.undef(s.t.i32));
        let (fu, k1, k4) = (s.m.undef(s.t.f32), s.m.i8(1), s.m.i32(4));
        s.op(b, "rawBufferStore.f32", Attr::NoUnwind, s.t.void, 140, &[out, at, iu, y, fu, fu, fu, k1, k4]);
        s.m.terminate(b, Term::Ret);
        s.finish()
    }

    fn dxil_header(container: &[u8]) -> (u32, u32) {
        let c = crate::dxbc::Container::parse(container).unwrap();
        let d = c.part(crate::dxbc::FourCC(*b"DXIL")).unwrap().data;
        (u32::from_le_bytes(d[0..4].try_into().unwrap()), u32::from_le_bytes(d[12..16].try_into().unwrap()))
    }

    #[test]
    fn a_positions_read_makes_the_program_6_10() {
        assert_eq!(dxil_header(&program(false)), (5 << 16 | 0x66, 0x106));
        assert_eq!(dxil_header(&program(true)), (5 << 16 | 0x6a, 0x10a));
    }

    /// The preview validator (`dxv.exe` of `Microsoft.Direct3D.DXC` 1.10.2605.37-preview, in
    /// `DILIH_SM610_DXC` or `%LOCALAPPDATA%\dilih\sm610-preview\dxc\build\native\bin\x64`) takes
    /// the 6.10 program; skipped where it is not.
    #[test]
    fn the_preview_validator_takes_the_6_10_program() {
        let Some(dir) = std::env::var_os("DILIH_SM610_DXC").map(std::path::PathBuf::from).or_else(|| {
            std::env::var_os("LOCALAPPDATA").map(|l| std::path::Path::new(&l).join(r"dilih\sm610-preview\dxc\build\native\bin\x64"))
        }) else {
            return;
        };
        let dxv = dir.join("dxv.exe");
        if !dxv.exists() {
            eprintln!("no preview dxv.exe at {}; skipped", dxv.display());
            return;
        }
        let file = std::env::temp_dir().join(format!("dilih-posfetch-{}.dxil", std::process::id()));
        std::fs::write(&file, program(true)).unwrap();
        let out = std::process::Command::new(&dxv).arg(&file).output().unwrap();
        let _ = std::fs::remove_file(&file);
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "{text}");
    }
}
