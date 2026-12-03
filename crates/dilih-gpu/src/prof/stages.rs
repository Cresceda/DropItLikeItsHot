//! Our spans by name: the CSV's stage columns, and (with `tracy`) each name's
//! Tracy source location, found from the name's address in a table that is
//! never locked (spans are made on many threads, thousands a frame).
//!
//! A span's time goes to the column of its name if the name is one of
//! [`STAGES`] (inclusive of the spans inside it, summed over threads); the
//! time of other spans is only Tracy's.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};

/// The stages with a CSV column each, in the columns' order: the submitting
/// thread's stages (`submit: …`, the `stage.next` calls of
/// `crate::host`), those of the sending and landing work, and some single
/// pieces of work worth a column. A test checks that every
/// `submit: `/`sending: `/`landing: ` span of `host.rs` is here.
pub const STAGES: &[&str] = &[
    "submit: the submission lock",
    "submit: steps given to the card",
    "submit: waiting for flights it reads from",
    "submit: the sweep",
    "submit: gathering what to ask about",
    "submit: asking the write watch",
    "submit: title bytes under flights' writes",
    "submit: refreshes ahead of writes",
    "submit: the lists' steps",
    "submit: the last refreshes",
    "submit: snapshots",
    "submit: copies in the card's memory",
    "submit: waiting for the heaps' records",
    "submit: sending",
    "submit: noting what is in the air",
    "submit: copying back",
    "sending: copies in the card's memory",
    "sending: waiting for the heaps' records",
    "sending: the slots steps on the card fill",
    "sending: the lists",
    "landing: fetching pieces",
    "landing: merging fetched pieces",
    "landing: what is to be looked through",
    "landing: copies in the card's memory",
    "landing: looking through copies, beside the fetch",
    "landing: copies in the PC's memory",
    "landing: ranges done with",
    "landing: read-backs, telling the title",
    "landing: the rest",
    "relay: a landing",
    "list translation: a recording",
    "heap mirror: a pass ahead",
    "the heap pass: begun, or done here",
    "write watch: an ask",
    "a texture's refresh",
    "textures brought up to date",
    "refreshes of copies",
    "pipeline compile",
    "the title's ExecuteCommandLists",
    "the title's Present",
    "the host's Present",
    "the title's frame wait",
];

const N: usize = STAGES.len();

/// Nanoseconds per stage since the last [`take`].
static NS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

/// Places for names (some 60 are used).
const SLOTS: usize = 1024;

struct Entry {
    /// [`key`] of the name; 0: free.
    key: AtomicU64,
    /// 0 not looked up yet, 1 no column, else the column plus 2.
    column: AtomicU32,
    /// The name's Tracy source location (leaked; null: not made yet).
    #[cfg(feature = "tracy")]
    location: std::sync::atomic::AtomicPtr<std::ffi::c_void>,
}

static TABLE: [Entry; SLOTS] = [const {
    Entry {
        key: AtomicU64::new(0),
        column: AtomicU32::new(0),
        #[cfg(feature = "tracy")]
        location: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
    }
}; SLOTS];

/// A name's address and length in one word (addresses are below 2^47, a
/// name shorter than 2^16), never 0.
fn key(name: &'static str) -> u64 {
    (name.as_ptr() as u64) ^ ((name.len() as u64) << 48)
}

/// The table's place for `name`; `None` when the table is full.
fn entry(name: &'static str) -> Option<&'static Entry> {
    let k = key(name);
    let mut i = (k.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as usize & (SLOTS - 1);
    for _ in 0..SLOTS {
        let e = &TABLE[i];
        match e.key.load(Acquire) {
            there if there == k => return Some(e),
            0 => match e.key.compare_exchange(0, k, AcqRel, Acquire) {
                Ok(_) => return Some(e),
                Err(there) if there == k => return Some(e),
                Err(_) => {}
            },
            _ => {}
        }
        i = (i + 1) & (SLOTS - 1);
    }
    None
}

/// The column of a stage named `name`, by its text.
pub fn find(name: &str) -> Option<usize> {
    STAGES.iter().position(|s| *s == name)
}

/// The column of the span named `name`, if it has one.
pub fn column(name: &'static str) -> Option<usize> {
    let Some(e) = entry(name) else {
        return find(name);
    };
    match e.column.load(Relaxed) {
        0 => {
            let found = find(name);
            e.column.store(found.map_or(1, |c| c as u32 + 2), Relaxed);
            found
        }
        1 => None,
        c => Some(c as usize - 2),
    }
}

/// A span named `name` took `ns`.
#[inline]
pub fn add(name: &'static str, ns: u64) {
    if let Some(c) = column(name) {
        NS[c].fetch_add(ns, Relaxed);
    }
}

/// Each stage's nanoseconds since the last call.
pub fn take() -> [u64; N] {
    std::array::from_fn(|i| NS[i].swap(0, Relaxed))
}

/// The Tracy location of the span named `name`, made by `make` the first
/// time (null when the table is full: no zone).
#[cfg(feature = "tracy")]
pub(super) fn location(name: &'static str, make: impl FnOnce() -> *mut std::ffi::c_void) -> *mut std::ffi::c_void {
    let Some(e) = entry(name) else {
        return std::ptr::null_mut();
    };
    let there = e.location.load(Acquire);
    if !there.is_null() {
        return there;
    }
    let made = make();
    match e.location.compare_exchange(std::ptr::null_mut(), made, AcqRel, Acquire) {
        Ok(_) => made,
        // Another thread made one first (this one is leaked).
        Err(there) => there,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stage_finds_its_column_and_others_have_none() {
        assert_eq!(column("submit: the sweep"), Some(3));
        // Again, from the table.
        assert_eq!(column("submit: the sweep"), Some(3));
        assert_eq!(column("not a stage of ours"), None);
        assert_eq!(column("not a stage of ours"), None);
        // A name that begins another's is a name of its own.
        let whole: &'static str = "submit: the lists' steps";
        let head: &'static str = &whole[..17];
        assert_eq!(head, "submit: the lists");
        assert_eq!(column(whole), Some(8));
        assert_eq!(column(head), None);
    }

    #[test]
    fn times_add_up_per_stage_until_taken() {
        let name: &'static str = "the title's frame wait";
        let c = find(name).unwrap();
        take();
        add(name, 1_000);
        add(name, 2_500);
        add("not a stage either", 7);
        let taken = take();
        assert_eq!(taken[c], 3_500);
        assert_eq!(take()[c], 0);
    }

    #[test]
    fn every_stage_of_the_submitting_sending_and_landing_work_has_a_column() {
        let source = include_str!("../host.rs");
        let mut missing = Vec::new();
        for opener in ["span(\"", "next(\""] {
            for (at, _) in source.match_indices(opener) {
                let rest = &source[at + opener.len()..];
                let Some(end) = rest.find('"') else { continue };
                let name = &rest[..end];
                if ["submit: ", "sending: ", "landing: "].iter().any(|p| name.starts_with(p)) && find(name).is_none() {
                    missing.push(name.to_owned());
                }
            }
        }
        assert!(missing.is_empty(), "stages without a CSV column: {missing:?}");
    }

    #[test]
    fn stage_names_are_unique() {
        for (i, s) in STAGES.iter().enumerate() {
            assert_eq!(find(s), Some(i), "{s} is listed twice");
        }
    }
}
