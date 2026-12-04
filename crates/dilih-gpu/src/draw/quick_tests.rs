//! The same draws with the switches of [`super::quick`] off, on and at
//! `verify`: the list is changed by the same calls, the same steps are
//! queued, and the tables hold the same descriptors, through all that may
//! change in between: another program's unordered access, a host copy
//! replaced, a target made in an aliased texture's memory, a descriptor
//! written anew, another list.

use super::quick::{IN_TEST, Mode, SEEN, c};
use super::table_bench::{buffer, memory, used};
use super::*;

/// What a call of `tables` did: whether it changed the list, the steps it
/// queued, whether the tested depth was read, and the new tables' descriptors
/// (but the constant buffers', which are the list's own memory), each by the
/// order it first came in.
type Did = (bool, usize, bool, Vec<usize>);

/// Runs the draws with `modes`: what each did, and this thread's counts.
fn run(modes: [Mode; 3]) -> Option<(Vec<Did>, [u64; c::COUNTS])> {
    crate::host::host()?;
    IN_TEST.set(Some(modes));
    MEMO_IN_TEST.set(Some(1));
    let seen = SEEN.with_borrow(|s| *s);
    let bc7 = |side: u32, levels: u32| [3u32, 0, 0, 0, side, 0, side, levels << 16 | 1, 98, 1, 0, 0x105, 0, 0];
    let rgba = |flags: u32| [3u32, 0, 0, 0, 64, 0, 64, 0x1_0001, 28, 1, 0, 0x105, flags, 0];
    let place = |desc: &[u32; 14], at: u64| crate::resource::texture_at(at, desc).unwrap() as usize;
    let srv = |texture: usize, format: u32, first: u32, levels: u32| View::Shader(texture, Some([format, 4, 5768, 0, first, levels, 0, 0, 0, 0]));
    let grows = memory(1 << 20);
    // A placed view, whose levels are asked for at every look.
    let placed = |first: u32| {
        let mut desc = [0u32; 16];
        desc[..6].copy_from_slice(&[98, 4, 5768, 0, first, 9 - first]);
        (desc[10], desc[11]) = (grows as u32, (grows >> 32) as u32);
        View::Placed(false, bc7(256, 9), desc)
    };
    let small: Vec<usize> = (0..6).map(|_| place(&bc7(64, 1), memory(1 << 16))).collect();
    let aliased_at = memory(1 << 16);
    let aliased = place(&rgba(0), aliased_at);
    let stored = place(&rgba(4), memory(1 << 16));
    let depth = place(&[3, 0, 0, 0, 64, 0, 64, 0x1_0001, 40, 1, 0, 0x105, 2, 0], memory(1 << 16));
    let bytes = memory(1 << 16);
    let (heap, start) = crate::descriptor::view_heap_in_test(256);
    let at = |slot: usize| start + slot as u64 * 32;
    let put = |from: usize, views: &[View]| views.iter().enumerate().for_each(|(k, v)| crate::descriptor::record(at(from + k), v.clone()));
    // 0: in place; 16: stored to; 32, 48, 64: made afresh.
    put(0, &[placed(2), srv(small[0], 98, 0, 1), buffer(bytes, 256), srv(aliased, 28, 0, 1), srv(stored, 28, 0, 1), srv(small[1], 98, 0, 1)]);
    put(16, &[View::Unordered(stored, 0, Some([28, 4, 0, 0, 0, 0, 0, 0, 0, 0])), srv(small[2], 98, 0, 1)]);
    for (t, from) in [32, 48, 64].into_iter().enumerate() {
        put(
            from,
            &[
                View::Constant(bytes + 4096 + 16 + t as u64 * 1024, 256),
                srv(aliased, 28, 0, 1),
                buffer(bytes + 8192, 512),
                srv(small[3 + t], 98, 0, 1),
                srv(depth, 41, 0, 1),
                placed(2),
            ],
        );
    }
    let s = ResourceType::Srv;
    let cbv = used(ResourceType::Cbv, 1, 0);
    let plan = |used: &[UsedResource]| TablePlan::new(used, &[], Some(&[]));
    let pixel = plan(&[used(s, 0, 0), cbv, used(s, 0, 1), used(s, 1, 1), used(s, 0, 2), used(s, 1, 3), used(s, 0, 3), used(s, 1, 2), used(s, 0, 4)]);
    let vertex = plan(&[cbv, used(s, 1, 2), used(s, 1, 1), used(s, 0, 2), used(s, 0, 1)]);
    let lit = plan(&[cbv, used(s, 1, 4), used(s, 1, 5), used(s, 0, 5), used(s, 0, 0)]);
    let stores = plan(&[used(ResourceType::Uav, 0, 0), used(s, 0, 1), cbv, used(s, 1, 3)]);
    let host = crate::descriptor::heap(heap).host().unwrap();
    let mut did: Vec<Did> = Vec::new();
    let mut known: Vec<[u8; 32]> = Vec::new();
    let list = std::cell::RefCell::new(crate::host::host().unwrap().new_list().unwrap());
    let mut state = State::default();
    state.set_heaps(&[heap]);
    let mut draw = |state: &mut State, in_place: usize, own: usize, plan: &TablePlan, tested: usize, stores: bool| {
        let list = list.borrow();
        state.set_table(false, 0, at(in_place));
        state.set_table(false, 1, at(own));
        STORES.set(stores);
        TESTED_DEPTH.set((tested, false));
        let (epoch, steps) = (list.epoch(), list.deferred_steps());
        let made = state.tables(&list, plan, false);
        let mut shown = Vec::new();
        for &(slot, first) in made.iter() {
            let group = plan.groups.iter().find(|g| g.slot == slot).unwrap();
            for u in group.entries.iter().filter(|u| u.kind != ResourceType::Cbv) {
                let mut of = [0u8; 32];
                assert!(crate::host::read_into(host.cpu_in_test(first / 32 + u.table_offset_dwords / 8) as *const u8, &mut of));
                shown.push(known.iter().position(|k| *k == of).unwrap_or_else(|| {
                    known.push(of);
                    known.len() - 1
                }));
            }
        }
        did.push((list.epoch() != epoch, list.deferred_steps() - steps, TESTED_DEPTH.get().1, shown));
        STORES.set(true);
        TESTED_DEPTH.set((0, false));
    };
    let mut round = |state: &mut State| {
        for own in [32, 48, 32, 64, 48] {
            for plan in [&vertex, &pixel, &lit] {
                draw(state, 0, own, plan, 0, false);
            }
            draw(state, 0, own, &lit, depth, false);
            draw(state, 0, own, &lit, depth, false);
        }
        // What `pixel` reads of it goes to unordered access and back.
        draw(state, 16, 32, &stores, 0, true);
        draw(state, 0, 32, &pixel, 0, false);
        draw(state, 16, 32, &stores, 0, true);
        draw(state, 0, 32, &pixel, 0, false);
        draw(state, 0, 32, &pixel, 0, false);
    };
    round(&mut state);
    round(&mut state);
    // The placed texture's host copy replaced by one with more levels.
    crate::resource::want_level(crate::resource::texture_at(grows, &bc7(256, 9)).unwrap(), 0);
    round(&mut state);
    // A texture the host writes made where the aliased one lies.
    place(&rgba(1), aliased_at);
    round(&mut state);
    // Descriptors written anew, in a table in place and one made afresh.
    put(1, &[srv(small[5], 98, 0, 1)]);
    put(33, &[srv(small[0], 98, 0, 1)]);
    round(&mut state);
    // The next list, on the same thread.
    list.borrow().close();
    state.tables_done();
    let next = crate::host::host().unwrap().new_list().unwrap();
    drop(std::mem::replace(&mut *list.borrow_mut(), next));
    round(&mut state);
    round(&mut state);
    list.borrow().close();
    state.tables_done();
    // The title resets the list and records into it again, twice (`DILIH_LIST_REUSE`: the
    // state's and the host list's containers are emptied ones then, not new ones), once
    // with its tables given back before the reset and once not.
    for done in [true, false] {
        list.borrow().reset();
        state.reset(std::ptr::null());
        state.set_heaps(&[heap]);
        round(&mut state);
        round(&mut state);
        list.borrow().close();
        if done {
            state.tables_done();
        }
        if FLIP_AT_RESET.get() {
            crate::live::set_for_test("DILIH_LIST_REUSE", Some("1"));
        }
    }
    state.tables_done();
    IN_TEST.set(None);
    MEMO_IN_TEST.set(None);
    let now = SEEN.with_borrow(|s| *s);
    // SAFETY: a plain device query.
    assert!(unsafe { crate::host::host().unwrap().device.GetDeviceRemovedReason() }.is_ok());
    Some((did, std::array::from_fn(|i| now[i] - seen[i])))
}

