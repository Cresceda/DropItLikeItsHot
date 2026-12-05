//! (From jaxe's THIN_DIRECT, eikkapine/jaxe AMD branch, as jaxe++ by
//! eikkapine & zuhagames switched it on; GPL-3.0; rewritten.) A piece of a
//! stream translated holding its list's draw state (`DILIH_THIN_DIRECT=1`).
//!
//! Why: the per-call way ([`super::translate`]) goes through a list method
//! per call, and each takes the list's state lock, reads the host list, and
//! for `OMSetRenderTargets` makes a vector. Most calls of a stream are state
//! calls and draws in long runs: here a run is translated under one hold of
//! the lock, with the state's methods called directly. Everything else (our
//! work at a place in the list, resets, closes, barriers, clears, copies,
//! waits, which take the lock themselves, cut the list or run our own code)
//! lets go of it first and goes the per-call way, one call at a time.

use super::*;
use crate::draw::State;
use crate::host::HostList;
use std::sync::MutexGuard;

/// Whether pieces are translated so (`DILIH_THIN_DIRECT`; on by default since AO236, 2026-12-04: live 4-way, arm B
/// against A: median frame 45.2 -> 39.8 ms, frames over 50 ms 196 -> 152, busy 39.2 -> 35.6 ms, preparing
/// 32.6 -> 29.6 ms; picture clean. `=0` off).
///
/// Live (`crate::live`): read once per piece, by the thread that translates
/// it. A piece is translated whole one way or the other; both make the same
/// calls on the list in the same order, so a recording half under each
/// value is the same recording. (Off with `DILIH_LIST_CALLS=1`: that meter
/// times the per-call way.)
pub(crate) fn on() -> bool {
    static ON: crate::live::Switch = crate::live::Switch::new("DILIH_THIN_DIRECT", crate::live::unless_zero);
    #[cfg(feature = "diagnostics")]
    if crate::copystep::list_meter() {
        return false;
    }
    let on = ON.on();
    if on {
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| tracing::info!("list calls are translated in runs holding the list's draw state (DILIH_THIN_DIRECT=1)"));
    }
    on
}

/// Since the last line: pieces translated so, runs (holds of the lock), and
/// calls in runs.
static STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The calls made on the draw state held over a run (an op is below 64).
const KEPT: u64 = {
    let ops = [
        Plain::TOPOLOGY as u64,
        Plain::STENCIL_REF as u64,
        Plain::DEPTH_BOUNDS as u64,
        Plain::SAMPLE_MASK as u64,
        Plain::COMPUTE_TABLE as u64,
        Plain::GRAPHICS_TABLE as u64,
        Plain::COMPUTE_CONSTANT as u64,
        Plain::GRAPHICS_CONSTANT as u64,
        Plain::COMPUTE_VIEW as u64,
        Plain::GRAPHICS_VIEW as u64,
        Plain::SET_PIPELINE as u64,
        Plain::DRAW as u64,
        Plain::DRAW_INDEXED as u64,
        Plain::DISPATCH as u64,
        Plain::DISPATCH_X as u64,
        VIEWPORTS,
        SCISSORS,
        BLEND_FACTOR,
        HEAPS,
        COMPUTE_CONSTANTS,
        GRAPHICS_CONSTANTS,
        INDEX_BUFFER,
        VERTEX_BUFFERS,
        TARGETS,
    ];
    let (mut bits, mut i) = (0u64, 0);
    while i < ops.len() {
        assert!(ops[i] < 64);
        bits |= 1 << ops[i];
        i += 1;
    }
    bits
};

fn kept(op: u64) -> bool {
    op < 64 && KEPT >> op & 1 != 0
}

/// What a piece's translation did: calls, whether the last closed the list,
/// runs, and calls in runs.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Done {
    pub(super) calls: u64,
    pub(super) closed: bool,
    pub(super) runs: u64,
    pub(super) in_runs: u64,
}

/// [`super::translate`], the state held over runs of state calls and draws.
pub(super) fn translate(list: This, stream: &[u64], left: impl Fn() -> bool) -> (u64, bool) {
    let done = pieces(list, stream, left);
    crate::draw::tell_inline_constants();
    STATS[0].fetch_add(1, Relaxed);
    STATS[1].fetch_add(done.runs, Relaxed);
    STATS[2].fetch_add(done.in_runs, Relaxed);
    (done.calls, done.closed)
}

