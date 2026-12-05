//! Query heaps, and (`DILIH_QUERIES=1`, off by default) the title's
//! occlusion queries measured on the host.
//!
//! Off, the heap only remembers its description and every resolve says
//! "visible" (`crate::list` `resolve_queries`). On (ported from Darner's
//! `darner-gpu` `query.rs`): a title `BeginQuery`/`EndQuery` of an occlusion
//! or binary occlusion query around its draws is a real D3D12 query on the
//! host list; the result is resolved into the list's read-back buffer and,
//! once the list has run, published into a [`Slot`] of the title heap's
//! index. A title resolve writes what that slot holds when the resolving
//! list has run: this frame's if the query ran before it, else the last one
//! measured. A query whose draws were not all recorded, whose begin and end
//! do not match, or that did not fit gets no result: its resolve says
//! "visible", never "hidden".
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, QUERY_HEAP, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x0d9658ae,
        0xed45,
        0x469e,
        [0xa6, 0x1d, 0x97, 0x0e, 0xc5, 0x83, 0xca, 0xb4],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct Desc {
    kind: u32,
    count: u32,
    nodes: u32,
}

#[repr(C)]
struct Heap {
    object: Object,
    desc: Desc,
    /// (`DILIH_QUERIES=1`) The host's heap of the same count, made at its first query.
    #[cfg(windows)]
    native: std::sync::OnceLock<Option<windows::Win32::Graphics::Direct3D12::ID3D12QueryHeap>>,
    /// (`DILIH_QUERIES=1`) The last measured result, by index.
    #[cfg(windows)]
    results: std::sync::Mutex<std::collections::HashMap<u32, std::sync::Arc<Slot>>>,
}

/// Device method.
pub(crate) extern "system" fn create(
    _: This,
    desc: *const Desc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "query heap");
    let heap = Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc,
        #[cfg(windows)]
        native: std::sync::OnceLock::new(),
        #[cfg(windows)]
        results: std::sync::Mutex::default(),
    });
    object::hand_out(QUERY_HEAP, heap, iid, &HEAP_IIDS, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        QUERY_HEAP,
        iid,
        object::is(iid, &HEAP_IIDS).then_some(this),
        out,
    )
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}

/// IUnknown 3, object 4, device child 1.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<QUERY_HEAP, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

/// `BeginQuery(heap, type, index)` of a list: with `DILIH_QUERIES=1` an
/// occlusion query begins on the host list; otherwise nothing (queries are
/// answered when resolved).
pub(crate) extern "system" fn begin_query(this: This, heap: This, kind: u32, index: u32) {
    #[cfg(windows)]
    if let Some((list, direct)) = occlusion_list(this, kind) {
        list.queries().begin(list, heap, kind, index, direct);
    }
    #[cfg(not(windows))]
    let _ = (this, heap, kind, index);
}

/// `EndQuery(heap, type, index)` of a list: as [`begin_query`].
pub(crate) extern "system" fn end_query(this: This, heap: This, kind: u32, index: u32) {
    #[cfg(windows)]
    if let Some((list, _)) = occlusion_list(this, kind) {
        list.queries().end(list, heap, kind, index);
    }
    #[cfg(not(windows))]
    let _ = (this, heap, kind, index);
}

#[cfg(windows)]
pub(crate) use occlusion::*;

