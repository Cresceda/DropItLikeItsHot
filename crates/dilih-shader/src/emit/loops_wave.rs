//! `DILIH_LOOPS_WAVE` (off by default; part of the translation: the shader cache keys on every
//! `DILIH_*` name in this crate). Ported from foxhound 454ffea (`VICTORY_LOOPS_WAVE`, as OP-lite
//! carries it; readmet3xt-lab/foxhound, GPL-3.0). A child module of the lowering so it shares
//! the emitter's state.
//!
//! The lowering turns the console's wave loops into loops each lane leaves on its own, and
//! takes the code behind a loop as code the whole wave runs together. On NVIDIA the lanes that
//! left a loop early run on as a wave of their own, so a ballot, a first-lane read or an
//! exchange behind the loop sees a part of the wave (foxhound: `water_shading:
//! CS_TransmissionVolumetrics_GenerateTiles`, whose tiles with local lights never counted
//! themselves in: dark rectangles on the water beside lit objects; ours rewrites that one
//! program, `water_tile_append`). With the switch, a program that comes out depending on the
//! host's waves is translated once more with the per-lane branches that close or leave its
//! loops taken by each host wave together (`waveAnyTrue` / `waveAllTrue` of the host wave:
//! [`crate::structure::structure_wide_host`]); that translation is given if it needs no wider
//! waves than the first (`emit::emit_program`).
//! - unset or `0`: none, as before;
//! - `1`: console wave64 compute programs on a host of 32-lane waves;
//! - `2`: every compute program.
//!
//! The paired form takes every per-lane branch wave-wide already: it is not changed. Programs
//! `DILIH_UNFOLD` names are left out (`emit::emit_program`), so they keep going to it.

use std::collections::HashSet;

use super::{Attr, Bool, Exit, HwStage, LaneExit, Lower, NativeProgram, Program, Structured, V, Why, flags};
use crate::structure::Atom;

/// Programs translated with their loop branches taken by each host wave, since the start.
pub static LOOPS_WAVE_TAKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    /// A test's choice for [`on`]'s mode, for its thread only.
    pub(crate) static TEST_MODE: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
}

thread_local! {
    /// `emit`'s second try of a program the loop branches made untranslatable: off.
    static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn mode() -> u8 {
    #[cfg(test)]
    if let Some(m) = TEST_MODE.get() {
        return m;
    }
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("DILIH_LOOPS_WAVE").ok().as_deref().map(str::trim) {
        Some("1") => 1,
        Some("2") => 2,
        _ => 0,
    })
}

/// Whether `native`'s loop branches are taken by each host wave together.
pub(in crate::emit) fn on(native: &NativeProgram) -> bool {
    if native.stage != HwStage::Cs || OFF.get() {
        return false;
    }
    match mode() {
        1 => native.wave64 && super::host_max_wave() == 32,
        2 => true,
        _ => false,
    }
}

/// `f` with [`on`] false on this thread (`emit`'s retry, foxhound's #539/#570: the underwater
/// picture's program no longer translated with the loop branches).
pub(in crate::emit) fn without<R>(f: impl FnOnce() -> R) -> R {
    let before = OFF.replace(true);
    let r = f();
    OFF.set(before);
    r
}

/// The per-lane branches (by block) that close a loop or leave one, whose wave-wide meaning is
/// known ([`Structured::wave_any`]): the ones a host wave takes together so that its lanes stay
/// one wave behind the loop. Not the branches the wave takes together already, nor those on
/// scalar conditions.
pub(in crate::emit) fn loop_branches(p: &Program, st: &Structured) -> HashSet<usize> {
    let n = p.blocks.len();
    let mut rpo = vec![usize::MAX; n];
    for (i, b) in crate::ir::reverse_postorder(&p.blocks).into_iter().enumerate() {
        rpo[b] = i;
    }
    let succ = |b: usize| -> Vec<usize> {
        match p.blocks[b].exit {
            Exit::Jump(t) => vec![t],
            Exit::Branch { taken, not_taken } => vec![taken, not_taken],
            _ => Vec::new(),
        }
    };
    let mut out = HashSet::new();
    for latch in (0..n).filter(|&b| rpo[b] != usize::MAX) {
        for head in succ(latch).into_iter().filter(|&h| rpo[h] <= rpo[latch]) {
            // the loop's blocks: the head, and what reaches the latch without passing it
            let mut body = vec![false; n];
            body[head] = true;
            let mut stack = vec![latch];
            while let Some(b) = stack.pop() {
                if body[b] {
                    continue;
                }
                body[b] = true;
                stack.extend(p.blocks[b].preds.iter().copied().filter(|&q| rpo[q] != usize::MAX));
            }
            for b in (0..n).filter(|&b| body[b]) {
                let LaneExit::Branch { when, taken, not_taken } = st.exits[b] else { continue };
                let leaves = !body[taken] || !body[not_taken] || b == latch;
                let per_lane =
                    !st.wide.contains(&b) && !st.bools.support(when).iter().all(|a| matches!(a, Atom::Uniform(_)));
                if leaves && per_lane && st.wave_any.get(b).copied().flatten().is_some() {
                    out.insert(b);
                }
            }
        }
    }
    out
}

impl Lower<'_> {
    /// A loop's branch each host wave takes for itself ([`Structured::host_wide`]): the host
    /// wave's own answer. Its lanes then leave the loop together and are one wave behind it. A
    /// host wave whose lanes are all done goes on while the other half of its console wave
    /// still loops: the console would run the loop's code with those lanes off, which changes
    /// nothing of theirs.
    pub(super) fn host_wave_branch(&mut self, when: Bool, any: bool) -> Result<V, Why> {
        let c = self.cur;
        let mine = self.boolean(when, c)?;
        let i1t = self.s.t.i1;
        self.s.flags |= flags::WAVE_OPS;
        let (name, code) = if any { ("waveAnyTrue", 113) } else { ("waveAllTrue", 114) };
        Ok(self.s.op(c, name, Attr::NoUnwind, i1t, code, &[mine]))
    }
}

/// Puts back what [`super::take_needs`] took, for a translation not given.
pub(in crate::emit) fn set_needs(needs: Vec<usize>) {
    super::NEEDS.set(needs);
}
