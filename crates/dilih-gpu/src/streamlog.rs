//! One line a second of everything that streams (`DILIH_STREAM_LINE`, on;
//! `=0` off): what was read from disk, what memory the title mapped and
//! unmapped, what the texture passes uploaded, held back and let go, what
//! waits in the queue and for how long, what was repaired, which pipelines
//! were made while playing, and how the audio rings fared.
//!
//! The figures were there, each on a line of its own with its own period
//! (the frame line, the queue's line every five seconds, the governor's
//! every ten, the storage workers' own line at a level harness runs do not
//! log) and several reset by the line that prints them. A streaming fault
//! is read across them: a camera cut is a burst of disk reads, then of
//! mappings, then of slots written, then of uploads, and the picture is
//! wrong where one of them falls behind the others. Here they stand side by
//! side for the same second, every count a difference of totals that are
//! never reset.
//!
//! Fed by the runtime ([`disk_request`], [`file_read`], [`audio`]) and by
//! this crate's own notes of the title's mappings ([`add`]); the rest is read
//! from the counters the passes keep. The queue's ages come from the texture
//! pass, which has the heap at hand ([`queue_wanted`], [`queue`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// `DILIH_STREAM_LINE` (on unless `0`).
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_STREAM_LINE"))
}

/// Totals since the start that something tells this module ([`add`]).
#[derive(Clone, Copy)]
#[repr(usize)]
pub enum S {
    /// DirectStorage requests finished; the bytes they read from files; the
    /// bytes they wrote (unpacked); the workers' nanoseconds in them.
    DiskRequests,
    DiskFileBytes,
    DiskWrittenBytes,
    DiskNs,
    /// The title's own `ReadFile` calls, and the bytes they asked for.
    FileReads,
    FileReadBytes,
    /// Views of physical pages the runtime mapped for the title, and their
    /// bytes; unmappings, and their bytes.
    MapViews,
    MappedBytes,
    Unmaps,
    UnmappedBytes,
    /// Audio: blocks the title's mixer took; rings found empty while their
    /// voice had input; voices whose inputs ran dry; of them refilled after
    /// the tail had gone out (a click); decoding passes that came late.
    AudioTakes,
    AudioStarved,
    AudioDry,
    AudioClicks,
    AudioLate,
    /// Texture passes that stopped because the PC had no memory to commit
    /// for a new texture or its upload (the slots stay due).
    PassRefused,
    /// Microseconds texture refreshes took (reading, hashing, detiling),
    /// summed over the threads that ran them. A total of its own: the frame
    /// log's is put right afterwards to the time a batch took
    /// (`crate::framelog::sub`), so it goes down, and a difference of it
    /// over a second was below zero in most seconds of run AO26 (printed as
    /// 18446744073709504 ms).
    RefreshUs,
    /// DirectStorage requests ([`disk_waits`]): microseconds from the title's
    /// submit to a worker's start and to the finish, summed; microseconds
    /// held back for a late frame; nanoseconds inflating and unpacking;
    /// requests whose source was decompressed before (in the last 30 to 60
    /// s), their bytes written, and requests served from the cache.
    DiskQueuedUs,
    DiskWaitUs,
    DiskHeldUs,
    DiskDecodeNs,
    DiskRepeats,
    DiskRepeatBytes,
    DiskCached,
    /// (`DILIH_DSTORAGE_ZERO_COPY`) Raw requests from title memory written
    /// from their source in place instead of through a buffer, and the bytes
    /// so not copied.
    DiskInPlace,
    DiskInPlaceBytes,
    Count,
}

const FED: usize = S::Count as usize;
static TOTAL: [AtomicU64; FED] = [const { AtomicU64::new(0) }; FED];

/// Adds to a total.
pub fn add(s: S, n: u64) {
    TOTAL[s as usize].fetch_add(n, Relaxed);
}

