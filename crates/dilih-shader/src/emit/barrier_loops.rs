//! Group barriers inside loops that the two host waves of a console wave leave at different
//! rounds (`DILIH_BARRIER_LOOPS`, task #92).
//!
//! A console wave64 compute program on a host of 32-lane waves runs each console wave as two
//! host waves, each with its own control flow. A loop whose exit each lane decides for itself
//! goes round on the console while any of the wave's 64 lanes is left in it. On the host each
//! half goes round only while one of its own 32 lanes is left, so where the loop holds a group
//! barrier (the title's `s_barrier`, or one the translation adds to order LDS between the
//! halves or to exchange them), a half whose lanes all leave sooner runs fewer of them, and its
//! next barriers meet the other waves' barriers of earlier rounds. The group then reads what
//! was not yet written (the title's `CS_SortRayTiles` added up its histogram too soon and wrote
//! two tiles to one place, #92).
//!
//! The rule ([`find`]), checked on every form a program lowers in whose host waves each carry
//! half a console wave (`super::emit_program`): a block where the lowering made a group barrier
//! that waits lies in a natural loop that has an exit or a back edge a lane may take on its
//! own (a condition over more than scalar values, or a test of a lane mask), or a second way
//! in. (A block that ends the program cannot reach the loop's latch, so a way out to one is an
//! exit like any other.) Such a form is refused, and so is every other form of the program
//! but the exact ones, in which one host wave carries a whole console wave and goes round as
//! the console's does: the paired form, else the folded one (`super::emit_any`). A program
//! neither takes keeps the form it had before, and is counted as such.
//!
//! The rule is Tidewalk's (`safe_single_wave_widen` in tidewalk-shader, GPL-3.0-or-later),
//! there for widened single-wave programs; here for every barrier the lowering makes, and
//! rewritten.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::ir;
use crate::structure::{Atom, LaneExit, Structured};

/// Why a program has the fault's form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// A loop around a barrier that a lane leaves, or goes round again in, on its own.
    LaneExit,
    /// A loop around a barrier entered other than at its head.
    SecondWayIn,
}

impl Why {
    const ALL: [Why; 2] = [Why::LaneExit, Why::SecondWayIn];

    pub fn text(self) -> &'static str {
        match self {
            Why::LaneExit => "a barrier in a loop whose lanes leave at different rounds",
            Why::SecondWayIn => "a barrier in a loop with a second way in",
        }
    }
}

/// The form a program of the fault's form was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// The paired form (one host wave a console wave, two lanes a thread).
    Paired,
    /// The folded form (`DILIH_EXACT64`'s).
    Folded,
    /// Neither took it: the form it had before.
    Kept,
}

impl Form {
    const ALL: [Form; 3] = [Form::Paired, Form::Folded, Form::Kept];

    pub fn text(self) -> &'static str {
        match self {
            Form::Paired => "paired form",
            Form::Folded => "folded form",
            Form::Kept => "no exact form took it, kept as before",
        }
    }
}

/// What [`find`] found: why, the barrier's block, the loop's head, and the block that decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Found {
    pub why: Why,
    pub barrier: usize,
    pub header: usize,
    pub at: usize,
}

/// A program routed, as [`take_route`] gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    pub why: Why,
    pub form: Form,
}

