//! Less work where a list's tables are found as the list left them: three
//! switches, each off by default, each with `=verify`.
//!
//! - `DILIH_MEMO_STAMP=1`: a remembered table entry (`DILIH_TABLE_MEMO`) is
//!   asked whether its texture's host copy still is the one it saw
//!   ([`super::copy_stands`]) only when something may have changed that. The
//!   answer takes the texture's lock and four reference counts, on textures
//!   every recording thread reads.
//! - `DILIH_TABLE_GROUPS=1`: the entries a program reads through one table,
//!   all made readable before in the list with nothing changed since, are
//!   passed over together: one lookup and a comparison of their bytes
//!   ([`Groups`]), not a lookup an entry.
//! - `DILIH_ALIAS_STAMP=1`: whether a list's view shows an aliased texture
//!   (`DILIH_LIST_ALIAS_EXACT`: asked for each slot known ready, under the
//!   one lock of the textures the host writes) is asked only when that may
//!   have changed.
//!
//! **What "nothing changed" is.** A [`Stamp`]: the number of changes of host
//! copies and of the textures the host writes so far
//! (`crate::resource::changes`: counted under the lock of each change), and
//! the moment (`crate::host::moment`: a frame and a tenth of a second). It
//! is read before an answer is looked up and kept with it; while the stamp
//! now is the same, looking again would
//! - find the same host copy (none was made, replaced or let go),
//! - find the same answer about aliases (they depend on descriptions, which
//!   never change, and on the textures the host writes),
//! - note the same use: a texture's last use is kept as a moment, so a texture
//!   looked up at this moment is noted already (the sweeps that let idle
//!   copies go read it), and
//! - ask for the same level of a placed texture, which the host copy as it is
//!   was asked for already (`crate::resource::want_level`).
//!
//! The list's own changes are not the stamp's: entries and tables are still
//! known by the list's epoch, as they were. And what a table holds is compared
//! byte for byte (all 32 of each descriptor), not by a hash.
//!
//! `=verify` does the work the old way, whatever the stamp says, uses that
//! way's result, and counts where it differs while the stamp still stands
//! (BAD: must be 0; a change in between is a race, not a fault).

use std::cell::{Cell, RefCell};
use std::hash::BuildHasherDefault;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// When something was looked up.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Stamp {
    /// (From 1 on: the default is no stamp there is.)
    changes: u64,
    moment: u64,
}

impl Stamp {
    pub(crate) fn now() -> Stamp {
        Stamp { changes: crate::resource::changes(), moment: crate::host::moment() }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Mode {
    Off,
    On,
    Verify,
}

fn parse(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some("1") => Mode::On,
        Some("verify") => Mode::Verify,
        _ => Mode::Off,
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: the three switches on this thread (`None`: the environment).
    pub(super) static IN_TEST: Cell<Option<[Mode; 3]>> = const { Cell::new(None) };
}

/// The three switches, live (`crate::live`, 2026-12-03): each read per
/// entry, table or slot as it is gone through. A flip in the middle of a list
/// is no harm: every answer kept is checked at its use against the list's
/// epoch and the stamp (and a group against its bytes), whichever mode kept
/// it, and a mode only decides whether answers are kept and used.
static SWITCHES: [crate::live::Switch; 3] = [
    crate::live::Switch::new("DILIH_MEMO_STAMP", read_mode),
    crate::live::Switch::new("DILIH_TABLE_GROUPS", read_mode),
    crate::live::Switch::new("DILIH_ALIAS_STAMP", read_mode),
];

fn read_mode(value: Option<&str>) -> u64 {
    parse(value) as u64
}

fn modes() -> [Mode; 3] {
    #[cfg(test)]
    if let Some(modes) = IN_TEST.get() {
        return modes;
    }
    std::array::from_fn(|i| match SWITCHES[i].get() {
        1 => Mode::On,
        2 => Mode::Verify,
        _ => Mode::Off,
    })
}

/// `DILIH_MEMO_STAMP` (with `DILIH_TABLE_MEMO` or `DILIH_TABLE_SAME`).
#[inline]
pub(super) fn memo_stamp() -> Mode {
    modes()[0]
}

/// `DILIH_TABLE_GROUPS` (with `DILIH_TABLE_MEMO=1` only).
#[inline]
pub(super) fn table_groups() -> Mode {
    if super::table_memo() == 1 { modes()[1] } else { Mode::Off }
}

/// `DILIH_ALIAS_STAMP` (with `DILIH_LIST_ALIAS_EXACT=1`).
#[inline]
pub(super) fn alias_stamp() -> Mode {
    modes()[2]
}

// ---- the groups ----

/// A table's entries as one program reads them: the table's address, which
/// entries and how ([`shape_of`]), whether the program stores, and the depth
/// target the draw tests (what `super::readable` goes by).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) struct GroupKey {
    pub(super) table: u64,
    pub(super) shape: u32,
    pub(super) stores: bool,
    pub(super) tested: usize,
}

struct Known {
    /// The entries' descriptors, from here on in [`Groups::bytes`].
    first: usize,
    n: usize,
    epoch: u64,
    stamp: Stamp,
    /// One of them reads the depth target the draw tests.
    depth: bool,
}

/// The groups a list found all readable with nothing left to do.
#[derive(Default)]
pub(super) struct Groups {
    known: std::collections::HashMap<GroupKey, Known, BuildHasherDefault<crate::host::AddressHash>>,
    bytes: Vec<[u64; 4]>,
}

/// Bytes past which a list's groups are forgotten (2 MB).
const MOST: usize = 1 << 16;

impl Groups {
    /// Whether the group was all readable at `epoch` and `stamp` with these
    /// descriptors: then whether one reads the tested depth target.
    #[inline]
    pub(super) fn look(&self, key: &GroupKey, epoch: u64, stamp: Stamp, mut now: impl Iterator<Item = [u64; 4]>) -> Option<bool> {
        let known = self.known.get(key)?;
        if known.epoch != epoch || known.stamp != stamp {
            return None;
        }
        let was = &self.bytes[known.first..known.first + known.n];
        let same = was.iter().all(|w| now.next().is_some_and(|n| n == *w)) && now.next().is_none();
        same.then_some(known.depth)
    }