/// A DirectStorage request finished: `file` bytes read from its file (0 for
/// a source in memory), `written` bytes written to its destination, `ns`
/// nanoseconds of a worker. Feeds the frame log's disk columns too, which
/// nothing fed.
pub fn disk_request(file: u64, written: u64, ns: u64) {
    add(S::DiskRequests, 1);
    add(S::DiskFileBytes, file);
    add(S::DiskWrittenBytes, written);
    add(S::DiskNs, ns);
    crate::framelog::add(crate::framelog::T::DiskReads, 1);
    crate::framelog::add(crate::framelog::T::DiskBytes, written);
    crate::framelog::add(crate::framelog::T::DiskUs, ns / 1000);
}

/// The longest submit-to-finish wait since the last line, in microseconds.
static DISK_WAIT_MAX_US: AtomicU64 = AtomicU64::new(0);

/// A DirectStorage request's times ([`S::DiskQueuedUs`] and on): from the
/// title's submit to a worker's start (`queued_us`) and to the finish
/// (`wait_us`), held back for a late frame, inflating and unpacking; the
/// bytes it wrote if the same source was decompressed a little before, and
/// whether the cache served it.
pub fn disk_waits(queued_us: u64, wait_us: u64, held_us: u64, decode_ns: u64, repeat: Option<u64>, cached: bool) {
    add(S::DiskQueuedUs, queued_us);
    add(S::DiskWaitUs, wait_us);
    add(S::DiskHeldUs, held_us);
    add(S::DiskDecodeNs, decode_ns);
    if let Some(bytes) = repeat {
        add(S::DiskRepeats, 1);
        add(S::DiskRepeatBytes, bytes);
    }
    if cached {
        add(S::DiskCached, 1);
    }
    DISK_WAIT_MAX_US.fetch_max(wait_us, Relaxed);
}

/// The title read `bytes` from a file itself.
pub fn file_read(bytes: u64) {
    add(S::FileReads, 1);
    add(S::FileReadBytes, bytes);
}

/// The audio decoder's counts over a stretch (it reports every ten seconds):
/// blocks taken, rings starved, inputs run dry, of them refilled too late,
/// late decoding passes.
pub fn audio(takes: u64, starved: u64, dry: u64, clicks: u64, late: u64) {
    add(S::AudioTakes, takes);
    add(S::AudioStarved, starved);
    add(S::AudioDry, dry);
    add(S::AudioClicks, clicks);
    add(S::AudioLate, late);
}

/// What the texture queue holds, from slots as (the frame each is due from,
/// the frame it was written in, whether it was looked at or uploaded before,
/// whether it waits for memory never uploaded, whether it was uploaded in
/// part): slots; of them due at `frame` and never looked at ("new"); the
/// frames the oldest of those has waited since it was written; due and looked
/// at before; waiting for their memory; uploaded in part.
pub(crate) fn ages(slots: impl Iterator<Item = (u64, u64, bool, bool, bool)>, frame: u64) -> [u64; 6] {
    let mut a = [0u64; 6];
    for (due, written, looked, waiting, part) in slots {
        a[0] += 1;
        a[4] += u64::from(waiting);
        a[5] += u64::from(part);
        if due > frame {
            continue;
        }
        if looked {
            a[3] += 1;
        } else {
            a[1] += 1;
            a[2] = a[2].max(frame.saturating_sub(written));
        }
    }
    a
}

/// [`ages`] as the texture pass last told it ([`queue`]).
static QUEUE: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// When the pass is asked for them next (`crate::host::coarse_ms`).
static QUEUE_AT: AtomicU64 = AtomicU64::new(0);

/// Whether the texture pass is to tell the queue's ages now: once a second,
/// to the pass that asks first.
pub(crate) fn queue_wanted() -> bool {
    if !on() {
        return false;
    }
    let now = crate::host::coarse_ms();
    let at = QUEUE_AT.load(Relaxed);
    now >= at && QUEUE_AT.compare_exchange(at, now + 1000, Relaxed, Relaxed).is_ok()
}

/// The queue's ages ([`ages`]).
pub(crate) fn queue(ages: [u64; 6]) {
    for (kept, now) in QUEUE.iter().zip(ages) {
        kept.store(now, Relaxed);
    }
}