#[test]
fn the_quick_ways_do_what_the_old_way_does() {
    let Some((old, _)) = run([Mode::Off; 3]) else { return };
    // (The draws do something: the list changed, steps were queued, the tested
    // depth was read, and an aliased copy was redone or a state changed later on.)
    assert!(old.iter().any(|d| d.0) && old.iter().any(|d| d.1 > 0) && old.iter().any(|d| d.2) && old.iter().any(|d| !d.3.is_empty()));
    let one = |i: usize, mode: Mode| std::array::from_fn(|k| if k == i { mode } else { Mode::Off });
    for modes in [one(0, Mode::On), one(1, Mode::On), one(2, Mode::On), [Mode::On; 3], [Mode::Verify; 3]] {
        let (new, counts) = run(modes).unwrap();
        assert_eq!(new.len(), old.len());
        for (i, (n, o)) in new.iter().zip(&old).enumerate() {
            assert_eq!(n, o, "{modes:?}, call {i}");
        }
        assert_eq!([counts[c::MEMO_BAD], counts[c::GROUPS_BAD], counts[c::ALIAS_BAD]], [0; 3], "{modes:?}");
        for (i, hits) in [c::MEMO_STAMPED, c::GROUPS_WHOLE, c::ALIAS_STAMPED].into_iter().enumerate() {
            // (Groups passed over whole leave the single entries little to ask.)
            let asked = modes[i] != Mode::Off && (i != 0 || modes[1] != Mode::On);
            assert!(counts[hits] > 0 || !asked, "{modes:?}: no hits of {i}");
        }
    }
}