    /// The group's entries, with the descriptors `bytes` each was taken with,
    /// are all readable at `epoch`, as looked up at `stamp` or since.
    pub(super) fn note(&mut self, key: GroupKey, epoch: u64, stamp: Stamp, depth: bool, bytes: &[[u64; 4]]) {
        if self.bytes.len() + bytes.len() > MOST {
            self.clear();
        }
        let n = bytes.len();
        let first = match self.known.get(&key) {
            Some(known) if known.n == n => known.first,
            _ => {
                self.bytes.resize(self.bytes.len() + n, [0; 4]);
                self.bytes.len() - n
            }
        };
        self.bytes[first..first + n].copy_from_slice(bytes);
        self.known.insert(key, Known { first, n, epoch, stamp, depth });
    }

    pub(super) fn clear(&mut self) {
        self.known.clear();
        self.bytes.clear();
    }
}

/// A number for a list of entries (where each is in the table, how it is
/// read), the same for the same list: the same entries read by another
/// program are the same work.
pub(super) fn shape_of(entries: impl Iterator<Item = (u32, dilih_shader::ResourceType)>) -> u32 {
    static SHAPES: std::sync::Mutex<std::collections::BTreeMap<Vec<(u32, u32)>, u32>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());
    use dilih_shader::ResourceType as T;
    let kind = |kind: T| match kind {
        T::Srv => 0,
        T::Sampler => 1,
        T::Cbv => 2,
        T::Uav => 3,
        T::Other(n) => 4 + u32::from(n),
    };
    let entries: Vec<(u32, u32)> = entries.map(|(at, k)| (at, kind(k))).collect();
    let mut shapes = SHAPES.lock().unwrap_or_else(|e| e.into_inner());
    let next = shapes.len() as u32;
    *shapes.entry(entries).or_insert(next)
}

// ---- counts ----

pub(super) mod c {
    /// Remembered entries that stand by the stamp, and looked up as before;
    /// verify: by the stamp, but not by a look.
    pub(crate) const MEMO_STAMPED: usize = 0;
    pub(crate) const MEMO_LOOKED: usize = 1;
    pub(crate) const MEMO_BAD: usize = 2;
    /// Groups asked about, passed over whole, their entries; verify: passed
    /// over where an entry was not.
    pub(crate) const GROUPS: usize = 3;
    pub(crate) const GROUPS_WHOLE: usize = 4;
    pub(crate) const GROUPS_ENTRIES: usize = 5;
    pub(crate) const GROUPS_BAD: usize = 6;
    /// Views known to show no aliased texture by the stamp, and looked up;
    /// verify: by the stamp, but not by a look.
    pub(crate) const ALIAS_STAMPED: usize = 7;
    pub(crate) const ALIAS_LOOKED: usize = 8;
    pub(crate) const ALIAS_BAD: usize = 9;
    /// Verify: differences with a change in between.
    pub(crate) const RACED: usize = 10;
    /// One in 64 timed, nanoseconds and how many: a copy looked up, a
    /// group's entries passed over one by one, a group passed over whole, an
    /// alias looked up.
    pub(crate) const T_COPY: usize = 11;
    pub(crate) const T_ENTRIES: usize = 13;
    pub(crate) const T_WHOLE: usize = 15;
    pub(crate) const T_ALIAS: usize = 17;
    pub(crate) const COUNTS: usize = 19;
}