/// Every total the line shows, at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Totals {
    pub disk_requests: u64,
    pub disk_file_bytes: u64,
    pub disk_written_bytes: u64,
    pub disk_ns: u64,
    /// [`disk_waits`].
    pub disk_queued_us: u64,
    pub disk_wait_us: u64,
    pub disk_held_us: u64,
    pub disk_decode_ns: u64,
    pub disk_repeats: u64,
    pub disk_repeat_bytes: u64,
    pub disk_cached: u64,
    /// [`S::DiskInPlace`].
    pub disk_in_place: u64,
    pub disk_in_place_bytes: u64,
    pub file_read_bytes: u64,
    pub map_calls: u64,
    pub map_us: u64,
    pub map_notes_ns: u64,
    pub mapped_bytes: u64,
    pub unmapped_bytes: u64,
    /// Uploads recorded by every path; of them by the pass over the slots
    /// picked by index, and those's bytes; looks that found the host copy
    /// holding the bytes already; microseconds reading, hashing and detiling
    /// (the threads' sum, [`S::RefreshUs`]).
    pub uploads: u64,
    pub picked: u64,
    pub picked_bytes: u64,
    pub same: u64,
    pub refresh_us: u64,
    /// Host copies of textures the title fills made, let go, and the bytes
    /// let go.
    pub copies_made: u64,
    pub let_go: u64,
    pub let_go_bytes: u64,
    /// Slots given a stand-in until their upload had run; slots made null
    /// because their memory stayed away; slots parked.
    pub stand_ins: u64,
    pub made_null: u64,
    pub parked: u64,
    /// `crate::filled`: copies noted as shown from a later level, notes
    /// taken back, textures the watch found changed. `crate::requeue`: slots
    /// looked at again for want of a host copy, tabled slots made due by
    /// their memory, textures taken over. `crate::slotaudit`: slots made due.
    pub held_back: u64,
    pub given_back: u64,
    pub watch: u64,
    /// Views that named a level before the one their copy is shown from and
    /// were moved to it (without that: zeros there); and, of textures of
    /// several slices (`DILIH_FILLED_ARRAYS`), copies noted as shown from a
    /// later level and views moved.
    pub views_moved: u64,
    pub arrays_held_back: u64,
    pub array_views_moved: u64,
    pub no_copy: u64,
    pub tabled: u64,
    pub taken_over: u64,
    /// Textures in part uploaded again for what was written into them
    /// (`DILIH_PART_RECHECK`).
    pub part_again: u64,
    pub audit: u64,
    pub pipelines_made: u64,
    pub pipelines_loaded: u64,
    pub pipeline_wait_us: u64,
    pub audio_takes: u64,
    pub audio_starved: u64,
    pub audio_dry: u64,
    pub audio_clicks: u64,
    pub audio_late: u64,
    /// Texture passes stopped for want of memory to commit, and passes whose
    /// budget of bytes a host-RAM cap made smaller
    /// (`crate::residency::CAPPED`).
    pub refused: u64,
    pub capped: u64,
}

impl Totals {
    /// The differences since `before`; none below zero (a total that went
    /// down counts nothing, where it counted 2^64 less a little).
    pub(crate) fn since(&self, before: &Totals) -> Totals {
        macro_rules! minus {
            ($($field:ident),*) => {
                Totals { $($field: self.$field.saturating_sub(before.$field)),* }
            };
        }
        minus!(
            disk_requests, disk_file_bytes, disk_written_bytes, disk_ns, disk_queued_us, disk_wait_us, disk_held_us,
            disk_decode_ns, disk_repeats, disk_repeat_bytes, disk_cached, disk_in_place, disk_in_place_bytes, file_read_bytes, map_calls, map_us, map_notes_ns,
            mapped_bytes, unmapped_bytes, uploads, picked, picked_bytes, same, refresh_us, copies_made, let_go, let_go_bytes,
            stand_ins, made_null, parked, held_back, given_back, watch, views_moved, arrays_held_back, array_views_moved,
            no_copy, tabled, taken_over, part_again, audit, pipelines_made,
            pipelines_loaded, pipeline_wait_us, audio_takes, audio_starved, audio_dry, audio_clicks, audio_late, refused, capped
        )
    }
}

