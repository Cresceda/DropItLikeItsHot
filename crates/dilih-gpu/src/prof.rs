//! Profiling tools (README "Profiling"):
//!
//! - Tracy (`--features tracy`): every span of ours ([`crate::timeline::span`]:
//!   the submit stages, the relay's and the landings' work, list
//!   translation, heap mirror passes, write-watch asks, texture refreshes,
//!   pipeline compiles, the title's calls into us) is a Tracy zone; a frame
//!   mark at each present; plots of the per-frame numbers; thread names for
//!   the title's threads that call us; GPU zones per submission from the
//!   card's own stamps (`DILIH_CARD_SPANS=1`). Without the feature none of
//!   it is compiled.
//! - PIX markers (`DILIH_PIX_MARKERS=1`, any build, [`pix`]): a
//!   `BeginEvent`/`EndEvent` pair around each run of one pipeline family in
//!   our host lists, named by the title's program names, so a PIX GPU
//!   capture shows named passes.
//! - The frame CSV (`DILIH_FRAME_CSV=<path>`, any build, [`csv`]): a row a
//!   frame with the frame's time, each stage's, the preparing and copy
//!   totals, draws, and processor time by thread group.
//!
//! What it costs off: a span is one flag load (the CSV's switch) and, with
//! `tracy`, a lookup of the name's Tracy location and a call that finds no
//! viewer connected; PIX markers are one flag load per pipeline run.

pub mod csv;
pub(crate) mod pix;
pub(crate) mod stages;
pub(crate) mod threads;
#[cfg(feature = "tracy")]
mod tracy;

use std::time::Instant;

/// A span of our work named `name`, from where it is made until it is
/// dropped: a Tracy zone (`tracy`) and time for the CSV's stage columns
/// (`DILIH_FRAME_CSV`). Made and dropped on one thread (Tracy's zones nest
/// per thread).
pub struct Zone {
    /// When it began, while the CSV is on.
    began: Option<Instant>,
    name: &'static str,
    #[cfg(feature = "tracy")]
    tracy: tracy::Zone,
    _one_thread: std::marker::PhantomData<*const ()>,
}

/// A zone named `name`.
#[inline(always)]
pub fn zone(name: &'static str) -> Zone {
    Zone {
        began: csv::on().then(Instant::now),
        name,
        #[cfg(feature = "tracy")]
        tracy: tracy::Zone::begin(name),
        _one_thread: std::marker::PhantomData,
    }
}

impl Zone {
    /// The zone ends here and one named `name` begins.
    #[inline(always)]
    pub fn next(&mut self, name: &'static str) {
        self.close();
        self.name = name;
        self.began = csv::on().then(Instant::now);
        #[cfg(feature = "tracy")]
        {
            self.tracy = tracy::Zone::begin(name);
        }
    }

    #[inline(always)]
    fn close(&mut self) {
        if let Some(began) = self.began.take() {
            stages::add(self.name, began.elapsed().as_nanos() as u64);
        }
        #[cfg(feature = "tracy")]
        self.tracy.end();
    }
}

impl Drop for Zone {
    #[inline(always)]
    fn drop(&mut self) {
        self.close();
    }
}

/// The title presented (once a frame, on its presenting thread): the CSV's
/// row and Tracy's frame mark.
pub(crate) fn presented() {
    threads::presenter();
    let csv = csv::on();
    #[cfg(feature = "tracy")]
    let tracy = tracy::connected();
    #[cfg(not(feature = "tracy"))]
    let tracy = false;
    if csv || tracy {
        let row = csv::frame();
        #[cfg(feature = "tracy")]
        if let Some(row) = &row
            && tracy
        {
            tracy::plots(row);
        }
        if csv && let Some(row) = row {
            csv::send(row);
        }
    }
    #[cfg(feature = "tracy")]
    tracy::frame_mark();
}

/// A thread of the title's calls into us (`present`: the one that presents):
/// named for Tracy if it has no name of its own.
#[inline]
pub(crate) fn title_thread(present: bool) {
    #[cfg(feature = "tracy")]
    tracy::title_thread(present);
    #[cfg(not(feature = "tracy"))]
    let _ = present;
}

/// GPU zones for Tracy from the card's stamps around each submission
/// (`crate::host::spans`, `DILIH_CARD_SPANS=1`): the stamp ring was made on
/// `queue`, with `slots` places.
#[cfg(any(feature = "diagnostics", feature = "tracy"))]
#[inline]
pub(crate) fn gpu_ring(queue: &windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue, slots: usize) {
    #[cfg(feature = "tracy")]
    tracy::gpu_ring(queue, slots);
    #[cfg(not(feature = "tracy"))]
    let _ = (queue, slots);
}

/// The stamp ring's place `slot` is about to be used by a submission; the
/// one that used it before ran from `start` to `end` (card ticks, 0 when not
/// written).
#[cfg(any(feature = "diagnostics", feature = "tracy"))]
#[inline]
pub(crate) fn gpu_submission(slot: usize, start: u64, end: u64) {
    #[cfg(feature = "tracy")]
    tracy::gpu_submission(slot, start, end);
    #[cfg(not(feature = "tracy"))]
    let _ = (slot, start, end);
}