static ALL: [AtomicU64; c::COUNTS] = [const { AtomicU64::new(0) }; c::COUNTS];

thread_local! {
    static HERE: RefCell<([u64; c::COUNTS], u32)> = const { RefCell::new(([0; c::COUNTS], 0)) };
    static TICK: Cell<u32> = const { Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// Tests: this thread's counts since it began.
    pub(super) static SEEN: RefCell<[u64; c::COUNTS]> = const { RefCell::new([0; c::COUNTS]) };
}

pub(super) fn count(i: usize, n: u64) {
    #[cfg(test)]
    SEEN.with_borrow_mut(|seen| seen[i] += n);
    HERE.with_borrow_mut(|(counts, adds)| {
        counts[i] += n;
        *adds += 1;
        if *adds >= 4096 {
            *adds = 0;
            for (all, here) in ALL.iter().zip(counts.iter_mut()) {
                all.fetch_add(std::mem::take(here), Relaxed);
            }
        }
    });
}

/// One in 64 of what asks is timed ([`timed`]).
#[inline]
pub(super) fn began() -> Option<std::time::Instant> {
    let n = TICK.get().wrapping_add(1);
    TICK.set(n);
    n.is_multiple_of(64).then(std::time::Instant::now)
}

pub(super) fn timed(i: usize, began: Option<std::time::Instant>) {
    if let Some(began) = began {
        count(i, began.elapsed().as_nanos() as u64);
        count(i + 1, 1);
    }
}

/// Verify: `what` differed from what the stamp said, with `stamp` still now
/// or not.
pub(super) fn differed(i: usize, stamp: Stamp, what: std::fmt::Arguments<'_>) {
    if Stamp::now() != stamp {
        return count(c::RACED, 1);
    }
    count(i, 1);
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) < 30 {
        tracing::warn!("tables taken as known (verify): {what} (BAD: the switch would have left it as it was)");
    }
}

