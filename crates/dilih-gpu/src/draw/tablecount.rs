//! (`DILIH_TABLE_REPEAT_COUNT`) What `crate::tablerepeat` is told of a table
//! made anew: its slots' records, and why it was not used in place. Reads
//! only; nothing of the table or the list is changed.

use super::*;

impl State {
    /// The table at `table`, read through `group`, is about to be made anew
    /// with the slots `ks` (`State::tables`).
    pub(super) fn count_rebuilt(
        &mut self,
        heap: &crate::descriptor::Heap,
        host_count: u32,
        table: u64,
        group: &TableGroup,
        half: &[(u8, u32)],
        ks: &[u32],
    ) {
        let slot = group.slot;
        let mut why = crate::tablerepeat::Why {
            span: group.needs_snapshot(heap, host_count, table),
            index: heap.index(table).unwrap_or(u32::MAX),
            in_place: host_count,
            ..Default::default()
        };
        why.half = half.iter().any(|&(s, at)| {
            s == slot && crate::descriptor::view(table + u64::from(at) * 4).is_some_and(|v| crate::descriptor::host::half_view(&v).is_some())
        });
        if group.has_cbv {
            // (As `cbvs_in_mirror` asks, without its note of a read.)
            let mut elsewhere = 0;
            for u in group.entries.iter().filter(|u| u.kind == ResourceType::Cbv) {
                match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                    Some(View::Constant(address, size)) => {
                        match crate::heap_twin::constants_why(address, u64::from(size).next_multiple_of(256).max(256)) {
                            0 => {}
                            1 => why.unaligned += 1,
                            2 => why.outside += 1,
                            _ => elsewhere += 1,
                        }
                    }
                    _ => elsewhere += 1,
                }
            }
            why.constants = !crate::heap_twin::cbv_direct() || why.unaligned + why.outside + elsewhere != 0;
        }
        let recording = self.recording_id();
        let slots = ks.iter().map(|&k| {
            // SAFETY: a descriptor slot in title memory, inside the heap (`State::tables` checked the table's last).
            let words = unsafe { ((table + u64::from(k) * 32) as *const [u32; 3]).read_unaligned() };
            (k, words, half.contains(&(slot, k * 8)))
        });
        crate::tablerepeat::rebuilt(recording, table, slots, why);
    }
}