/// The first loop around a group barrier in `p` that the halves of a console wave may leave
/// at different rounds ([`Why`]), if any. `met` are the IR blocks whose lowering made a group
/// barrier that waits (the title's `s_barrier` or one the translation adds); `st` is the lanes'
/// view of `p` that lowering used. A branch `st` has the whole wave take
/// ([`Structured::wide`]) is the wave's, as one on scalar values is; with `local` (each host
/// wave lowered as a wave of its own) a scalar a lane-mask operation sets is the half's.
pub fn find(p: &ir::Program, st: &Structured, met: &[usize], local: bool) -> Option<Found> {
    let n = p.blocks.len();
    let barriers: Vec<usize> = met.iter().copied().filter(|&b| b < n).collect();
    if barriers.is_empty() {
        return None;
    }
    let order = ir::reverse_postorder(&p.blocks);
    let mut rpo = vec![usize::MAX; n];
    for (i, &b) in order.iter().enumerate() {
        rpo[b] = i;
    }
    let succ = |b: usize| -> Vec<usize> {
        match p.blocks[b].exit {
            ir::Exit::Jump(t) => vec![t],
            ir::Exit::Branch { taken, not_taken } => vec![taken, not_taken],
            ir::Exit::End | ir::Exit::Indirect => Vec::new(),
        }
    };
    let mut pred = vec![Vec::new(); n];
    let mut back = Vec::new();
    for &b in &order {
        for t in succ(b) {
            pred[t].push(b);
            if rpo[t] <= rpo[b] {
                back.push((b, t));
            }
        }
    }
    // the wave's: a jump, or a branch on scalar values only that is not a test of a lane mask
    let the_waves = |b: usize| match st.exits.get(b) {
        Some(LaneExit::Jump(_)) => true,
        Some(&LaneExit::Branch { when, .. }) => {
            st.wide.contains(&b)
                || st.wave_any.get(b).copied().flatten().is_none()
                    && st.bools.support(when).iter().all(|a| match a {
                        Atom::Uniform(v) => !(local && st.scc_some.contains_key(v)),
                        _ => false,
                    })
        }
        _ => false,
    };
    let mut inside = vec![false; n];
    for &(latch, header) in &back {
        // the natural loop: the head and what reaches the latch without passing it
        inside.fill(false);
        inside[header] = true;
        let mut stack = Vec::new();
        if !inside[latch] {
            inside[latch] = true;
            stack.push(latch);
        }
        while let Some(v) = stack.pop() {
            for &u in &pred[v] {
                if !inside[u] {
                    inside[u] = true;
                    stack.push(u);
                }
            }
        }
        let Some(&barrier) = barriers.iter().find(|&&b| inside[b]) else { continue };
        let found = |why, at| Some(Found { why, barrier, header, at });
        for u in (0..n).filter(|&u| inside[u] && rpo[u] != usize::MAX) {
            if u != header && pred[u].iter().any(|&v| !inside[v]) {
                return found(Why::SecondWayIn, u);
            }
            let leaves_or_turns = succ(u).into_iter().any(|t| !inside[t] || rpo[t] <= rpo[u]);
            if leaves_or_turns && !the_waves(u) {
                return found(Why::LaneExit, u);
            }
        }
    }
    None
}

thread_local! {
    /// What the check of a form found in the program being translated on this thread
    /// ([`check`]): from then on every form but the exact ones is refused ([`begin`]).
    static FOUND: Cell<Option<Found>> = const { Cell::new(None) };
    /// The check is skipped ([`unchecked`]).
    static SKIP: Cell<bool> = const { Cell::new(false) };
    /// The form of the last lowering that succeeded ([`lowered`]).
    static LAST_FORM: Cell<Form> = const { Cell::new(Form::Kept) };
}

/// The refusal of a form [`check`] finds the fault in.
pub(super) const REFUSED: &str = "a group barrier in a loop the halves of a console wave may leave at different rounds";

/// Starts the translation of a program: nothing found yet. Gives what an outer translation
/// on this thread had found, for [`end`] (the folded form translates its rewrite inside).
pub(super) fn begin() -> Option<Found> {
    LAST_FORM.set(Form::Kept);
    FOUND.replace(None)
}

/// Ends what [`begin`] started.
pub(super) fn end(outer: Option<Found>) {
    FOUND.set(outer);
}

/// Notes the form of a lowering that succeeded: paired (`Some(true)`), folded (`Some(false)`)
/// or another (`None`).
pub(super) fn lowered(exact: Option<bool>) {
    LAST_FORM.set(match exact {
        Some(true) => Form::Paired,
        Some(false) => Form::Folded,
        None => Form::Kept,
    });
}

