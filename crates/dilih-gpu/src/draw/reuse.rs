//! (`DILIH_LIST_REUSE`, `crate::listreuse`) A list's draw state reset with
//! its containers emptied, not dropped and made new.
//!
//! What is kept is only memory: each container kept is emptied first, and
//! everything else of the state is a new [`State`]'s, so nothing a recording
//! set or learnt reaches the next one. None of them is walked in its own
//! order (the maps are looked up by key), so a map with room left over gives
//! the answers a new one gives.

use super::{FreshTable, Reader, State};
use crate::listreuse::{empty_map, empty_vec};

/// Entries past which a container is let go of at a reset (a recording that
/// long is rare; its size is not left with the list).
const MOST: usize = 4096;
/// Spare readers' lists a state holds for its fresh tables, and the longest
/// one it holds.
const SPARES: usize = 64;
const SPARE_ROOM: usize = 8;

impl State {
    /// As `*self = State::default()`, with the memory of the state's maps
    /// and vectors kept.
    pub(super) fn reset_kept(&mut self) {
        self.spare_readers();
        // (`DILIH_LIST_REUSE_MOST`, live: read here, between recordings.)
        let most = crate::listreuse::most(MOST);
        // Emptied here, before the old state is dropped: what they held is
        // let go of now, as the drop would have let it go.
        empty_map(&mut self.entry_memo, most);
        empty_map(&mut self.fresh_tables, most);
        empty_map(&mut self.view_memo, most);
        empty_map(&mut self.root_srv_slots, most);
        empty_map(&mut self.root_uav_slots, most);
        empty_vec(&mut self.graphics, 256);
        empty_vec(&mut self.compute, 256);
        empty_vec(&mut self.given[0], 256);
        empty_vec(&mut self.given[1], 256);
        empty_vec(&mut self.group_bytes, most);
        crate::listreuse::kept_bytes(
            self.entry_memo.capacity() * size_of::<(super::EntryKey, super::Remembered)>()
                + self.fresh_tables.capacity() * size_of::<((u64, u32, u64), FreshTable)>(),
        );
        self.groups.clear();
        self.copy_batch.empty();
        // The old state whole, a new one in its place; then the emptied
        // containers back. (The old one's `Drop` gives its dynamic slots
        // back, as before.)
        let mut old = std::mem::take(self);
        macro_rules! keep {
            ($($field:ident),*) => { $(self.$field = std::mem::take(&mut old.$field);)* };
        }
        keep!(entry_memo, fresh_tables, view_memo, root_srv_slots, root_uav_slots, graphics, compute, given, group_bytes, groups, copy_batch, spare_ready);
        drop(old);
        crate::listreuse::count(crate::listreuse::RESETS);
    }

    /// Before the fresh tables are forgotten: the readers' lists they made
    /// are kept, emptied, for the next tables.
    pub(super) fn spare_readers(&mut self) {
        let State { fresh_tables, spare_ready, .. } = self;
        for table in fresh_tables.values_mut() {
            if spare_ready.len() >= SPARES {
                break;
            }
            if (1..=SPARE_ROOM).contains(&table.ready.capacity()) {
                let mut spare = std::mem::take(&mut table.ready);
                spare.clear();
                spare_ready.push(spare);
            }
        }
    }