#[cfg(windows)]
mod occlusion {
    use super::*;
    use crate::host::HostList;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering::{Acquire, Relaxed, Release}};
    use std::sync::{Arc, MutexGuard, OnceLock};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::core::Interface;

    /// Results one host list can resolve (8 bytes each in its read-back buffer).
    const READBACK_SLOTS: usize = 1024;
    /// Title resolves answered with a measured result, and with "visible", since the last line.
    static MEASURED: AtomicU64 = AtomicU64::new(0);
    static FALLBACK: AtomicU64 = AtomicU64::new(0);
    const UNAVAILABLE: u64 = u64::MAX;

    /// The last result of a title heap's index, by kind (occlusion, binary).
    pub(crate) struct Slot([AtomicU64; 2]);

    impl Default for Slot {
        fn default() -> Self {
            Self([const { AtomicU64::new(UNAVAILABLE) }; 2])
        }
    }

    impl Slot {
        fn invalidate(&self) {
            for value in &self.0 {
                value.store(UNAVAILABLE, Release);
            }
        }

        fn publish(&self, kind: u32, value: u64) {
            self.0[kind as usize].store(value, Release);
        }

        fn result(&self, kind: u32) -> Option<u64> {
            let value = self.0[kind as usize].load(Acquire);
            (value != UNAVAILABLE).then_some(value)
        }
    }

    /// Whether occlusion queries are measured (`DILIH_QUERIES=1`; read once).
    pub(crate) fn enabled() -> bool {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        *ENABLED.get_or_init(|| {
            let on = std::env::var_os("DILIH_QUERIES").is_some_and(|v| v == "1");
            if on {
                tracing::info!("occlusion queries are measured on the host (DILIH_QUERIES=1)");
            }
            on
        })
    }

    fn note_result(measured: bool) {
        let counter = if measured { &MEASURED } else { &FALLBACK };
        counter.fetch_add(1, Relaxed);
    }

    /// The line of the log: resolves measured and answered "visible", per frame.
    pub(crate) fn line(frames: f64) {
        if !enabled() {
            return;
        }
        let [measured, fallback] = [&MEASURED, &FALLBACK].map(|n| n.swap(0, Relaxed) as f64 / frames.max(1.0));
        tracing::info!(
            "occlusion query results per frame (DILIH_QUERIES=1): {measured:.1} measured, {fallback:.1} answered visible \
             (no result: draw dropped, begin and end apart, or not run yet)"
        );
    }

    /// A bottom-of-pipe write of the measurement ([`crate::queue::Written::Occlusion`]).
    #[derive(Debug, Clone, Copy)]
    pub(crate) enum Write {
        /// No slot to read: stores this "visible" value.
        Fallback(u64),
        /// At a [`Slot`]: no result until the query is published again.
        Invalidate,
        /// At a [`Slot`]: the result the host resolved at `address` (the
        /// list's mapped read-back buffer).
        Publish { address: usize, kind: u32 },
        /// The slot's result of `kind`, or `visible` if it has none.
        Resolve { slot: usize, kind: u32, visible: u64 },
    }

    /// What `write`, done once its list has run, stores at `at` (`None`:
    /// it updated the slot there).
    pub(crate) fn written(write: Write, at: *mut u8) -> Option<u64> {
        match write {
            Write::Fallback(visible) => {
                note_result(false);
                Some(visible)
            }
            Write::Invalidate => {
                // SAFETY: the list that recorded this holds the slot until it is reset.
                unsafe { &*at.cast::<Slot>() }.invalidate();
                None
            }
            Write::Publish { address, kind } => {
                let healthy = crate::host::host().is_some_and(|host| {
                    // SAFETY: a status query on our device.
                    unsafe { host.device.GetDeviceRemovedReason() }.is_ok()
                });
                if healthy {
                    // SAFETY: the list has run and holds its mapped read-back buffer until it is reset.
                    let value = unsafe { (address as *const u64).read() };
                    // SAFETY: as for `Invalidate`.
                    unsafe { &*at.cast::<Slot>() }.publish(kind, value);
                }
                None
            }
            Write::Resolve { slot, kind, visible } => {
                // SAFETY: the resolving list holds the slot until it is reset.
                let measured = unsafe { &*(slot as *const Slot) }.result(kind);
                note_result(measured.is_some());
                Some(measured.unwrap_or(visible))
            }
        }
    }

    /// Keeps a title heap alive while a thin recording (`crate::list::thin`)
    /// that names it waits to be translated.
    pub(crate) struct Reference(usize);

    impl Reference {
        pub(crate) fn heap(heap: This) -> Self {
            object::add_ref(heap);
            Self(heap as usize)
        }
    }

    impl Drop for Reference {
        fn drop(&mut self) {
            super::release(self.0 as This);
        }
    }

    /// The host list of title list `this` if `kind` is measured, and whether it is a direct list.
    pub(crate) fn occlusion_list<'a>(this: This, kind: u32) -> Option<(&'a HostList, bool)> {
        if kind > 1 || !enabled() {
            return None;
        }
        let list = crate::list::host_list(this)?;
        // SAFETY: a type query on our host list.
        Some((list, unsafe { list.list.GetType() } == D3D12_COMMAND_LIST_TYPE_DIRECT))
    }

    fn occlusion_heap<'a>(heap: This, index: u32) -> Option<&'a Heap> {
        // SAFETY: the title (or a thin recording's `Reference`) holds the heap for the call.
        let heap = unsafe { heap.cast::<Heap>().as_ref() }?;
        (heap.desc.kind == 0 && index < heap.desc.count).then_some(heap)
    }

    fn native(heap: &Heap) -> Option<ID3D12QueryHeap> {
        heap.native
            .get_or_init(|| {
                let desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_OCCLUSION, Count: heap.desc.count, NodeMask: 0 };
                let mut made = None;
                // SAFETY: an occlusion heap description for our device.
                unsafe { crate::host::host()?.device.CreateQueryHeap(&desc, &mut made) }.ok()?;
                made
            })
            .clone()
    }

    fn kind(value: u32) -> D3D12_QUERY_TYPE {
        D3D12_QUERY_TYPE(value as i32)
    }

    struct Open {
        heap: ID3D12QueryHeap,
        kind: u32,
        dropped: bool,
    }

    /// A host list's queries since its reset.
    #[derive(Default)]
    pub(crate) struct Recording {
        /// Begun and not ended, by (slot, index).
        open: HashMap<(usize, u32), Open>,
        /// The slots its writes name, by address.
        slots: HashMap<usize, Arc<Slot>>,
        /// The host heaps its queries use, by address.
        natives: HashMap<usize, ID3D12QueryHeap>,
        /// Read-back slots used.
        used: usize,
        /// Its read-back buffer and where it is mapped, made at the first resolve; kept over resets.
        readback: Option<Option<(ID3D12Resource, usize)>>,
    }

    impl Recording {
        fn hold_slot(&mut self, heap: &Heap, index: u32) -> usize {
            let mut results = heap.results.lock().unwrap_or_else(|e| e.into_inner());
            let slot = results.entry(index).or_default();
            let address = Arc::as_ptr(slot) as usize;
            self.slots.entry(address).or_insert_with(|| Arc::clone(slot));
            address
        }

        fn result_slot(&mut self, heap: This, index: u32) -> Option<usize> {
            Some(self.hold_slot(occlusion_heap(heap, index)?, index))
        }

        pub(crate) fn begin(&mut self, list: &HostList, heap: This, ty: u32, index: u32, direct: bool) {
            let Some(title) = occlusion_heap(heap, index) else { return };
            let slot = self.hold_slot(title, index);
            list.defer_write(slot as *mut u8, crate::queue::Written::Occlusion(Write::Invalidate), size_of::<Slot>());
            let Some(native) = direct.then(|| native(title)).flatten() else { return };
            if let Some(open) = self.open.get_mut(&(slot, index)) {
                open.dropped = true;
                return;
            }
            // SAFETY: an open direct list and an index inside the heap.
            unsafe { list.list.BeginQuery(&native, kind(ty), index) };
            self.natives.entry(native.as_raw() as usize).or_insert_with(|| native.clone());
            self.open.insert((slot, index), Open { heap: native, kind: ty, dropped: false });
        }

        pub(crate) fn end(&mut self, list: &HostList, heap: This, ty: u32, index: u32) {
            use crate::queue::Written::Occlusion;
            let Some(slot) = self.result_slot(heap, index) else { return };
            let Some(open) = self.open.remove(&(slot, index)) else {
                list.defer_write(slot as *mut u8, Occlusion(Write::Invalidate), size_of::<Slot>());
                return;
            };
            // SAFETY: the matching begin was recorded in this list.
            unsafe { list.list.EndQuery(&open.heap, kind(open.kind), index) };
            if !complete(open.kind, ty, open.dropped) || self.used == READBACK_SLOTS {
                return;
            }
            let Some((buffer, base)) = self.readback.get_or_insert_with(readback).clone() else { return };
            let offset = self.used * size_of::<u64>();
            self.used += 1;
            // SAFETY: this list ended the query and owns this read-back slot until it is reset.
            unsafe { list.list.ResolveQueryData(&open.heap, kind(ty), index, 1, &buffer, offset as u64) };
            list.defer_write(slot as *mut u8, Occlusion(Write::Publish { address: base + offset, kind: ty }), size_of::<Slot>());
        }

        fn taint(&mut self) {
            for open in self.open.values_mut() {
                open.dropped = true;
            }
        }

        /// Ends what is open before the list closes (a list cut at a wait):
        /// those measurements are never resolved.
        fn close(&mut self, list: &ID3D12GraphicsCommandList) {
            for ((_, index), open) in self.open.drain() {
                // SAFETY: balances a begin recorded in this open list.
                unsafe { list.EndQuery(&open.heap, kind(open.kind), index) };
            }
        }
    }

    /// Whether an ended query's result may be published.
    fn complete(begin_kind: u32, end_kind: u32, dropped: bool) -> bool {
        begin_kind == end_kind && !dropped
    }

    fn readback() -> Option<(ID3D12Resource, usize)> {
        let buffer = crate::host::host()?.read_back_buffer((READBACK_SLOTS * size_of::<u64>()) as u64)?;
        let mut data = std::ptr::null_mut();
        // SAFETY: CPU-readable read-back memory, mapped for the buffer's life.
        unsafe { buffer.Map(0, None, Some(&mut data)) }.ok()?;
        (!data.is_null()).then_some((buffer, data as usize))
    }

    /// The write a title resolve of `kind` at `index` of `heap` makes on list
    /// `this` (`None`: not measured, as before).
    pub(crate) fn resolved(this: This, heap: This, kind: u32, index: u64) -> Option<crate::queue::Written> {
        if kind > 1 || !enabled() {
            return None;
        }
        let visible = if kind == 1 { 1 } else { 1 << 20 };
        let slot = crate::list::host_list(this)
            .zip(u32::try_from(index).ok())
            .and_then(|(list, index)| list.queries().result_slot(heap, index));
        Some(crate::queue::Written::Occlusion(
            slot.map_or(Write::Fallback(visible), |slot| Write::Resolve { slot, kind, visible }),
        ))
    }

    impl HostList {
        pub(crate) fn queries(&self) -> MutexGuard<'_, Recording> {
            self.queries.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// A draw between a begin and an end was not recorded: no result.
        pub(crate) fn taint_queries(&self) {
            if enabled() {
                self.queries().taint();
            }
        }

        /// Before the list closes.
        pub(crate) fn close_queries(&self) {
            if enabled() {
                self.queries().close(&self.list);
            }
        }

        /// When the list is reset (it has run): the read-back buffer stays.
        pub(crate) fn reset_queries(&self) {
            if enabled() {
                let mut queries = self.queries();
                let readback = queries.readback.take();
                *queries = Recording { readback, ..Recording::default() };
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn dropped_draw_or_mismatched_end_is_not_published() {
            assert!(complete(0, 0, false));
            assert!(complete(1, 1, false));
            assert!(!complete(0, 0, true));
            assert!(!complete(0, 1, false));
        }

        #[test]
        fn later_resolves_see_only_the_completed_query_kind() {
            let slot = Slot::default();
            assert_eq!(slot.result(0), None);
            slot.publish(0, 17);
            assert_eq!(slot.result(0), Some(17));
            assert_eq!(slot.result(1), None);
            slot.invalidate();
            assert_eq!(slot.result(0), None);
            slot.publish(1, 0);
            assert_eq!(slot.result(1), Some(0));
        }

        /// No result is "visible", never "hidden"; a measured 0 is hidden.
        #[test]
        fn resolves_without_a_result_say_visible() {
            let slot = Slot::default();
            let at = std::ptr::from_ref(&slot) as usize;
            let resolve = |kind, visible| written(Write::Resolve { slot: at, kind, visible }, std::ptr::null_mut());
            assert_eq!(resolve(0, 1 << 20), Some(1 << 20));
            assert_eq!(resolve(1, 1), Some(1));
            assert_eq!(written(Write::Fallback(1), std::ptr::null_mut()), Some(1));
            slot.publish(0, 0);
            assert_eq!(resolve(0, 1 << 20), Some(0));
            assert_eq!(written(Write::Invalidate, at as *mut u8), None);
            assert_eq!(resolve(0, 1 << 20), Some(1 << 20));
        }

        #[test]
        fn thin_recordings_own_their_heap_reference() {
            let mut heap = std::ptr::null();
            assert_eq!(
                create(std::ptr::null(), &Desc { kind: 0, count: 1, nodes: 0 }, &HEAP_IIDS[0], &mut heap),
                object::S_OK
            );
            let reference = Reference::heap(heap);
            assert_eq!(release(heap), 1);
            drop(reference);
        }

        #[test]
        fn only_occlusion_heaps_and_their_indices_are_measured() {
            let mut heap = std::ptr::null();
            let desc = Desc { kind: 0, count: 2, nodes: 0 };
            assert_eq!(create(std::ptr::null(), &desc, &HEAP_IIDS[0], &mut heap), object::S_OK);
            let mut recording = Recording::default();
            assert!(recording.result_slot(heap, 1).is_some());
            assert_eq!(recording.result_slot(heap, 1), recording.result_slot(heap, 1));
            assert!(recording.result_slot(heap, 2).is_none());
            assert!(recording.result_slot(std::ptr::null(), 0).is_none());
            assert_eq!(release(heap), 0);
            // The recording still holds the slot the heap made.
            assert_eq!(recording.slots.len(), 1);
            let mut stamps = std::ptr::null();
            assert_eq!(create(std::ptr::null(), &Desc { kind: 1, count: 2, nodes: 0 }, &HEAP_IIDS[0], &mut stamps), object::S_OK);
            assert!(recording.result_slot(stamps, 0).is_none());
            assert_eq!(release(stamps), 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{E_NOINTERFACE, E_POINTER, S_FALSE, S_OK, slot};

    #[test]
    fn null_descriptions_are_rejected() {
        let mut heap = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), std::ptr::null(), &HEAP_IIDS[0], &mut heap),
            E_INVALIDARG
        );
        assert!(heap.is_null());
        // The description is checked first: a probe with no room for the
        // heap fails on it rather than answering S_FALSE.
        assert_eq!(
            create(
                std::ptr::null(),
                std::ptr::null(),
                &HEAP_IIDS[0],
                std::ptr::null_mut()
            ),
            E_INVALIDARG
        );
    }

    #[test]
    fn creation_without_an_out_pointer_only_probes() {
        let desc = Desc {
            kind: 1, // timestamps
            count: 64,
            nodes: 0,
        };
        // A known interface with no out pointer asks whether creation would
        // succeed; the heap is dropped instead of handed out.
        assert_eq!(
            create(std::ptr::null(), &desc, &HEAP_IIDS[0], std::ptr::null_mut()),
            S_FALSE
        );
        // A null interface id is tolerated: no interface, no heap.
        let mut heap = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), &desc, std::ptr::null(), &mut heap),
            E_NOINTERFACE
        );
        assert!(heap.is_null());
    }

    #[test]
    fn heaps_answer_their_interfaces_and_count_references() {
        let desc = Desc {
            kind: 0, // occlusion
            count: 8,
            nodes: 0,
        };
        let null = std::ptr::null();
        let mut heap = null;
        assert_eq!(create(null, &desc, &HEAP_IIDS[0], &mut heap), S_OK);
        assert!(!heap.is_null());
        let query = slot::<extern "system" fn(This, *const Iid, *mut This) -> HRESULT>(heap, 0x0);
        // Every interface the heap answers to hands out the same object.
        for iid in &HEAP_IIDS {
            let mut out = null;
            assert_eq!(query(heap, iid, &mut out), S_OK);
            assert_eq!(out as usize, heap as usize);
        }
        // An unknown interface writes null behind and reports it missing.
        let unknown = [0u8; 16];
        let mut out = heap;
        assert_eq!(query(heap, &unknown, &mut out), E_NOINTERFACE);
        assert!(out.is_null());
        // A null interface id is tolerated rather than matched.
        let mut out = heap;
        assert_eq!(query(heap, std::ptr::null(), &mut out), E_NOINTERFACE);
        assert!(out.is_null());
        // No room for the answer is a pointer error.
        assert_eq!(query(heap, &unknown, std::ptr::null_mut()), E_POINTER);
        // References: one from creation, four from the queries, one added;
        // each release hands back what is left, the last frees the heap.
        assert_eq!(slot::<extern "system" fn(This) -> u32>(heap, 0x8)(heap), 6);
        let release = slot::<extern "system" fn(This) -> u32>(heap, 0x10);
        for left in [5, 4, 3, 2, 1, 0] {
            assert_eq!(release(heap), left);
        }
    }
}