/// The form of the last lowering that succeeded on this thread ([`lowered`]).
pub(super) fn last_form() -> Form {
    LAST_FORM.get()
}

/// What the checks found since [`begin`].
pub(super) fn found() -> Option<Found> {
    FOUND.get()
}

/// Runs `f` with the check off (a program no exact form takes keeps the form it had).
pub(super) fn unchecked<R>(f: impl FnOnce() -> R) -> R {
    let was = SKIP.replace(true);
    let r = f();
    SKIP.set(was);
    r
}

/// Whether the check applies to a form lowered with `checked` (a console wave64 compute
/// program on a 32-lane host, in a form whose host waves each carry half a console wave).
pub(super) fn applies(checked: bool) -> bool {
    checked && !SKIP.get() && on()
}

/// The check of a form that lowered (`met`, `local` as [`find`] takes them): `Err` when the
/// fault is found in it, or was found in another form of the program since [`begin`].
pub(super) fn check(p: &ir::Program, st: &Structured, met: &[usize], local: bool) -> Result<(), Found> {
    if let Some(found) = FOUND.get() {
        return Err(found);
    }
    match find(p, st, met, local) {
        Some(found) => {
            FOUND.set(Some(found));
            Err(found)
        }
        None => Ok(()),
    }
}

/// `DILIH_BARRIER_LOOPS`'s value: whether programs of the fault's form are routed. Unset,
/// empty or `exact`: routed; `0` or `off`: not (the forms before #92). Pure, for testing.
fn parse(value: Option<&str>) -> bool {
    !matches!(value.map(str::trim), Some("0" | "off"))
}

/// Whether programs of the fault's form are given an exact form (`DILIH_BARRIER_LOOPS`; on
/// unless `0`). A test can choose for its own thread.
pub fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ON.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse(std::env::var("DILIH_BARRIER_LOOPS").ok().as_deref()))
}