/// What is so now, not a count over time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Now {
    /// [`ages`].
    pub queue: [u64; 6],
    /// Host copies shown from a later level (`crate::filled`).
    pub shown_later: u64,
    /// Host pipelines queued and not made.
    pub making: u64,
    /// Textures parked in the PC's memory (`DILIH_VRAM_GOVERNOR`), and their
    /// megabytes.
    pub parked_textures: u64,
    pub parked_mb: u64,
    /// The lesser of the PC's free memory and what it can still commit, in
    /// megabytes (`crate::residency::headroom`; 0: not known).
    pub headroom_mb: u64,
    /// The longest DirectStorage submit-to-finish wait since the last line, in microseconds.
    pub disk_wait_max_us: u64,
}

/// The line: what `d` counts over `seconds` and `frames`, and what is so now.
pub(crate) fn text(d: &Totals, now: &Now, seconds: f64, frames: u64) -> String {
    let mb = |bytes: u64| bytes as f64 / (1 << 20) as f64;
    let [slots, new_due, oldest, again_due, waiting, part] = now.queue;
    let fps = if seconds > 0.0 { frames as f64 / seconds } else { 0.0 };
    let oldest_s = if fps > 0.0 { oldest as f64 / fps } else { 0.0 };
    format!(
        "streaming, last {seconds:.1} s ({frames} frames): disk {:.1} MB read in {} requests ({:.1} MB written, workers {:.0} ms), \
         the title's own reads {:.1} MB; requests from submit to done {:.1} ms mean (most {:.0}), to start {:.1} ms mean, \
         held for late frames {:.0} ms, inflating and unpacking {:.0} ms, sources decompressed again {} ({:.1} MB), \
         from the cache {}, read in place {} ({:.1} MB not copied) | memory: {} mapping calls {:.1} ms ({:.1} ms our notes), {:.1} MB mapped, {:.1} MB unmapped | \
         textures: {} uploads ({} picked by index, {:.1} MB), {} left as the same, {:.0} ms reading and detiling (all threads); copies made {}, \
         let go {} ({:.1} MB); stand-ins shown {}, slots made null {}, parked {} ({} textures {} MB in the PC's memory now) | \
         queue: {slots} slots, {new_due} new and due (the oldest {oldest} frames, {oldest_s:.1} s), {again_due} due again, \
         {waiting} waiting for memory, {part} in part; passes stopped for memory to commit {}, cut to a smaller budget {} ({} MB left) | repair: {} shown from a later level now ({} held back, {} given back, \
         {} found changed; {} views moved off a level without bytes; of arrays {} held back, {} views moved), no host copy {}, tabled remaps {}, \
         taken over {}, in part uploaded again {}, audit {} | pipelines: {} made, {} loaded, {} queued, \
         waited {:.1} ms | audio: {} blocks taken, starved {}, ran dry {} (clicks {}), late passes {}",
        mb(d.disk_file_bytes),
        d.disk_requests,
        mb(d.disk_written_bytes),
        d.disk_ns as f64 / 1e6,
        mb(d.file_read_bytes),
        d.disk_wait_us as f64 / 1e3 / d.disk_requests.max(1) as f64,
        now.disk_wait_max_us as f64 / 1e3,
        d.disk_queued_us as f64 / 1e3 / d.disk_requests.max(1) as f64,
        d.disk_held_us as f64 / 1e3,
        d.disk_decode_ns as f64 / 1e6,
        d.disk_repeats,
        mb(d.disk_repeat_bytes),
        d.disk_cached,
        d.disk_in_place,
        mb(d.disk_in_place_bytes),
        d.map_calls,
        d.map_us as f64 / 1e3,
        d.map_notes_ns as f64 / 1e6,
        mb(d.mapped_bytes),
        mb(d.unmapped_bytes),
        d.uploads,
        d.picked,
        mb(d.picked_bytes),
        d.same,
        d.refresh_us as f64 / 1e3,
        d.copies_made,
        d.let_go,
        mb(d.let_go_bytes),
        d.stand_ins,
        d.made_null,
        d.parked,
        now.parked_textures,
        now.parked_mb,
        d.refused,
        d.capped,
        now.headroom_mb,
        now.shown_later,
        d.held_back,
        d.given_back,
        d.watch,
        d.views_moved,
        d.arrays_held_back,
        d.array_views_moved,
        d.no_copy,
        d.tabled,
        d.taken_over,
        d.part_again,
        d.audit,
        d.pipelines_made,
        d.pipelines_loaded,
        now.making,
        d.pipeline_wait_us as f64 / 1e3,
        d.audio_takes,
        d.audio_starved,
        d.audio_dry,
        d.audio_clicks,
        d.audio_late,
    )
}