pub(super) fn pieces(list: This, stream: &[u64], left: impl Fn() -> bool) -> Done {
    // SAFETY: a list of ours, translated by this thread alone.
    let state = unsafe { &(*list.cast::<List>()).state };
    let mut held: Option<(Option<&HostList>, MutexGuard<'_, State>)> = None;
    let mut done = Done::default();
    let (mut i, mut skip) = (0, left());
    while i < stream.len() {
        let from = i;
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..i + 1 + len];
        i += 1 + len;
        done.calls += 1;
        if done.calls % 64 == 0 {
            skip = left();
        }
        if !skip && kept(op) {
            let (host, s) = held.get_or_insert_with(|| {
                done.runs += 1;
                // (The host list is read again at each hold: a cut, a reset,
                // which let go of it first, replace it.)
                (super::super::host_list(list), state.lock().unwrap_or_else(|e| e.into_inner()))
            });
            done.in_runs += 1;
            run(op, w, *host, s);
            continue;
        }
        // Let go before anything else: our work at a place in the list
        // (`EXTERNAL`, `super::super::run_external`), resets, closes, waits
        // (which cut the list), barriers, copies take the lock themselves or
        // run our code; a held lock would deadlock them. (Uploads only keep
        // a block: the hold goes on.)
        if op != UPLOAD {
            held = None;
        }
        let (_, closed) = super::translate(list, &stream[from..i], || skip);
        done.closed |= closed;
    }
    done
}

/// `count` things at word `from` of `w`.
fn items<T>(w: &[u64], from: usize, count: usize) -> &[T] {
    let p: *const T = at(w, from, count);
    if p.is_null() {
        return &[];
    }
    // SAFETY: the stream holds the `count` things written at the call.
    unsafe { std::slice::from_raw_parts(p, count) }
}

/// One state call or draw, as the per-call way makes it (`super::super::state`):
/// nothing on the state without a host list.
fn run(op: u64, w: &[u64], host: Option<&HostList>, s: &mut State) {
    let arg = |k: usize| w.get(k).copied().unwrap_or(0);
    let n = arg(0) as usize;
    const DRAW: u64 = Plain::DRAW as u64;
    const DRAW_INDEXED: u64 = Plain::DRAW_INDEXED as u64;
    const DISPATCH: u64 = Plain::DISPATCH as u64;
    const DISPATCH_X: u64 = Plain::DISPATCH_X as u64;
    const SET_PIPELINE: u64 = Plain::SET_PIPELINE as u64;
    match op {
        DRAW | DRAW_INDEXED => super::super::count_draw(),
        DISPATCH | DISPATCH_X => super::super::count_dispatch(),
        SET_PIPELINE => crate::pipeline::bound(arg(0) as This),
        _ => {}
    }
    let Some(host) = host else { return };
    match op {
        DRAW => s.draw(host, arg(0) as u32, arg(1) as u32, arg(2) as u32, arg(3) as u32),
        DRAW_INDEXED => s.draw_indexed(host, arg(0) as u32, arg(1) as u32, arg(2) as u32, Word::unword(arg(3)), arg(4) as u32),
        DISPATCH => s.dispatch(host, arg(0) as u32, arg(1) as u32, arg(2) as u32, 0),
        DISPATCH_X => s.dispatch(host, arg(0) as u32, arg(1) as u32, arg(2) as u32, arg(3) as u32),
        SET_PIPELINE => s.set_pipeline(arg(0) as This),
        o if o == Plain::TOPOLOGY as u64 => s.set_topology(host, arg(0) as u32),
        o if o == Plain::STENCIL_REF as u64 => s.set_stencil_ref(host, arg(0) as u32),
        o if o == Plain::DEPTH_BOUNDS as u64 => s.set_depth_bounds(host, Word::unword(arg(0)), Word::unword(arg(1))),
        o if o == Plain::SAMPLE_MASK as u64 => s.set_sample_mask(arg(0)),
        o if o == Plain::COMPUTE_TABLE as u64 => s.set_table(true, arg(0) as u32, arg(1)),
        o if o == Plain::GRAPHICS_TABLE as u64 => s.set_table(false, arg(0) as u32, arg(1)),
        o if o == Plain::COMPUTE_CONSTANT as u64 => s.set_constants(true, arg(0) as u32, &[arg(1) as u32], arg(2) as u32),
        o if o == Plain::GRAPHICS_CONSTANT as u64 => s.set_constants(false, arg(0) as u32, &[arg(1) as u32], arg(2) as u32),
        o if o == Plain::COMPUTE_VIEW as u64 => s.set_view(true, arg(0) as u32, arg(1)),
        o if o == Plain::GRAPHICS_VIEW as u64 => s.set_view(false, arg(0) as u32, arg(1)),
        VIEWPORTS => s.set_viewports(host, items(w, 1, n)),
        SCISSORS => s.set_scissors(host, items(w, 1, n)),
        // SAFETY: four floats in the stream, or null.
        BLEND_FACTOR => s.set_blend_factor(host, unsafe { at::<[f32; 4]>(w, 1, n).as_ref() }),
        HEAPS => s.set_heaps(items(w, 1, n)),
        COMPUTE_CONSTANTS | GRAPHICS_CONSTANTS => {
            s.set_constants(op == COMPUTE_CONSTANTS, arg(0) as u32, items(w, 2, arg(1) as usize), (arg(0) >> 32) as u32)
        }
        // SAFETY: a view in the stream, or null.
        INDEX_BUFFER => s.set_index_buffer(unsafe { at::<IndexView>(w, 1, n).as_ref() }),
        VERTEX_BUFFERS => {
            let (start, count) = (arg(0) as u32, (arg(0) >> 32) as u32);
            if arg(1) == 0 {
                s.clear_vertex_buffers(start, count);
            } else {
                // (`at_or`: an empty array of views is not null.)
                let views: *const VertexView = at_or(w, 2);
                // SAFETY: the stream holds the `count` views written at the call.
                s.set_vertex_buffers(start, unsafe { std::slice::from_raw_parts(views, count as usize) });
            }
        }
        TARGETS => {
            // (No vector a call: the records' places in the stream stand for the handles.)
            let count = n.min(8);
            let mut handles = [0u64; 8];
            let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
            for (k, h) in handles.iter_mut().enumerate().take(count) {
                if arg(1) >> k & 1 != 0 {
                    *h = place(k);
                }
            }
            let depth = if arg(2) != 0 { place(count) } else { 0 };
            s.set_targets(host, &handles[..count], depth);
        }
        _ => {}
    }
}