#[cfg(test)]
thread_local! {
    /// A test's choice for [`on`], for its thread only.
    pub(super) static TEST_ON: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Programs routed since the start, by why and form.
static ROUTED: [[AtomicU64; 3]; 2] = [const { [const { AtomicU64::new(0) }; 3] }; 2];

thread_local! {
    /// The route of the program last translated on this thread ([`take_route`]).
    static LAST: Cell<Option<Route>> = const { Cell::new(None) };
}

/// Counts a program routed and leaves its route for [`take_route`].
pub(super) fn note(route: Route) {
    let w = Why::ALL.iter().position(|&w| w == route.why).unwrap_or(0);
    let f = Form::ALL.iter().position(|&f| f == route.form).unwrap_or(0);
    ROUTED[w][f].fetch_add(1, Relaxed);
    LAST.set(Some(route));
    if std::env::var_os("DILIH_WAVE_WHY").is_some() {
        eprintln!("BARRIER-LOOPS {}: {}", route.why.text(), route.form.text());
    }
}

/// Forgets the route left by an earlier program on this thread (at the start of a translation).
pub(super) fn forget() {
    LAST.set(None);
}

/// The route of the program this thread translated last, if it was routed (once).
pub fn take_route() -> Option<Route> {
    LAST.take()
}

/// The totals since the start, in one line; `None` while no program was routed.
pub fn line() -> Option<String> {
    let count = |w: usize, f: usize| ROUTED[w][f].load(Relaxed);
    let all: u64 = (0..2).flat_map(|w| (0..3).map(move |f| (w, f))).map(|(w, f)| count(w, f)).sum();
    if all == 0 {
        return None;
    }
    let by_form: Vec<String> = Form::ALL
        .iter()
        .enumerate()
        .map(|(f, form)| ((0..2).map(|w| count(w, f)).sum::<u64>(), form))
        .filter(|(n, _)| *n > 0)
        .map(|(n, form)| format!("{n} {}", form.text()))
        .collect();
    let by_why: Vec<String> = Why::ALL
        .iter()
        .enumerate()
        .map(|(w, why)| ((0..3).map(|f| count(w, f)).sum::<u64>(), why))
        .filter(|(n, _)| *n > 0)
        .map(|(n, why)| format!("{n} {}", why.text()))
        .collect();
    Some(format!(
        "barrier loops (DILIH_BARRIER_LOOPS): {all} console wave64 programs routed to an exact form: {}; why: {}",
        by_form.join(", "),
        by_why.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The program's name as its container carries it (`..._Wrapped`), if any.
    fn name(container: &[u8]) -> String {
        const END: &[u8] = b"_Wrapped";
        let Some(at) = container.windows(END.len()).position(|w| w == END) else { return "?".into() };
        let start = container[..at]
            .iter()
            .rposition(|&b| !(b.is_ascii_alphanumeric() || b == b'_' || b == b':'))
            .map_or(0, |i| i + 1);
        String::from_utf8_lossy(&container[start..at]).into_owned()
    }

    /// With the book of the title's shaders named by `DILIH_BARRIER_BOOK` (DILIH's
    /// `known-shaders.bin`, not part of the repository): the console wave64 compute programs
    /// the rule routes, by name, why and the form they are given on a 32-lane host. Prints names
    /// only. Without the book nothing is checked.
    #[test]
    fn the_books_programs_of_the_faults_form() {
        let Some(book) = std::env::var_os("DILIH_BARRIER_BOOK") else { return };
        let bytes = std::fs::read(book).expect("the book");
        let was = super::super::lower::TEST_HOST_WAVE.replace(Some(32));
        let (mut compute, mut wave64) = (0, 0);
        let mut routed = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut at = 0;
        while let Some(head) = bytes.get(at..at + 37) {
            let size = u32::from_le_bytes([head[33], head[34], head[35], head[36]]) as usize;
            let Some(container) = bytes.get(at + 37..at + 37 + size) else { break };
            at += 37 + size;
            if !seen.insert(blake3_like(container)) {
                continue;
            }
            let Ok(c) = crate::dxbc::Container::parse(container) else { continue };
            let Some(part) = c.part(crate::dxbc::FourCC::DXIL).or(c.part(crate::dxbc::FourCC::ACCC)) else { continue };
            let Ok(programs) = crate::native_programs(part.data) else { continue };
            let Some(native) = programs.into_iter().find(|p| p.stage == crate::native::HwStage::Cs) else { continue };
            compute += 1;
            if !native.wave64 {
                continue;
            }
            wave64 += 1;
            TEST_ON.set(Some(true));
            let on = super::super::translate(container);
            let Some(route) = take_route() else { continue };
            TEST_ON.set(Some(false));
            let off = super::super::translate(container);
            TEST_ON.set(None);
            let threads = match native.io {
                crate::native::StageIo::Cs(cs) => cs.threads.iter().product::<u32>(),
                _ => 0,
            };
            let changed = match (&on, &off) {
                (Ok(a), Ok(b)) => if a.dxil == b.dxil { "same as before" } else { "changed" },
                (Ok(_), Err(_)) => "translates now",
                (Err(_), Ok(_)) => "NO LONGER TRANSLATES",
                (Err(_), Err(_)) => "does not translate",
            };
            routed.push(format!("{} ({threads} threads): {}; {}; {changed}", name(container), route.why.text(), route.form.text()));
        }
        TEST_ON.set(None);
        super::super::lower::TEST_HOST_WAVE.set(was);
        println!("{compute} compute programs, {wave64} console wave64, {} routed:", routed.len());
        routed.sort();
        for r in &routed {
            println!("  {r}");
        }
    }

    /// A cheap key for telling containers apart (the book holds each once; this only skips
    /// repeats).
    fn blake3_like(c: &[u8]) -> (usize, u64) {
        (c.len(), c.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)))
    }

    #[test]
    fn the_switch_is_on_unless_turned_off() {
        assert!(parse(None));
        assert!(parse(Some("")));
        assert!(parse(Some("exact")));
        assert!(!parse(Some("0")));
        assert!(!parse(Some(" off ")));
    }
}

