//! (`DILIH_SMALL_WHEN_FULL`, off) A texture picked by index that finds the card
//! with no room (`super::room`) waits: its slot shows nothing, or what it showed
//! before. With the switch it gets a host copy of its small levels only (256 KiB
//! of console layout unless the switch says other KiB), shown blurred, as a
//! texture streamer shows a texture before its large levels are in; and it
//! grows back to the levels its views ask for once the card has room
//! ([`grow_small`]). A stand-in while the card is full, never a cut in normal
//! play: with room nothing is made small.
//!
//! Port of foxhound 2d7cd66 (itself VIctory-NVIDIA 38b983ea), GPL-3.0, onto
//! DILIH's held levels (`super::held_only`): the copy is the held-levels copy
//! from a later base level, the views are cut to it by
//! `crate::descriptor::host` `from_base`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{BUFFER, Resource, ResourceDesc, This};

/// The switch: 0 off; `1` on with 256 KiB copies; another number, the KiB
/// (16 at least). Read at each texture that waits: a change takes the next.
static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_SMALL_WHEN_FULL", kib);

fn kib(text: Option<&str>) -> u64 {
    match crate::live::number(text) {
        0 => 0,
        1 => 256,
        n => n.max(16),
    }
}

/// Stand-ins a pass makes at most (each 256 KiB by default).
const PER_PASS: u64 = 512;
/// Whole console layouts a pass with room lets grow back at most.
pub(crate) const GROW_PER_PASS: u64 = 64 << 20;

/// The switch's KiB a small copy may take (0: off, or levels are not held).
pub(crate) fn small_when_full() -> u64 {
    if super::held_only() { SWITCH.get() } else { 0 }
}

/// Textures made small, oldest first, for [`grow_small`].
static SMALL: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Since the start: made small; grown back; gone before they grew; made
/// whole for being small enough already.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// [`COUNTS`] and the textures waiting to grow, for `crate::residency::line`.
pub(crate) fn small_counts() -> [u64; 5] {
    let [made, grown, gone, whole] = COUNTS.each_ref().map(|n| n.load(Relaxed));
    [made, grown, gone, whole, small_list().len() as u64]
}

fn small_list() -> std::sync::MutexGuard<'static, Vec<usize>> {
    SMALL.lock().unwrap_or_else(|e| e.into_inner())
}

/// The level a small copy of a texture described by `desc` begins at: the
/// first whose levels from it on take at most `most` bytes of the console
/// layout, as the host can have it as level 0 (`super::base_level`); 0: it
/// cannot be cut (one level, not 2D, an XOR layout ...).
pub(super) fn small_base(desc: &ResourceDesc, most: u64) -> u32 {
    let levels = u32::from(desc.mip_levels);
    if levels <= 1 {
        return 0;
    }
    let Some(t) = super::texture_layout(desc).filter(|t| t.planes.len() == 1) else {
        return 0;
    };
    let layout = &t.planes[0].layout;
    let first = (1..levels).find(|&l| layout.bytes_from(super::read_from(layout, l)) <= most).unwrap_or(levels - 1);
    super::base_level(desc, first)
}

/// Whether the card may still take small copies while it has no room for whole
/// ones: in use, less the texture blocks' free part (a small copy is cut from
/// those first), under 97 % of its budget (past it the system moves the card's
/// memory into the PC's).
fn small_room(memory: Option<[u64; 4]>) -> bool {
    match memory {
        Some([budget, used, ..]) => used.saturating_sub(crate::pool::texture_room()) < budget / 100 * 97,
        None => true,
    }
}