/// (`DILIH_LIST_REUSE`) Lists reset with their containers kept do the same
/// draws the same way: the same changes of the list, the same steps queued,
/// the same descriptors in the same tables, with the quick ways off and on.
#[test]
fn a_reset_that_keeps_its_memory_does_the_same() {
    crate::live::set_for_test("DILIH_LIST_REUSE", Some("0"));
    let Some((old, _)) = run([Mode::Off; 3]) else {
        crate::live::set_for_test("DILIH_LIST_REUSE", None);
        return;
    };
    let old_quick = run([Mode::On; 3]).unwrap().0;
    crate::live::set_for_test("DILIH_LIST_REUSE", Some("1"));
    let kept = run([Mode::Off; 3]).unwrap().0;
    let kept_quick = run([Mode::On; 3]).unwrap().0;
    // (`DILIH_LIST_REUSE_MOST`) With the limit raised: only more room kept.
    crate::live::set_for_test("DILIH_LIST_REUSE_MOST", Some("65536"));
    let kept_more = run([Mode::On; 3]).unwrap().0;
    crate::live::set_for_test("DILIH_LIST_REUSE_MOST", None);
    // Changed in the middle: the first resets the old way, the later ones kept.
    crate::live::set_for_test("DILIH_LIST_REUSE", Some("0"));
    FLIP_AT_RESET.set(true);
    let flipped = run([Mode::Off; 3]).unwrap().0;
    FLIP_AT_RESET.set(false);
    crate::live::set_for_test("DILIH_LIST_REUSE", None);
    assert!(old.iter().any(|d| d.1 > 0) && old.iter().any(|d| !d.3.is_empty()));
    for (name, new, was) in [("kept", &kept, &old), ("kept, quick", &kept_quick, &old_quick), ("kept, more room", &kept_more, &old_quick), ("flipped", &flipped, &old)] {
        assert_eq!(new.len(), was.len(), "{name}");
        for (i, (n, o)) in new.iter().zip(was.iter()).enumerate() {
            assert_eq!(n, o, "{name}, call {i}");
        }
    }
}

