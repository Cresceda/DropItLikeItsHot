//! A title texture's host copy behind its lock, and a number that says when
//! any texture's host copy, or the textures the host writes
//! (`super::TARGETS_AT`), last changed.
//!
//! The recording threads ask "is that texture's host copy still the one this
//! list saw?" and "does a texture the host writes lie where this one does?"
//! some hundred thousand times a frame, each time under a lock that other
//! recording threads ask for at the same time (the textures every draw
//! reads are the same few), and nearly always for the answer they had before.
//! [`changes`] answers for all of them at once: while it is what it was before
//! an answer was looked up, the answer stands. `crate::draw::quick` uses it.
//!
//! A change is counted inside the lock it is made under, after it is made:
//! who reads the number first and looks under the lock then never keeps an
//! answer older than the number says. [`MadeCell`] leaves no way to
//! change a copy without counting it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::Made;

/// On a cache line of its own: read for every entry of every table.
#[repr(align(128))]
struct Counted(AtomicU64);

static CHANGES: Counted = Counted(AtomicU64::new(1));

/// How often a title texture's host copy or `super::TARGETS_AT` changed.
pub(crate) fn changes() -> u64 {
    CHANGES.0.load(Ordering::Acquire)
}

/// One changed (called under its lock, after the change).
pub(super) fn changed() {
    CHANGES.0.fetch_add(1, Ordering::AcqRel);
}

/// `super::Hosted::made`: a mutex whose guard counts a change when it goes.
#[derive(Default)]
pub(super) struct MadeCell(Mutex<Option<Made>>);

impl MadeCell {
    pub(super) fn lock(&self) -> Result<MadeGuard<'_>, PoisonError<MadeGuard<'_>>> {
        match self.0.lock() {
            Ok(guard) => Ok(MadeGuard::new(guard)),
            Err(e) => Err(PoisonError::new(MadeGuard::new(e.into_inner()))),
        }
    }

    /// `None`: another thread has it (or left it poisoned).
    pub(super) fn try_lock(&self) -> Option<MadeGuard<'_>> {
        self.0.try_lock().ok().map(MadeGuard::new)
    }

    /// What it holds, taken out by its last owner.
    pub(super) fn take_last(&mut self) -> Option<Made> {
        let made = self.0.get_mut().unwrap_or_else(PoisonError::into_inner).take();
        if made.is_some() {
            changed();
        }
        made
    }
}

/// The host copy and its twin, as numbers.
fn id(made: &Option<Made>) -> (usize, usize) {
    made.as_ref().map_or((0, 0), |(host, twin)| {
        (Arc::as_ptr(host) as usize, twin.as_ref().map_or(0, |t| Arc::as_ptr(t) as usize))
    })
}

pub(super) struct MadeGuard<'a> {
    guard: MutexGuard<'a, Option<Made>>,
    /// Asked for changing ([`std::ops::DerefMut`]): what it was then.
    was: Option<(usize, usize)>,
}

impl<'a> MadeGuard<'a> {
    fn new(guard: MutexGuard<'a, Option<Made>>) -> Self {
        MadeGuard { guard, was: None }
    }
}

impl std::ops::Deref for MadeGuard<'_> {
    type Target = Option<Made>;
    fn deref(&self) -> &Option<Made> {
        &self.guard
    }
}

impl std::ops::DerefMut for MadeGuard<'_> {
    fn deref_mut(&mut self) -> &mut Option<Made> {
        if self.was.is_none() {
            self.was = Some(id(&self.guard));
        }
        &mut self.guard
    }
}

impl Drop for MadeGuard<'_> {
    fn drop(&mut self) {
        // (The lock goes after this: `guard` is dropped last.)
        if self.was.is_some_and(|was| was != id(&self.guard)) {
            changed();
        }
    }
}