/// The texture pass found no room for the texture of a slot (`view`, asked
/// only with the switch on): whether it goes on with a stand-in of the
/// texture's small levels ([`make_small`]) rather than wait. New copies at
/// most [`PER_PASS`] a frame, all threads' passes together, and while the card
/// is under 97 % ([`small_room`]); a texture made small already, or with a
/// copy, is shown at any count (a slot handed back by the pass beside the
/// lists comes here again with a list). The slot then goes the pass's usual
/// way: without a list, an upload is handed back to the lists.
pub(crate) fn stand_in(view: impl FnOnce() -> Option<crate::descriptor::View>, memory: Option<[u64; 4]>) -> bool {
    use crate::descriptor::View;
    if small_when_full() == 0 {
        return false;
    }
    static PASS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    let frame = crate::frame::current();
    if PASS[0].swap(frame, Relaxed) != frame {
        PASS[1].store(0, Relaxed);
    }
    let new_ok = PASS[1].load(Relaxed) < PER_PASS && small_room(memory);
    let texture = match view() {
        Some(View::Shader(object, _)) => Some(object as This),
        Some(View::Placed(false, resource, desc)) if resource[0] != BUFFER => {
            super::texture_at(u64::from(desc[10]) | u64::from(desc[11]) << 32, &resource)
        }
        _ => None,
    };
    let (shown, new) = texture.map_or((false, false), |t| make_small(t, new_ok));
    PASS[1].fetch_add(u64::from(new), Relaxed);
    shown
}

/// Title texture `this` gets a host copy of its small levels only, grown at
/// room ([`grow_small`]). False if it cannot be (not a placed 2D texture the
/// title fills with several levels, an alias, refused; or a new copy is
/// needed and not `new_ok`): it waits as before. Whether its slot is shown,
/// and whether that takes a new copy.
fn make_small(this: This, new_ok: bool) -> (bool, bool) {
    const NO: (bool, bool) = (false, false);
    let most = small_when_full() << 10;
    if this.is_null() || most == 0 {
        return NO;
    }
    let r = super::resource(this);
    if r.desc.dimension == BUFFER || !super::fills(&r.desc) || !r.host.placed.load(Relaxed) || super::alias_of(this).is_some() {
        return NO;
    }
    if r.host.small.load(Relaxed) != 0 {
        return (true, false);
    }
    let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
    // A copy already (another slot's view of it): the slot shows that one,
    // which takes no more of the card. One without all its levels is marked
    // small, so that this slot's view does not replace it now
    // (`super::want_level`).
    let (base, new) = match made.as_ref() {
        Some((host, _)) if host.base == 0 => return (true, false),
        Some((host, _)) => (host.base, false),
        None if !new_ok || super::refused(r) => return NO,
        None => (small_base(&r.desc, most), true),
    };
    if base == 0 {
        drop(made);
        // No smaller level to start at, but small whole: as cheap as a stand-in.
        let small_whole = super::footprint(&r.desc).is_some_and(|f| f.size <= most);
        COUNTS[3].fetch_add(u64::from(small_whole), Relaxed);
        return (small_whole, small_whole);
    }
    r.host.small.store(base, Relaxed);
    drop(made);
    small_list().push(this as usize);
    COUNTS[0].fetch_add(1, Relaxed);
    (true, new)
}

