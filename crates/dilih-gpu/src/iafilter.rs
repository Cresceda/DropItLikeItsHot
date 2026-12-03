//! Vertex and index buffer views, and the topology, given to a host list only
//! when they change (`DILIH_IA_FILTER`, on by default; `=0`: with every draw
//! and every call of the title's, as before).
//!
//! Every draw of the title brought its buffers up to date and then set the
//! host list's vertex buffer views and its index buffer view again, whatever
//! the list held: 5,500 to 12,000 draws a frame, two host calls each, and in
//! the driver a set marks the input state as changed, so the draw behind it
//! writes the bindings into the list again. A view is three numbers (the
//! card's address of the buffer, a size, a stride or a format): where they
//! are the ones the list was last given, the host's state is what the call
//! would make it, and the call is left out.
//!
//! The topology is the same: the title names it before its draws, often the
//! one the list has, and the console's own kinds become the host's triangle
//! list, so two of the title's are one of the host's.
//!
//! What a host list holds is known here exactly, because only four places
//! set it, all of them in `crate::draw`'s state of a title list: the views a
//! draw sets, the index view it sets, the one slot a rectangle draw sets
//! alone ([`Given::forget_vertex`] after that one), and the topology the
//! title's call sets. No pass of ours in a title's list sets vertex or index
//! buffers; the one that sets a topology (a depth plane's, `crate::host`)
//! runs when the list closes or is followed by a replay of the state; no
//! command signature of ours carries a view (the host would unbind one after
//! an indirect call); and a list is never cleared. A list that is cut goes on
//! in another host list, which holds nothing: the state is replayed there and
//! forgets what it gave ([`Given::forget`]), as it is after work of another's
//! on the list; a title list that is reset, or submitted, begins with nothing
//! given.
//!
//! So a pass of ours that comes to set any of the three in a title's host
//! list, with the title's calls going on behind it, has to be followed by a
//! replay (`State::replay`) too: without one the next equal call of the
//! title's is left out, and its draws run with the pass's setting.
//!
//! The refreshes of the buffers behind the views (what the title wrote goes
//! up) are done with every draw as before: only the two calls are left out.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// A vertex buffer view: the card's address, the size, the stride.
pub(crate) type Vertex = (u64, u32, u32);
/// An index buffer view: the card's address, the size, the format.
pub(crate) type Index = (u64, u32, i32);

/// The most vertex buffer slots a call sets (the host's own limit).
pub(crate) const SLOTS: usize = 32;