/// The totals as they are now.
fn totals() -> Totals {
    use crate::framelog::T;
    let fed = |s: S| TOTAL[s as usize].load(Relaxed);
    let n = |a: &AtomicU64| a.load(Relaxed);
    let [stand_ins, made_null, parked] = crate::descriptor::host::stream_counts();
    Totals {
        disk_requests: fed(S::DiskRequests),
        disk_file_bytes: fed(S::DiskFileBytes),
        disk_written_bytes: fed(S::DiskWrittenBytes),
        disk_ns: fed(S::DiskNs),
        disk_queued_us: fed(S::DiskQueuedUs),
        disk_wait_us: fed(S::DiskWaitUs),
        disk_held_us: fed(S::DiskHeldUs),
        disk_decode_ns: fed(S::DiskDecodeNs),
        disk_repeats: fed(S::DiskRepeats),
        disk_repeat_bytes: fed(S::DiskRepeatBytes),
        disk_cached: fed(S::DiskCached),
        disk_in_place: fed(S::DiskInPlace),
        disk_in_place_bytes: fed(S::DiskInPlaceBytes),
        file_read_bytes: fed(S::FileReadBytes),
        map_calls: crate::framelog::total(T::Remaps),
        map_us: crate::framelog::total(T::RemapUs),
        map_notes_ns: crate::framelog::total(T::RemapNotesNs),
        mapped_bytes: fed(S::MappedBytes),
        unmapped_bytes: fed(S::UnmappedBytes),
        uploads: crate::framelog::total(T::Uploads),
        picked: n(&crate::draw::HEAP_TEXTURES),
        picked_bytes: n(&crate::draw::HEAP_TEXTURE_BYTES),
        same: n(&crate::draw::HEAP_TEXTURES_SAME),
        refresh_us: fed(S::RefreshUs),
        copies_made: n(&crate::resource::KINDS[6]),
        let_go: n(&crate::resource::KINDS[2]),
        let_go_bytes: n(&crate::resource::KINDS[3]),
        stand_ins,
        made_null,
        parked,
        held_back: n(&crate::filled::N[0]),
        given_back: n(&crate::filled::N[1]),
        watch: n(&crate::filled::N[3]),
        views_moved: n(&crate::filled::MOVED) + n(&crate::filled::ARRAYS[3]),
        arrays_held_back: n(&crate::filled::ARRAYS[0]),
        array_views_moved: n(&crate::filled::ARRAYS[3]),
        no_copy: n(&crate::requeue::N[0]),
        tabled: n(&crate::requeue::N[1]),
        taken_over: n(&crate::requeue::N[2]),
        part_again: n(&crate::requeue::N[3]),
        audit: n(&crate::slotaudit::N[2]),
        pipelines_made: n(&crate::pipeline::library::MADE),
        pipelines_loaded: n(&crate::pipeline::library::LOADED),
        pipeline_wait_us: crate::framelog::total(T::PipelineWaitUs),
        audio_takes: fed(S::AudioTakes),
        audio_starved: fed(S::AudioStarved),
        audio_dry: fed(S::AudioDry),
        audio_clicks: fed(S::AudioClicks),
        audio_late: fed(S::AudioLate),
        refused: fed(S::PassRefused),
        capped: n(&crate::residency::CAPPED[0]) + n(&crate::residency::CAPPED[1]),
    }
}