/// (`DILIH_VIEW_REUSE`) Views copied from those the thread made for earlier
/// lists do the same draws the same way: the same changes of the list, the
/// same steps queued, the same descriptors in the same tables, through a host
/// copy replaced, an aliased texture's memory taken, descriptors written anew,
/// the next list and two resets; views are found, and `verify` finds none
/// that differs.
#[test]
fn views_copied_from_earlier_lists_are_the_ones_made() {
    let set = |value: Option<&str>| crate::live::set_for_test("DILIH_VIEW_REUSE", value);
    let counts = crate::descriptor::host::view_reuse::counts_here;
    set(Some("0"));
    let before = counts();
    let Some((old, _)) = run([Mode::Off; 3]) else {
        set(None);
        return;
    };
    assert_eq!(counts(), before, "off: nothing asked");
    let old_quick = run([Mode::On; 3]).unwrap().0;
    set(Some("1"));
    let before = counts();
    let on = run([Mode::Off; 3]).unwrap().0;
    let found = counts();
    assert!(found.0 > before.0 && found.1 > before.1, "on: {before:?} to {found:?}");
    let on_quick = run([Mode::On; 3]).unwrap().0;
    set(Some("verify"));
    let before = counts();
    let verified = run([Mode::Off; 3]).unwrap().0;
    let compared = counts();
    assert!(compared.0 > before.0, "verify: {before:?} to {compared:?}");
    assert_eq!(compared.2, 0, "verify: kept descriptors that were not the ones made anew");
    set(None);
    assert!(old.iter().any(|d| !d.3.is_empty()));
    for (name, new, was) in [("on", &on, &old), ("on, quick", &on_quick, &old_quick), ("verify", &verified, &old)] {
        assert_eq!(new.len(), was.len(), "{name}");
        for (i, (n, o)) in new.iter().zip(was.iter()).enumerate() {
            assert_eq!(n, o, "{name}, call {i}");
        }
    }
}

/// (`DILIH_PLACED_OFFSET`) Placed buffer views served from their copies' whole views do
/// the same draws: the same changes of the list, the same steps queued, as many
/// descriptors in the same tables (those served are other descriptors: the whole
/// views'); at `verify` the descriptors too, and no difference found.
#[test]
fn placed_views_served_from_whole_views_do_the_same_draws() {
    use crate::descriptor::host::placed_offset::{TEST_MODE, counts};
    let mode = |m: Option<u8>| TEST_MODE.with(|t| t.set(m));
    mode(Some(0));
    let Some((old, _)) = run([Mode::Off; 3]) else {
        mode(None);
        return;
    };
    let old_quick = run([Mode::On; 3]).unwrap().0;
    mode(Some(1));
    let before = counts();
    let on = run([Mode::Off; 3]).unwrap().0;
    let served = counts();
    assert!(served.0 > before.0, "on: {before:?} to {served:?}");
    let on_quick = run([Mode::On; 3]).unwrap().0;
    mode(Some(2));
    let before = counts();
    let verified = run([Mode::Off; 3]).unwrap().0;
    let checked = counts();
    assert!(checked.1 > before.1, "verify: {before:?} to {checked:?}");
    assert_eq!(checked.2, 0, "verify: placed words that give another address than the copy");
    mode(None);
    assert_eq!(verified, old, "verify");
    for (name, new, was) in [("on", &on, &old), ("on, quick", &on_quick, &old_quick)] {
        assert_eq!(new.len(), was.len(), "{name}");
        for (i, (n, o)) in new.iter().zip(was.iter()).enumerate() {
            assert_eq!((n.0, n.1, n.2, n.3.len()), (o.0, o.1, o.2, o.3.len()), "{name}, call {i}");
        }
    }
}

