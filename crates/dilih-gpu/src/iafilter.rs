//! Vertex and index buffer views, and the topology, given to a host list only
//! when they change (`DILIH_IA_FILTER=1`; off by default: with every draw and
//! every call of the title's, as before).
//!
//! Off until a run has shown the same picture with it: what it leaves out are
//! calls into a host list, and no run has compared the two. With the switch
//! unset nothing here is looked at: every call is made as it was, the views'
//! numbers are not gathered, and the frame line is not written.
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

/// Whether calls that change nothing are left out: only with
/// `DILIH_IA_FILTER=1`.
fn on() -> bool {
    #[cfg(test)]
    if let Some(forced) = tests::FORCED.with(std::cell::Cell::get) {
        return forced;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| asked(std::env::var("DILIH_IA_FILTER").ok().as_deref()))
}

/// Whether the variable's `value` asks for the filter: `1` does, nothing
/// else.
fn asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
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
    /// Without the switch: always, and nothing is noted.
    pub(crate) fn vertex_changed(&mut self, views: &[Vertex]) -> bool {
        if !on() {
            return true;
        }
        let count = views.len().min(SLOTS);
        let same = self.vertex.as_ref().is_some_and(|(n, held)| *n == count && held[..count] == views[..count]);
        COUNTS[usize::from(same)].fetch_add(1, Relaxed);
        if !same {
            let mut held = [(0, 0, 0); SLOTS];
            held[..count].copy_from_slice(&views[..count]);
            self.vertex = Some((count, held));
        }
        !same
    }

    /// [`Self::vertex_changed`] of the views `views` gives (its first
    /// [`SLOTS`]). Without the switch none of them is asked for.
    pub(crate) fn vertex_changed_of(&mut self, views: impl Iterator<Item = Vertex>) -> bool {
        if !on() {
            return true;
        }
        let mut given = [(0, 0, 0); SLOTS];
        let mut count = 0;
        for (at, view) in views.take(SLOTS).enumerate() {
            given[at] = view;
            count = at + 1;
        }
        self.vertex_changed(&given[..count])
    }

    /// Whether the index buffer view must be set: the list does not hold
    /// `view`. Noted as what it holds if so. Without the switch: always.
    pub(crate) fn index_changed(&mut self, view: Index) -> bool {
        if !on() {
            return true;
        }
        let same = self.index == Some(view);
        COUNTS[2 + usize::from(same)].fetch_add(1, Relaxed);
        self.index = Some(view);
        !same
    }

    /// Whether the host's topology must be set: the list does not have
    /// `host`. Noted as what it has if so. Without the switch: always.
    pub(crate) fn topology_changed(&mut self, host: u32) -> bool {
        if !on() {
            return true;
        }
        let same = self.topology == Some(host);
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

/// For the frame lines (nothing without the switch: nothing is counted).
pub(crate) fn line(frames: f64) {
    let [vb, vb_out, ib, ib_out, top, top_out] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed) as f64 / frames.max(1.0));
    if vb + vb_out + ib + ib_out + top + top_out == 0.0 {
        return;
    }
    tracing::info!(
        "vertex and index buffer views and topologies per frame (DILIH_IA_FILTER=1): vertex buffers set {vb:.0} times, left \
         out as what the list held {vb_out:.0}; index buffers set {ib:.0} times, left out {ib_out:.0}; topologies set {top:.0} \
         times, left out {top_out:.0}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// The switch as a test has it on its thread; `None`: as the
        /// environment has it, which is what every other module's tests get.
        pub(super) static FORCED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    }

    /// The switch as given on this thread, for as long as this lives.
    struct Forced(Option<bool>);

    impl Forced {
        fn set(on: bool) -> Forced {
            Forced(FORCED.with(|forced| forced.replace(Some(on))))
        }
    }

    impl Drop for Forced {
        fn drop(&mut self) {
            FORCED.with(|forced| forced.set(self.0));
        }
    }

    const A: Vertex = (0x1000, 64, 16);
    const B: Vertex = (0x2000, 128, 32);
    const NONE: Vertex = (0, 0, 0);

    #[test]
    fn the_same_views_are_given_once() {
        let _on = Forced::set(true);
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
        let _on = Forced::set(true);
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
        let _on = Forced::set(true);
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
        let _on = Forced::set(true);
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
        let _on = Forced::set(true);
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
        let _on = Forced::set(true);
        let mut views = [A; SLOTS];
        let mut given = Given::default();
        assert!(given.vertex_changed(&views));
        assert!(!given.vertex_changed(&views));
        views[SLOTS - 1] = B;
        assert!(given.vertex_changed(&views));
        assert!(!given.vertex_changed(&views));
    }

    /// The views a draw gives one by one are compared as the same call's.
    #[test]
    fn views_given_one_by_one_are_the_same_call() {
        let _on = Forced::set(true);
        let mut given = Given::default();
        assert!(given.vertex_changed_of([A, B].into_iter()));
        assert!(!given.vertex_changed_of([A, B].into_iter()));
        assert!(!given.vertex_changed(&[A, B]));
        assert!(given.vertex_changed_of([A, NONE].into_iter()));
        assert!(given.vertex_changed_of([A].into_iter()));
        // No more than the host's slots are taken.
        assert!(given.vertex_changed_of(std::iter::repeat_n(B, SLOTS + 3)));
        assert!(!given.vertex_changed(&[B; SLOTS]));
    }

    /// Without the switch every call is made, the views are not asked for,
    /// and nothing is noted.
    #[test]
    fn off_gives_every_call_and_notes_nothing() {
        let _on = Forced::set(true);
        let mut given = Given::default();
        {
            let _off = Forced::set(false);
            assert!(!on());
            assert!(given.vertex_changed(&[A]));
            assert!(given.vertex_changed(&[A]));
            let mut asked_for = 0;
            assert!(given.vertex_changed_of([A].into_iter().inspect(|_| asked_for += 1)));
            assert_eq!(asked_for, 0);
            assert!(given.index_changed((0x3000, 600, 57)));
            assert!(given.index_changed((0x3000, 600, 57)));
            assert!(given.topology_changed(4));
            assert!(given.topology_changed(4));
        }
        // On again: nothing was noted meanwhile, so the first of each is given.
        assert!(on());
        assert!(given.vertex_changed(&[A]));
        assert!(given.index_changed((0x3000, 600, 57)));
        assert!(given.topology_changed(4));
        assert!(!given.vertex_changed(&[A]));
    }

    /// Only `DILIH_IA_FILTER=1` turns it on: unset, it is off.
    #[test]
    fn only_one_asks_for_it() {
        assert!(!asked(None));
        assert!(!asked(Some("")));
        assert!(!asked(Some("0")));
        assert!(!asked(Some("2")));
        assert!(!asked(Some("on")));
        assert!(asked(Some("1")));
        assert!(asked(Some(" 1 ")));
    }
}