/// Whether calls that change nothing are left out.
pub(crate) fn on() -> bool {
    #[cfg(test)]
    if tests::OFF.with(std::cell::Cell::get) {
        return false;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_IA_FILTER"))
}

/// Since the last frame line: vertex buffer calls given, left out; index
/// buffer calls given, left out; topologies given, left out.
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// What a host list was last given.
#[derive(Default)]
pub(crate) struct Given {
    /// The slots from 0 the last call set, and their views.
    vertex: Option<(usize, [Vertex; SLOTS])>,
    index: Option<Index>,
    /// The host's topology.
    topology: Option<u32>,
}

impl Given {
    /// Whether a call that sets slots 0.. to `views` must be made: the last
    /// one did not set exactly these. Noted as what the list holds if so.
    pub(crate) fn vertex_changed(&mut self, views: &[Vertex]) -> bool {
        let count = views.len().min(SLOTS);
        let same = on() && self.vertex.as_ref().is_some_and(|(n, held)| *n == count && held[..count] == views[..count]);
        COUNTS[usize::from(same)].fetch_add(1, Relaxed);
        if !same {
            let mut held = [(0, 0, 0); SLOTS];
            held[..count].copy_from_slice(&views[..count]);
            self.vertex = Some((count, held));
        }
        !same
    }

    /// Whether the index buffer view must be set: the list does not hold
    /// `view`. Noted as what it holds if so.
    pub(crate) fn index_changed(&mut self, view: Index) -> bool {
        let same = on() && self.index == Some(view);
        COUNTS[2 + usize::from(same)].fetch_add(1, Relaxed);
        self.index = Some(view);
        !same
    }

    /// Whether the host's topology must be set: the list does not have
    /// `host`. Noted as what it has if so.
    pub(crate) fn topology_changed(&mut self, host: u32) -> bool {
        let same = on() && self.topology == Some(host);
        COUNTS[4 + usize::from(same)].fetch_add(1, Relaxed);
        self.topology = Some(host);
        !same
    }

    /// A slot was set on its own: what the last whole call set is no longer
    /// what the list holds.
    pub(crate) fn forget_vertex(&mut self) {
        self.vertex = None;
    }

    /// The host list is another, or its state is set anew: nothing is known.
    pub(crate) fn forget(&mut self) {
        *self = Self::default();
    }
}

/// For the frame lines.
pub(crate) fn line(frames: f64) {
    let [vb, vb_out, ib, ib_out, top, top_out] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed) as f64 / frames.max(1.0));
    if vb + vb_out + ib + ib_out + top + top_out == 0.0 {
        return;
    }
    tracing::info!(
        "vertex and index buffer views and topologies per frame (DILIH_IA_FILTER={}): vertex buffers set {vb:.0} times, left \
         out as what the list held {vb_out:.0}; index buffers set {ib:.0} times, left out {ib_out:.0}; topologies set {top:.0} \
         times, left out {top_out:.0}",
        u8::from(on())
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// The switch off, for this test's thread.
        pub(super) static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    const A: Vertex = (0x1000, 64, 16);
    const B: Vertex = (0x2000, 128, 32);
    const NONE: Vertex = (0, 0, 0);

    #[test]
    fn the_same_views_are_given_once() {
        let mut given = Given::default();
        assert!(given.vertex_changed(&[A, B]));
        assert!(!given.vertex_changed(&[A, B]));
        assert!(!given.vertex_changed(&[A, B]));
        // Another address, size or stride is another view.
        assert!(given.vertex_changed(&[A, (0x2000, 128, 16)]));
        assert!(given.vertex_changed(&[A, (0x2000, 64, 16)]));
        assert!(given.vertex_changed(&[(0x1008, 64, 16), (0x2000, 64, 16)]));
        assert!(!given.vertex_changed(&[(0x1008, 64, 16), (0x2000, 64, 16)]));
    }

    /// A call sets the slots from 0 it names and leaves the others: fewer
    /// slots, or more, is another call, even where the views named agree.
    #[test]
    fn a_call_of_other_slots_is_another_call() {
        let mut given = Given::default();
        assert!(given.vertex_changed(&[A, B]));
        assert!(given.vertex_changed(&[A]));
        assert!(!given.vertex_changed(&[A]));
        // Slot 1 still holds B on the host, but the last call did not say so.
        assert!(given.vertex_changed(&[A, B]));
        // A slot the layout skips is set empty: that is a view like another.
        assert!(given.vertex_changed(&[A, NONE, B]));
        assert!(!given.vertex_changed(&[A, NONE, B]));
        assert!(given.vertex_changed(&[A, B, NONE]));
    }

    #[test]
    fn the_index_view_is_given_when_it_changes() {
        let mut given = Given::default();
        assert!(given.index_changed((0x3000, 600, 57)));
        assert!(!given.index_changed((0x3000, 600, 57)));
        assert!(given.index_changed((0x3000, 600, 42)));
        assert!(given.index_changed((0x3000, 300, 42)));
        assert!(given.index_changed((0x3400, 300, 42)));
        assert!(!given.index_changed((0x3400, 300, 42)));
        // The vertex views have nothing to do with it.
        assert!(given.vertex_changed(&[A]));
        assert!(!given.index_changed((0x3400, 300, 42)));
    }

    /// Another host list holds nothing; a slot set alone makes the last whole
    /// call stale, and leaves the index view.
    #[test]
    fn forgetting_gives_everything_again() {
        let mut given = Given::default();
        assert!(given.vertex_changed(&[A, B]));
        assert!(given.index_changed((0x3000, 600, 57)));
        given.forget_vertex();
        assert!(given.vertex_changed(&[A, B]));
        assert!(!given.index_changed((0x3000, 600, 57)));
        given.forget();
        assert!(given.vertex_changed(&[A, B]));
        assert!(given.index_changed((0x3000, 600, 57)));
        assert!(!given.vertex_changed(&[A, B]));
    }

    /// The host's topology is set when it is another, and again in another
    /// host list.
    #[test]
    fn the_topology_is_given_when_it_changes() {
        let mut given = Given::default();
        assert!(given.topology_changed(4));
        assert!(!given.topology_changed(4));
        assert!(given.topology_changed(5));
        assert!(given.topology_changed(4));
        // The views have nothing to do with it, nor a slot set alone.
        assert!(given.vertex_changed(&[A]));
        given.forget_vertex();
        assert!(!given.topology_changed(4));
        given.forget();
        assert!(given.topology_changed(4));
    }

    /// All 32 slots are compared, the last one too.
    #[test]
    fn every_slot_counts() {
        let mut views = [A; SLOTS];
        let mut given = Given::default();
        assert!(given.vertex_changed(&views));
        assert!(!given.vertex_changed(&views));
        views[SLOTS - 1] = B;
        assert!(given.vertex_changed(&views));
        assert!(!given.vertex_changed(&views));
    }

    /// With the switch off every call is made, and what was given is still
    /// noted (nothing rests on it).
    #[test]
    fn off_gives_every_call() {
        OFF.with(|off| off.set(true));
        let mut given = Given::default();
        assert!(given.vertex_changed(&[A]));
        assert!(given.vertex_changed(&[A]));
        assert!(given.index_changed((0x3000, 600, 57)));
        assert!(given.index_changed((0x3000, 600, 57)));
        assert!(given.topology_changed(4));
        assert!(given.topology_changed(4));
        OFF.with(|off| off.set(false));
        // (On again: the list holds what the last call gave.)
        assert!(!given.vertex_changed(&[A]));
        assert!(!given.index_changed((0x3000, 600, 57)));
        assert!(!given.topology_changed(4));
    }
}