/// With room again: textures made small get the levels their views ask for,
/// the oldest first, up to `most` bytes of their whole layouts a call. A small
/// copy is replaced as by `super::want_level` (made at the next pass; its slots
/// show the small one until that upload has run); one not made yet only loses
/// its mark. Runs whether the switch is on or not, so all grow back.
pub(crate) fn grow_small(most: u64) {
    let list = std::mem::take(&mut *small_list());
    if list.is_empty() {
        return;
    }
    // (Not waited for: the sweep holds the table a while.)
    let all = match super::TEXTURES.try_lock() {
        Ok(all) => all,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            small_list().extend(list);
            return;
        }
    };
    let (mut keep, mut bytes) = (Vec::new(), 0u64);
    for at in list {
        if !all.contains(&at) {
            COUNTS[2].fetch_add(1, Relaxed);
            continue;
        }
        // SAFETY: in the table, under its lock: a texture leaves it before it is freed.
        let r = unsafe { &*(at as *const Resource) };
        let Some(mut made) = (bytes < most).then(|| r.host.made.try_lock()).flatten() else {
            keep.push(at);
            continue;
        };
        r.host.small.store(0, Relaxed);
        COUNTS[1].fetch_add(1, Relaxed);
        let asked = r.host.wanted.load(Relaxed);
        let first = if asked == u32::MAX { 0 } else { asked };
        if made.as_ref().is_some_and(|(host, _)| host.base > super::base_level(&r.desc, first).max(super::mip_drop_base(&r.desc))) {
            super::replace_copy(at as This, r, &mut made);
            drop(made);
            // Its slots are due at the next pass (its first byte alone: the
            // title packs other textures where its larger levels would be).
            crate::descriptor::host::remapped(r.data() as usize, 1);
        }
        bytes += super::footprint(&r.desc).map_or(0, |f| f.size);
    }
    drop(all);
    small_list().extend(keep);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2048x2048 BC7 chain within 256 KiB starts at a 256x256 level or
    /// smaller, one the host can begin at; less room, a smaller copy; one
    /// level is not cut. The switch's value is KiB.
    #[test]
    fn a_small_copy_keeps_only_the_small_levels() {
        let bc7 = |side: u64, mips: u16| ResourceDesc {
            dimension: 3,
            width: side,
            height: side as u32,
            format: 98,
            mip_levels: mips,
            alignment: 0,
            depth_or_array_size: 1,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: 0,
        };
        let desc = bc7(2048, 12);
        let base = small_base(&desc, 256 << 10);
        assert!((3..12).contains(&base), "base {base}");
        assert_eq!(base, super::super::base_level(&desc, base));
        let layout = &super::super::texture_layout(&desc).expect("a console layout").planes[0].layout;
        assert!(layout.bytes_from(super::super::read_from(layout, base)) <= 256 << 10);
        assert!(small_base(&desc, 64 << 10) >= base);
        assert_eq!(small_base(&bc7(2048, 1), 256 << 10), 0);
        assert_eq!([kib(None), kib(Some("0")), kib(Some("1")), kib(Some("4")), kib(Some("512"))], [0, 0, 256, 16, 512]);
    }

    /// On a card: a texture made small has a copy from its small base, which
    /// a view of its level 0 does not replace; grown, it gets all its levels.
    #[test]
    fn a_stand_in_keeps_small_until_it_grows() {
        use super::super::{host_copy, placed_bytes, texture_at, want_level};
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        if crate::host::host().is_none() || !super::super::held_only() {
            return;
        }
        // 1024x1024 BC7, eleven levels.
        let desc = [3u32, 0, 0, 0, 1024, 0, 1024, 0xB_0001, 98, 1, 0, 0x105, 0, 0];
        let whole = placed_bytes(&desc).unwrap();
        // SAFETY: memory of our own that stays.
        let at = unsafe { VirtualAlloc(std::ptr::null(), whole as usize, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        let texture = texture_at(at as u64, &desc).unwrap();
        crate::live::set_for_test("DILIH_SMALL_WHEN_FULL", Some("1"));
        let made = make_small(texture, false) == (false, false) && make_small(texture, true) == (true, true) && make_small(texture, false) == (true, false);
        crate::live::set_for_test("DILIH_SMALL_WHEN_FULL", None);
        assert!(made);
        let small = host_copy(texture).unwrap();
        assert!(small.base > 0, "a small copy");
        assert!(!want_level(texture, 0), "kept small until it grows");
        assert_eq!(host_copy(texture).unwrap().serial, small.serial);
        grow_small(u64::MAX);
        let grown = host_copy(texture).unwrap();
        assert!(grown.serial != small.serial && grown.base < small.base, "{} after {}", grown.base, small.base);
    }

    #[test]
    fn small_copies_stop_at_97_percent_of_the_budget() {
        let free = crate::pool::texture_room();
        assert!(small_room(None));
        assert!(small_room(Some([100 << 20, (96 << 20) + free, 0, 0])));
        assert!(!small_room(Some([100 << 20, (97 << 20) + free, 0, 0])));
    }
}