/// (`DILIH_TABLE_REPEAT_COUNT`) The count of rebuilt tables changes nothing:
/// the same changes of the list, the same steps queued, the same descriptors
/// in the same tables, with the quick ways off and on; and tables are counted.
#[test]
fn counting_rebuilt_tables_changes_nothing() {
    let set = |value: Option<&str>| crate::live::set_for_test("DILIH_TABLE_REPEAT_COUNT", value);
    set(Some("0"));
    let Some((old, _)) = run([Mode::Off; 3]) else {
        set(None);
        return;
    };
    let old_quick = run([Mode::On; 3]).unwrap().0;
    crate::tablerepeat::settle();
    let before = crate::tablerepeat::tables_counted();
    set(Some("1"));
    let counted = run([Mode::Off; 3]).unwrap().0;
    let counted_quick = run([Mode::On; 3]).unwrap().0;
    set(None);
    crate::tablerepeat::settle();
    // (At least three tables made afresh in each recording of the script, in two runs.)
    assert!(crate::tablerepeat::tables_counted() >= before + 12, "{before} to {}", crate::tablerepeat::tables_counted());
    assert!(old.iter().any(|d| !d.3.is_empty()));
    for (name, new, was) in [("counted", &counted, &old), ("counted, quick", &counted_quick, &old_quick)] {
        assert_eq!(new.len(), was.len(), "{name}");
        for (i, (n, o)) in new.iter().zip(was.iter()).enumerate() {
            assert_eq!(n, o, "{name}, call {i}");
        }
    }
}

thread_local! {
    /// [`run`] turns `DILIH_LIST_REUSE` on between its two resets.
    static FLIP_AT_RESET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A remembered entry is redone when its texture's host copy is another,
/// and the number of changes says so.
#[test]
fn a_host_copy_replaced_is_a_change() {
    if crate::host::host().is_none() {
        return;
    }
    let desc = [3u32, 0, 0, 0, 256, 0, 256, 0x9_0001, 98, 1, 0, 0x105, 0, 0];
    let texture = crate::resource::texture_at(memory(1 << 20), &desc).unwrap();
    crate::resource::want_level(texture, 2);
    let before = crate::resource::changes();
    let first = crate::resource::host_copy(texture).unwrap().serial;
    let made = crate::resource::changes();
    assert_ne!(made, before, "made");
    assert!(crate::resource::want_level(texture, 0));
    let taken = crate::resource::changes();
    assert_ne!(taken, made, "let go of");
    assert_ne!(crate::resource::host_copy(texture).unwrap().serial, first);
    assert_ne!(crate::resource::changes(), taken, "made again");
    let target = [3u32, 0, 0, 0, 64, 0, 64, 0x1_0001, 28, 1, 0, 0x105, 1, 0];
    let before = crate::resource::changes();
    crate::resource::texture_at(memory(1 << 16), &target).unwrap();
    assert_ne!(crate::resource::changes(), before, "a texture the host writes was made");
}

/// The folded hash tells apart what the entries of a run of tables differ in.
#[test]
fn entry_keys_hash_apart() {
    use std::hash::BuildHasher;
    let hasher = std::hash::BuildHasherDefault::<crate::host::AddressHash>::default();
    let mut seen = std::collections::HashSet::new();
    let mut n = 0;
    for slot in 0..4096u64 {
        for kind in [ResourceType::Srv, ResourceType::Uav] {
            for stores in [false, true] {
                // (As records are: a tag, two words, the rest what was there.)
                let key = EntryKey(0x2000_0000 + slot * 32, [0x4549_5676 | (slot % 7) << 32, 1 + slot % 3, 0, 0], kind, stores, 0);
                seen.insert(hasher.hash_one(key));
                n += 1;
            }
        }
    }
    assert_eq!(seen.len(), n);
    // The low bits (the map's place) are spread as well.
    let low: std::collections::HashSet<u64> = seen.iter().map(|h| h & 0x3fff).collect();
    assert!(low.len() > 9_500, "{} of 16384 places by 16384 keys", low.len());
}