/// What is so now.
fn now() -> Now {
    let park = crate::pool::park_figures();
    Now {
        queue: std::array::from_fn(|i| QUEUE[i].load(Relaxed)),
        shown_later: crate::filled::held() as u64,
        making: crate::pipeline::making(),
        parked_textures: park.parked,
        parked_mb: park.parked_bytes >> 20,
        headroom_mb: crate::residency::headroom().map_or(0, |bytes| bytes >> 20),
        disk_wait_max_us: DISK_WAIT_MAX_US.swap(0, Relaxed),
    }
}

/// The last line's moment and totals, and the frames since.
static LAST: Mutex<Option<(std::time::Instant, Totals)>> = Mutex::new(None);
static FRAMES: AtomicU64 = AtomicU64::new(0);
/// When the next line is due (`crate::host::coarse_ms`).
static NEXT: AtomicU64 = AtomicU64::new(0);

/// A frame ends (`crate::frame`): the line, once a second.
pub(crate) fn frame() {
    if !on() {
        return;
    }
    FRAMES.fetch_add(1, Relaxed);
    let at = crate::host::coarse_ms();
    let next = NEXT.load(Relaxed);
    if at < next || NEXT.compare_exchange(next, at + 1000, Relaxed, Relaxed).is_err() {
        return;
    }
    let totals = totals();
    let moment = std::time::Instant::now();
    let before = LAST.lock().unwrap_or_else(|e| e.into_inner()).replace((moment, totals));
    let frames = FRAMES.swap(0, Relaxed);
    let Some((then, before)) = before else {
        return;
    };
    tracing::info!("{}", text(&totals.since(&before), &now(), (moment - then).as_secs_f64(), frames));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_queues_ages_tell_new_slots_from_those_looked_at_before() {
        // (due from, written in, looked at before, waiting for memory, in part)
        let slots = [
            // New and due: written 10 and 3 frames ago.
            (0, 90, false, false, false),
            (100, 97, false, false, false),
            // New, due later (a table's slot in its grace).
            (108, 100, false, false, false),
            // Looked at before and due: waiting for memory, in part.
            (100, 5, true, true, false),
            (99, 40, true, false, true),
            // Waiting for memory, not due yet.
            (164, 5, true, true, false),
        ];
        assert_eq!(ages(slots.into_iter(), 100), [6, 2, 10, 2, 2, 1]);
        assert_eq!(ages(std::iter::empty(), 100), [0; 6]);
    }

    #[test]
    fn differences_are_taken_field_by_field() {
        let before = Totals { uploads: 10, picked_bytes: 1 << 20, audit: 1, ..Totals::default() };
        let now = Totals { uploads: 25, picked_bytes: 3 << 20, audit: 1, disk_requests: 7, ..Totals::default() };
        let d = now.since(&before);
        assert_eq!(d, Totals { uploads: 15, picked_bytes: 2 << 20, disk_requests: 7, ..Totals::default() });
        assert_eq!(now.since(&now), Totals::default());
    }

    #[test]
    fn a_total_that_went_down_counts_nothing() {
        // The frame log's refresh time is put right afterwards and goes down
        // (run AO26: "18446744073709504 ms reading and detiling" in 376 of
        // 412 lines); the line has a total of its own now, and no difference
        // of any total is below zero.
        let before = Totals { refresh_us: 5000, uploads: 10, ..Totals::default() };
        let now = Totals { refresh_us: 1200, uploads: 12, ..Totals::default() };
        let d = now.since(&before);
        assert_eq!((d.refresh_us, d.uploads), (0, 2));
        let line = text(&d, &Now::default(), 1.0, 60);
        assert!(line.contains(", 0 ms reading and detiling (all threads);"), "{line}");
        assert!(!line.contains("184467"), "{line}");
        // And the line's own total only goes up.
        let was = TOTAL[S::RefreshUs as usize].load(Relaxed);
        add(S::RefreshUs, 250);
        assert_eq!(TOTAL[S::RefreshUs as usize].load(Relaxed) - was, 250);
    }

    #[test]
    fn the_line_reads_whole() {
        let d = Totals {
            disk_requests: 45,
            disk_file_bytes: 12 << 20,
            disk_written_bytes: 38 << 20,
            disk_ns: 210_000_000,
            disk_queued_us: 90_000,
            disk_wait_us: 450_000,
            disk_held_us: 12_000,
            disk_decode_ns: 150_000_000,
            disk_repeats: 4,
            disk_repeat_bytes: 1 << 20,
            disk_cached: 2,
            disk_in_place: 3,
            disk_in_place_bytes: 3 << 19,
            file_read_bytes: 1 << 19,
            map_calls: 320,
            map_us: 4100,
            map_notes_ns: 1_200_000,
            mapped_bytes: 18 << 20,
            unmapped_bytes: 6 << 20,
            uploads: 412,
            picked: 380,
            picked_bytes: 41 << 20,
            same: 95,
            refresh_us: 80_000,
            copies_made: 120,
            let_go: 3,
            let_go_bytes: 3 << 19,
            stand_ins: 60,
            made_null: 1,
            parked: 2,
            held_back: 4,
            given_back: 1,
            watch: 2,
            views_moved: 3,
            arrays_held_back: 2,
            array_views_moved: 1,
            no_copy: 5,
            tabled: 6,
            taken_over: 7,
            part_again: 4,
            audit: 8,
            pipelines_made: 2,
            pipelines_loaded: 9,
            pipeline_wait_us: 2500,
            audio_takes: 1000,
            audio_starved: 0,
            audio_dry: 3,
            audio_clicks: 1,
            audio_late: 0,
            refused: 6,
            capped: 19,
        };
        let now =
            Now { queue: [5100, 120, 14, 110, 3900, 4], shown_later: 3, making: 11, parked_textures: 0, parked_mb: 0, headroom_mb: 430, disk_wait_max_us: 61_400 };
        assert_eq!(
            text(&d, &now, 1.0, 20),
            "streaming, last 1.0 s (20 frames): disk 12.0 MB read in 45 requests (38.0 MB written, workers 210 ms), \
             the title's own reads 0.5 MB; requests from submit to done 10.0 ms mean (most 61), to start 2.0 ms mean, \
             held for late frames 12 ms, inflating and unpacking 150 ms, sources decompressed again 4 (1.0 MB), from the cache 2, read in place 3 (1.5 MB not copied) | memory: 320 mapping calls 4.1 ms (1.2 ms our notes), 18.0 MB mapped, 6.0 MB unmapped | \
             textures: 412 uploads (380 picked by index, 41.0 MB), 95 left as the same, 80 ms reading and detiling (all threads); copies made 120, \
             let go 3 (1.5 MB); stand-ins shown 60, slots made null 1, parked 2 (0 textures 0 MB in the PC's memory now) | \
             queue: 5100 slots, 120 new and due (the oldest 14 frames, 0.7 s), 110 due again, \
             3900 waiting for memory, 4 in part; passes stopped for memory to commit 6, cut to a smaller budget 19 (430 MB left) | \
             repair: 3 shown from a later level now (4 held back, 1 given back, \
             2 found changed; 3 views moved off a level without bytes; of arrays 2 held back, 1 views moved), no host copy 5, tabled remaps 6, \
             taken over 7, in part uploaded again 4, audit 8 | pipelines: 2 made, 9 loaded, 11 queued, \
             waited 2.5 ms | audio: 1000 blocks taken, starved 0, ran dry 3 (clicks 1), late passes 0"
        );
    }

    #[test]
    fn a_line_with_no_frames_divides_by_nothing() {
        let line = text(&Totals::default(), &Now::default(), 0.0, 0);
        assert!(line.contains("the oldest 0 frames, 0.0 s"), "{line}");
    }

    #[test]
    fn what_is_told_adds_up() {
        let before = TOTAL[S::FileReadBytes as usize].load(Relaxed);
        file_read(100);
        file_read(28);
        assert_eq!(TOTAL[S::FileReadBytes as usize].load(Relaxed) - before, 128);
        let before = [S::AudioDry, S::AudioClicks].map(|s| TOTAL[s as usize].load(Relaxed));
        audio(10, 0, 3, 1, 0);
        assert_eq!([S::AudioDry, S::AudioClicks].map(|s| TOTAL[s as usize].load(Relaxed)), [before[0] + 3, before[1] + 1]);
    }
}