    /// A fresh table's first reader is noted: its list is a spare one's
    /// memory if the state has one.
    #[inline]
    pub(super) fn spare_for(spare_ready: &mut Vec<Vec<(Reader, bool)>>, table: &mut FreshTable) {
        if table.ready.capacity() == 0
            && let Some(spare) = spare_ready.pop()
        {
            table.ready = spare;
            crate::listreuse::count(crate::listreuse::SPARES);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{EntryKey, GivenRoot, Remembered, Root, Seen};
    use super::*;
    use dilih_shader::ResourceType;

    fn filled() -> State {
        let mut state = State::default();
        state.reset(0x1000 as crate::object::This);
        state.set_table(false, 3, 0x2000);
        state.set_view(true, 1, 0x3000);
        state.set_constants(false, 0, &[1, 2, 3], 2);
        state.given[0].push(GivenRoot::Words(vec![7; 8]));
        state.given[1].push(GivenRoot::Table(9));
        for i in 0..300u64 {
            let key = EntryKey(0x4000 + i * 32, [i, 1, 2, 3], ResourceType::Srv, false, 0);
            state.entry_memo.insert(key, Remembered { epoch: 5, depth: false, seen: Seen::Nothing, stamp: Default::default() });
            state.view_memo.insert((i, 1), (5, Some(i)));
            state.root_srv_slots.insert((1, i), (i as u32, None));
            state.root_uav_slots.insert((1, i), (i as u32, None));
            let ready = if i % 2 == 0 { vec![((1, 2, false, 3), true)] } else { Vec::new() };
            state.fresh_tables.insert((i, 4, i), FreshTable { first: i as u32, part: 0, built: None, epoch: 5, ready });
        }
        state.group_bytes.extend([[1u64; 4]; 40]);
        state.memo_hits = 77;
        state.recording = 12;
        state.host_pipeline = 0x5000;
        state.host_heaps_set = true;
        state.tables_gone = true;
        state
    }

    /// What a reset leaves that a recording can see: nothing of the one
    /// before, whichever way it was reset.
    fn seen(state: &State) -> impl PartialEq + std::fmt::Debug {
        (
            (state.pipeline, state.heaps, state.graphics.len(), state.compute.len(), state.given[0].len(), state.given[1].len()),
            (state.entry_memo.len(), state.fresh_tables.len(), state.view_memo.len(), state.root_srv_slots.len(), state.root_uav_slots.len()),
            (state.group_bytes.len(), state.memo_hits, state.recording, state.host_pipeline, state.host_heaps_set, state.tables_gone),
            (state.dynamic.len(), state.targets.len(), state.depth, state.topology_set, state.last_bind.is_none()),
        )
    }

    #[test]
    fn a_reset_that_keeps_memory_leaves_what_a_new_state_has() {
        crate::live::set_for_test("DILIH_LIST_REUSE", Some("0"));
        let mut old_way = filled();
        old_way.reset(0x6000 as crate::object::This);
        assert_eq!(old_way.entry_memo.capacity(), 0);

        crate::live::set_for_test("DILIH_LIST_REUSE", Some("1"));
        let mut kept = filled();
        let room = (kept.entry_memo.capacity(), kept.fresh_tables.capacity(), kept.view_memo.capacity(), kept.group_bytes.capacity());
        kept.reset(0x6000 as crate::object::This);
        assert_eq!(format!("{:?}", seen(&kept)), format!("{:?}", seen(&old_way)));
        assert!(seen(&kept) == seen(&old_way));
        // The memory is still there, and the readers' lists of the tables.
        assert_eq!((kept.entry_memo.capacity(), kept.fresh_tables.capacity(), kept.view_memo.capacity(), kept.group_bytes.capacity()), room);
        assert_eq!(kept.spare_ready.len(), SPARES);
        assert!(kept.spare_ready.iter().all(|s| s.is_empty() && s.capacity() > 0));
        // A root argument set after the reset is the only one there, as in a new state.
        kept.set_constants(false, 0, &[9], 0);
        old_way.set_constants(false, 0, &[9], 0);
        assert!(matches!((&kept.graphics[..], &old_way.graphics[..]), ([Root::Constants(a)], [Root::Constants(b)]) if a[..] == b[..] && a[..] == [9]));
        // A fresh table's first reader takes a spare list.
        let mut table = FreshTable { first: 0, part: 0, built: None, epoch: 0, ready: Vec::new() };
        State::spare_for(&mut kept.spare_ready, &mut table);
        assert!(table.ready.is_empty() && table.ready.capacity() > 0 && kept.spare_ready.len() == SPARES - 1);

        // A recording far longer than usual does not leave its size behind.
        for i in 0..3 * MOST as u64 {
            kept.view_memo.insert((i, 0), (1, None));
        }
        kept.reset(std::ptr::null());
        assert_eq!(kept.view_memo.capacity(), 0);
        // (`DILIH_LIST_REUSE_MOST`) Unless the limit is raised past it: kept, and empty.
        crate::live::set_for_test("DILIH_LIST_REUSE_MOST", Some("65536"));
        for i in 0..3 * MOST as u64 {
            kept.view_memo.insert((i, 0), (1, None));
        }
        let room = kept.view_memo.capacity();
        kept.reset(std::ptr::null());
        assert!(kept.view_memo.is_empty() && kept.view_memo.capacity() == room);
        crate::live::set_for_test("DILIH_LIST_REUSE_MOST", None);
        crate::live::set_for_test("DILIH_LIST_REUSE", None);
    }
}