/// For the frame lines.
pub(crate) fn line(frames: f64) {
    if modes() == [Mode::Off; 3] {
        return;
    }
    let v: [f64; c::COUNTS] = std::array::from_fn(|i| ALL[i].swap(0, Relaxed) as f64);
    let per = |i: usize| v[i] / frames.max(1.0);
    let ns = |i: usize| if v[i + 1] > 0.0 { v[i] / v[i + 1] } else { 0.0 };
    let saved = |n: f64, was: f64, is: f64| n * (was - is).max(0.0) / 1e6;
    let [copy, entries, whole, alias] = [c::T_COPY, c::T_ENTRIES, c::T_WHOLE, c::T_ALIAS].map(ns);
    let [memo, groups, aliases] = modes();
    tracing::info!(
        "tables taken as known per frame, all recording threads: \
         entries' host copies (DILIH_MEMO_STAMP {memo:?}): {:.0} stand by the stamp, {:.0} looked up in {copy:.0} ns each, about {:.2} ms saved; \
         entries of a table together (DILIH_TABLE_GROUPS {groups:?}): {:.0} groups, {:.0} passed over whole with {:.0} entries, \
         one by one {entries:.0} ns a group, whole {whole:.0} ns, about {:.2} ms saved; \
         aliased views (DILIH_ALIAS_STAMP {aliases:?}): {:.0} by the stamp, {:.0} looked up in {alias:.0} ns each, about {:.2} ms saved; \
         verify, differences (must be 0): {:.0}, {:.0}, {:.0}; with a change in between {:.0}",
        per(c::MEMO_STAMPED),
        per(c::MEMO_LOOKED),
        saved(per(c::MEMO_STAMPED), copy, 0.0),
        per(c::GROUPS),
        per(c::GROUPS_WHOLE),
        per(c::GROUPS_ENTRIES),
        saved(per(c::GROUPS_WHOLE), entries, whole),
        per(c::ALIAS_STAMPED),
        per(c::ALIAS_LOOKED),
        saved(per(c::ALIAS_STAMPED), alias, 0.0),
        v[c::MEMO_BAD],
        v[c::GROUPS_BAD],
        v[c::ALIAS_BAD],
        v[c::RACED],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use dilih_shader::ResourceType;

    #[test]
    fn the_switches_are_off_unless_asked() {
        assert_eq!(parse(None), Mode::Off);
        assert_eq!(parse(Some("")), Mode::Off);
        assert_eq!(parse(Some("0")), Mode::Off);
        assert_eq!(parse(Some("2")), Mode::Off);
        assert_eq!(parse(Some(" 1 ")), Mode::On);
        assert_eq!(parse(Some("verify")), Mode::Verify);
    }

    #[test]
    fn shapes_are_numbered_by_what_they_hold() {
        let srv = |at| (at, ResourceType::Srv);
        let a = shape_of([srv(0), srv(8)].into_iter());
        assert_eq!(a, shape_of([srv(0), srv(8)].into_iter()));
        for other in [vec![srv(0)], vec![srv(8), srv(0)], vec![srv(0), (8, ResourceType::Uav)], vec![srv(0), (8, ResourceType::Other(0))]] {
            assert_ne!(a, shape_of(other.into_iter()));
        }
    }

    /// A group is known only by the same table, entries, reader, epoch, stamp
    /// and every byte of every descriptor.
    #[test]
    fn a_group_is_known_by_everything_it_was_noted_with() {
        let stamp = Stamp { changes: 5, moment: 7 };
        let key = GroupKey { table: 0x1000, shape: 3, stores: false, tested: 0 };
        let bytes = [[1, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12]];
        let mut groups = Groups::default();
        let look = |g: &Groups, key: &GroupKey, epoch, stamp, bytes: &[[u64; 4]]| g.look(key, epoch, stamp, bytes.iter().copied());
        assert_eq!(look(&groups, &key, 9, stamp, &bytes), None);
        groups.note(key, 9, stamp, true, &bytes);
        assert_eq!(look(&groups, &key, 9, stamp, &bytes), Some(true));
        assert_eq!(look(&groups, &key, 10, stamp, &bytes), None, "the list changed");
        assert_eq!(look(&groups, &key, 9, Stamp { changes: 6, moment: 7 }, &bytes), None, "a host copy changed");
        assert_eq!(look(&groups, &key, 9, Stamp { changes: 5, moment: 8 }, &bytes), None, "another moment");
        assert_eq!(look(&groups, &key, 9, Stamp::default(), &bytes), None);
        for other in [
            GroupKey { table: 0x1020, ..key },
            GroupKey { shape: 4, ..key },
            GroupKey { stores: true, ..key },
            GroupKey { tested: 8, ..key },
        ] {
            assert_eq!(look(&groups, &other, 9, stamp, &bytes), None);
        }
        for k in 0..3 {
            for w in 0..4 {
                let mut changed = bytes;
                changed[k][w] ^= 1 << 63;
                assert_eq!(look(&groups, &key, 9, stamp, &changed), None, "descriptor {k} word {w}");
            }
        }
        assert_eq!(look(&groups, &key, 9, stamp, &bytes[..2]), None, "fewer");
        // Noted again in its place; others beside it stay.
        let next = GroupKey { table: 0x2000, ..key };
        groups.note(next, 9, stamp, false, &bytes[1..]);
        let mut changed = bytes;
        changed[2][3] = 0;
        groups.note(key, 12, stamp, false, &changed);
        assert_eq!(look(&groups, &key, 12, stamp, &changed), Some(false));
        assert_eq!(look(&groups, &next, 9, stamp, &bytes[1..]), Some(false));
        assert_eq!(groups.bytes.len(), 5, "in place");
        groups.clear();
        assert_eq!(look(&groups, &key, 12, stamp, &changed), None);
    }

    /// Past its most it begins anew and goes on being right.
    #[test]
    fn groups_past_the_most_begin_anew() {
        let stamp = Stamp { changes: 1, moment: 1 };
        let mut groups = Groups::default();
        for t in 0..(MOST as u64 / 8 + 10) {
            let key = GroupKey { table: t * 32, shape: 0, stores: false, tested: 0 };
            let bytes = [[t; 4]; 8];
            groups.note(key, 1, stamp, false, &bytes);
            assert_eq!(groups.look(&key, 1, stamp, bytes.into_iter()), Some(false));
        }
        assert!(groups.bytes.len() <= MOST);
    }
}