/// For the frame-rate line.
pub(super) fn line(frames: f64) {
    let [pieces, runs, in_runs] = [0, 1, 2].map(|i| STATS[i].swap(0, Relaxed) as f64);
    let (inline, spilled) = crate::draw::inline_constants();
    if !on() && pieces == 0.0 {
        return;
    }
    tracing::info!(
        "list calls translated in runs holding the draw state, per frame (DILIH_THIN_DIRECT=1): {:.0} runs, {:.1} calls a run, \
         {:.0} pieces; root constants kept inline {:.0}, grown past 8 words {:.0}",
        runs / frames,
        in_runs / runs.max(1.0),
        pieces / frames,
        inline as f64 / frames,
        spilled as f64 / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Our work at a place in a list ends the run before it (the state is let
    /// go of), and a new run begins after it; nothing is held at the end.
    #[test]
    fn a_run_with_an_external_op_lets_go_of_the_state() {
        let list: This = Box::into_raw(super::super::super::boxed(0, std::ptr::null(), false)).cast_const().cast();
        let ran = Arc::new(AtomicBool::new(false));
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(Plain::GRAPHICS_TABLE as u64, &[0, 0x100]);
        f.put(Plain::GRAPHICS_TABLE as u64, &[1, 0x200]);
        let work: super::super::super::External = {
            let ran = ran.clone();
            Box::new(move |_| {
                ran.store(true, Relaxed);
                false
            })
        };
        f.put(EXTERNAL, &[Box::into_raw(Box::new(work)) as u64]);
        f.put(Plain::COMPUTE_VIEW as u64, &[0, 0x300]);
        f.put(Plain::GRAPHICS_TABLE as u64, &[0, 0x400]);
        let stream = std::mem::take(&mut f.words);
        let done = pieces(list, &stream, || false);
        assert_eq!(done, Done { calls: 5, closed: false, runs: 2, in_runs: 4 });
        // SAFETY: made above.
        let l = unsafe { &*list.cast::<List>() };
        assert!(l.state.try_lock().is_ok(), "the state is let go of at the end");
        // With a host list the work ran, taking the state lock itself (held, it
        // would have deadlocked); without one it is dropped unrun.
        assert_eq!(ran.load(Relaxed), super::super::super::host_list(list).is_some());
        // Every call that is not a state call or a draw lets go of it first.
        for op in [EXTERNAL, RESET, CLOSE, BARRIER, BARRIER_GROUPS, CLEAR_RTV, CLEAR_DSV, COPY_TEXTURE, UPLOAD] {
            assert!(!kept(op), "op {op}");
        }
        for op in [Plain::WAIT_VALUE, Plain::WAIT_VALUE64, Plain::SYNC, Plain::EXECUTE_INDIRECT, Plain::COPY_MEMORY, Plain::WRITE32, Plain::DISPATCH_MESH] {
            assert!(!kept(op as u64));
        }
        assert!(kept(Plain::DRAW_INDEXED as u64) && kept(TARGETS) && !kept(64) && !kept(u64::MAX));
        // SAFETY: made above; nothing else has it.
        drop(unsafe { Box::from_raw(list.cast_mut().cast::<List>()) });
    }
}
