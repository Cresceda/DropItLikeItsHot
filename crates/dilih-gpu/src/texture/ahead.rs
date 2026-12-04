//! First uploads of textures picked by index on a copy queue of their own
//! (`DILIH_UPLOAD_AHEAD`): read, detiled and copied by threads of ours as
//! soon as the texture pass has made them, and the slots that wait for them
//! shown when the copy has run. Recorded into the pass's list, as every other
//! upload is, the copy ran with the frame that needs it, so a slot that shows
//! its texture only after its upload ([`crate::descriptor::host::show_after`])
//! was black or grey in that frame, and in the next.
//!
//! Only a texture that no list has used is taken: made in the last second,
//! in the common state, and never asked for an upload before
//! ([`crate::resource::HostTexture::ahead`]). It stays in the common state
//! (a copy queue's copies leave it there), from which the card's shaders read
//! it as any texture.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::Staging;
use crate::object::This;
use crate::resource::HostTexture;

/// [`HostTexture::ahead`]: no upload was asked for yet; one is on its way
/// here; it has run; one was recorded into a list.
pub(crate) const NONE: u8 = 0;
const PENDING: u8 = 1;
const DONE: u8 = 2;
pub(crate) const LISTED: u8 = 3;

/// Bytes of title memory on their way at most: past it uploads go into the
/// lists, as before.
const MOST: u64 = 96 << 20;
/// Bytes and textures of one submission at most.
const BATCH: (u64, usize) = (16 << 20, 64);

/// Whether it is on (`DILIH_UPLOAD_AHEAD`; off).
pub(crate) fn on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("DILIH_UPLOAD_AHEAD") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_UPLOAD_AHEAD").is_some_and(|v| v != "0"))
}

/// `DILIH_AHEAD_BEFORE_WRITE` (on unless `0`): a first upload on its way
/// here never lands after a copy or resolve by which the card writes the
/// same texture.
///
/// The upload holds what title memory held when it was asked for. A texture
/// the title fills by a copy on the card (its baked skin and decorations)
/// has nothing there: title memory never holds those texels. A list that
/// records such a copy while the upload was still on its way had no word of
/// it, so the copy queue could run the upload after the list's copy and
/// leave the texture as title memory has it: empty, for as long as the title
/// does not bake again (nothing uploads a texture the host wrote, and
/// nothing writes it again). An upload takes a millisecond most of the time
/// and up to 384 ms in the runs looked at (AO19), a list's way to the card
/// some milliseconds: rare, and for good when it happens.
///
/// With the switch a list that records such a write waits, at its
/// submission, for an upload of that texture on its way
/// ([`before_host_write`]), and a job whose texture the card has written by
/// the time its copy is recorded leaves the copy out ([`left_out`]).
fn before_write_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_AHEAD_BEFORE_WRITE"))
}

/// Whether a job's copy is left out: with the switch `on`, when the card
/// wrote its texture (`host_wrote`) since the job was taken.
fn left_out(on: bool, host_wrote: bool) -> bool {
    on && host_wrote
}

/// Since the start: lists that recorded a card write of a texture whose
/// first upload was on its way here; jobs whose copy was left out.
static BEFORE_WRITE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `list` records a copy or resolve by which the card writes `resource`: a
/// first upload of it on its way here runs before that list does
/// ([`before_write_on`]).
pub(crate) fn before_host_write(list: &crate::host::HostList, resource: This) {
    if !on() || !before_write_on() {
        return;
    }
    let Some(copy) = crate::resource::made_copy(resource) else {
        return;
    };
    if copy.ahead.load(Relaxed) != PENDING {
        return;
    }
    let n = BEFORE_WRITE[0].fetch_add(1, Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::info!(
            so_far = n,
            copies_left_out_so_far = BEFORE_WRITE[1].load(Relaxed),
            "the card writes a texture whose first upload from title memory is still on its way: the list waits for that upload at its submission (DILIH_AHEAD_BEFORE_WRITE)"
        );
    }
    listed(&copy, list);
}

/// An upload on its way.
pub(crate) struct Job {
    staging: Arc<Staging>,
    copy: Arc<HostTexture>,
    /// The title texture, and whether its copy was left out ([`left_out`]).
    resource: usize,
    skipped: std::sync::atomic::AtomicBool,
    asked: std::time::Instant,
    /// What to do when it has run; `None`: it has.
    then: Mutex<Option<Vec<Box<dyn FnOnce() + Send>>>>,
}

impl Job {
    /// Calls `f` when the copy has run: now if it has.
    pub(crate) fn then(&self, f: impl FnOnce() + Send + 'static) {
        let mut then = self.then.lock().unwrap_or_else(|e| e.into_inner());
        match then.as_mut() {
            Some(then) => then.push(Box::new(f)),
            None => {
                drop(then);
                f();
            }
        }
    }
}

/// What a texture asked for here gets.
pub(crate) enum Taken {
    /// A job of its own, to be [`send`] once what follows it is added.
    New(Arc<Job>),
    /// One already on its way, or that has run.
    Known(Arc<Job>),
}

static QUEUE: (Mutex<VecDeque<Arc<Job>>>, Condvar) = (Mutex::new(VecDeque::new()), Condvar::new());
/// Those on their way, by host copy ([`HostTexture::serial`]).
static ON_THEIR_WAY: Mutex<Vec<(u64, Arc<Job>)>> = Mutex::new(Vec::new());
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static LANDED: Condvar = Condvar::new();
static BYTES: AtomicU64 = AtomicU64::new(0);
/// Since the start: uploads, bytes, microseconds from the asking until the
/// copy had run, the longest; askings turned down; waits of lists.
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Takes the first upload of `resource`'s levels from `first` on, `there` of
/// whose bytes are mapped (`u64::MAX`: not known). `None`: the list's.
pub(crate) fn take(resource: This, first: u32, there: u64) -> Option<Taken> {
    if on() { claim(resource, first, there) } else { None }
}

fn claim(resource: This, first: u32, there: u64) -> Option<Taken> {
    workers()?;
    let turned_down = || {
        STATS[4].fetch_add(1, Relaxed);
        None
    };
    let copy = crate::resource::host_copy(resource)?;
    if copy.ahead.load(Relaxed) == PENDING {
        let way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
        return way.iter().find(|(serial, _)| *serial == copy.serial).map(|(_, job)| Taken::Known(job.clone()));
    }
    if !crate::residency::allow_staging_growth(false)
        || busy()
        || copy.flags() & 0x7 != 0
        || copy.state.load(Relaxed) != 0
        || copy.grown.load(Relaxed)
        || copy.tiled.is_some()
        || copy.holds.lock().unwrap_or_else(|e| e.into_inner()).is_some()
        || !crate::pool::fresh(&copy.texture)
        || super::host_wrote(resource as usize)
        || crate::resource::alias_of(resource).is_some()
    {
        return turned_down();
    }
    if copy.ahead.compare_exchange(NONE, PENDING, Relaxed, Relaxed).is_err() {
        return turned_down();
    }
    super::PICKING.set(Some(there));
    let staging = super::staging(resource, &copy, first);
    super::PICKING.set(None);
    // (A copy queue has no shaders: a texture detiled on the card,
    // `DILIH_GPU_DETILE`, is the list's.)
    let Some(staging) = staging.filter(|s| {
        !s.on_demand && s.first == s.level0 && !s.uploaded.load(Relaxed) && s.once.load(Relaxed) && !s.on_card()
    }) else {
        copy.ahead.store(LISTED, Relaxed);
        return turned_down();
    };
    if super::no_wait() && super::fill_unlocked() {
        staging.expected.store(if there == u64::MAX { super::mapped_bytes(staging.memory, staging.read) } else { there }, Relaxed);
    }
    let job = Arc::new(Job {
        staging,
        copy,
        resource: resource as usize,
        skipped: std::sync::atomic::AtomicBool::new(false),
        asked: std::time::Instant::now(),
        then: Mutex::new(Some(Vec::new())),
    });
    BYTES.fetch_add(job.staging.read as u64, Relaxed);
    {
        let mut way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
        way.push((job.copy.serial, job.clone()));
        IN_FLIGHT.store(way.len(), std::sync::atomic::Ordering::Release);
    }
    Some(Taken::New(job))
}

/// Sends a job of [`take`] on its way.
pub(crate) fn send(job: &Arc<Job>) {
    QUEUE.0.lock().unwrap_or_else(|e| e.into_inner()).push_back(job.clone());
    QUEUE.1.notify_one();
}

/// Whether [`take`] turns every texture down now for the bytes on their way
/// ([`MOST`]).
pub(crate) fn busy() -> bool {
    BYTES.load(Relaxed) >= if crate::residency::limited_host_ram() { 32 << 20 } else { MOST }
}

/// (`DILIH_HEAP_TEXTURES_ASIDE`) Waits until [`busy`] is not, until `until`,
/// or until a list wants the texture pass (the pass beside the lists must not
/// keep it waiting); whether there is room.
pub(crate) fn wait_room(until: std::time::Instant) -> bool {
    let mut way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
    while busy() {
        let now = std::time::Instant::now();
        if now >= until || crate::host::aside::TEXTURE_PASS_WANTED.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            return false;
        }
        let wait = (until - now).min(std::time::Duration::from_millis(5));
        way = LANDED.wait_timeout(way, wait).unwrap_or_else(|e| e.into_inner()).0;
    }
    true
}

/// Waits until every upload currently on its way here has finished copying
/// and run its completion callbacks (queuing slot flips into `FLIPS`).
/// Returns how many jobs were waited for.
pub(crate) fn drain() -> usize {
    if IN_FLIGHT.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return 0;
    }
    let mut way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
    let waiting = way.len();
    let started = std::time::Instant::now();
    while !way.is_empty() && started.elapsed().as_millis() < 2000 {
        way = LANDED
            .wait_timeout(way, std::time::Duration::from_millis(50))
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    waiting
}

/// Whether a list that records an upload into a texture whose upload is on
/// its way here goes on recording (`DILIH_PRE_DETILE_NOWAIT`, on by default;
/// `=0` turns it off). Without it the recording thread, one of the title's, waits there
/// for the read, the detile and the copy queue's run (up to a second); with
/// it the list records its own upload too (once more than needed: it was
/// not known to be there yet) and the wait moves to the list's submission,
/// before its lists go to the card, by when the job has mostly run: the two
/// queues never write the texture at once, and the list's copy, behind the
/// job's, leaves the newer bytes.
fn nowait() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("DILIH_PRE_DETILE_NOWAIT") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_PRE_DETILE_NOWAIT"))
}

/// Since the start, with [`nowait`]: waits moved to the submission, of them
/// those that found the job already run, and the microseconds they waited.
static MOVED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A list is about to record an upload into `copy`: one on its way here runs
/// first, and no other is taken after it. That first is waited for here, or
/// with [`nowait`] at `list`'s submission.
pub(crate) fn listed(copy: &HostTexture, list: &crate::host::HostList) {
    if copy.ahead.compare_exchange(NONE, LISTED, Relaxed, Relaxed) != Err(PENDING) {
        return;
    }
    STATS[5].fetch_add(1, Relaxed);
    if nowait() {
        let serial = copy.serial;
        list.defer_host(move || {
            let started = std::time::Instant::now();
            let ran = wait_landed(serial);
            let n = MOVED[0].fetch_add(1, Relaxed) + 1;
            MOVED[1].fetch_add(u64::from(ran), Relaxed);
            MOVED[2].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
            if n == 1 || n.is_multiple_of(5000) {
                tracing::info!(
                    "uploads ahead waited for at submission, not while recording (DILIH_PRE_DETILE_NOWAIT), since the start: {n}, {} already there, {:.2} ms waited in all",
                    MOVED[1].load(Relaxed),
                    MOVED[2].load(Relaxed) as f64 / 1e3
                );
            }
        });
        return;
    }
    wait_landed(copy.serial);
}

/// Waits (a second at most) until the job of host copy `serial` has run;
/// whether it had already.
fn wait_landed(serial: u64) -> bool {
    let mut way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
    let there = !way.iter().any(|(s, _)| *s == serial);
    let started = std::time::Instant::now();
    while way.iter().any(|(s, _)| *s == serial) && started.elapsed().as_millis() < 1000 {
        way = LANDED.wait_timeout(way, std::time::Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
    }
    there
}

/// The copy queue and its threads, made on first use.
fn workers() -> Option<&'static ID3D12CommandQueue> {
    /// Free-threaded.
    struct Queue(ID3D12CommandQueue);
    // SAFETY: a command queue is free-threaded.
    unsafe impl Send for Queue {}
    // SAFETY: as above.
    unsafe impl Sync for Queue {}
    static WORKERS: OnceLock<Option<Queue>> = OnceLock::new();
    WORKERS
        .get_or_init(|| {
            let host = crate::host::host()?;
            // SAFETY: plain object creation.
            let queue: ID3D12CommandQueue = unsafe {
                host.device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_COPY,
                        ..Default::default()
                    })
                    .ok()?
            };
            for n in 0..2 {
                let worker = Worker::new(&host.device, queue.clone()).ok()?;
                std::thread::Builder::new().name(format!("uploads ahead {n}")).spawn(move || worker.work()).ok()?;
            }
            Some(Queue(queue))
        })
        .as_ref()
        .map(|q| &q.0)
}

struct Worker {
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
}

// SAFETY: a worker's objects are its thread's own; the queue is free-threaded.
unsafe impl Send for Worker {}

impl Worker {
    fn new(device: &ID3D12Device, queue: ID3D12CommandQueue) -> windows::core::Result<Worker> {
        // SAFETY: plain object creation.
        unsafe {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
            list.Close()?;
            Ok(Worker { queue, allocator, list, fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? })
        }
    }

    fn work(self) {
        let mut value = 0;
        loop {
            let mut jobs = Vec::new();
            {
                let mut queue = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
                while queue.is_empty() {
                    queue = QUEUE.1.wait(queue).unwrap_or_else(|e| e.into_inner());
                }
                let mut bytes = 0;
                while bytes < BATCH.0 && jobs.len() < BATCH.1
                    && let Some(job) = queue.pop_front()
                {
                    bytes += job.staging.read as u64;
                    jobs.push(job);
                }
            }
            value += 1;
            if let Err(e) = self.copy(&jobs, value) {
                tracing::warn!(error = %e, "uploads ahead did not run");
            }
            finish(jobs);
        }
    }

    fn copy(&self, jobs: &[Arc<Job>], value: u64) -> windows::core::Result<()> {
        for job in jobs {
            job.staging.refresh();
        }
        // SAFETY: this worker's allocator and list, whose last submission has
        // run; the jobs hold what the list names until after the wait.
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, None)?;
            for job in jobs {
                // (`DILIH_AHEAD_BEFORE_WRITE`) Not over what the card wrote
                // since the job was taken.
                if left_out(before_write_on(), super::host_wrote(job.resource)) {
                    job.skipped.store(true, Relaxed);
                    BEFORE_WRITE[1].fetch_add(1, Relaxed);
                    continue;
                }
                job.record(&self.list);
            }
            self.list.Close()?;
            // (`DILIH_PAGE_POOL`) Copies on pages have their tiles
            // mapped on the host's queue: this queue waits for that first.
            crate::pool::pages_ready(&self.queue);
            self.queue.ExecuteCommandLists(&[Some(self.list.cast()?)]);
            self.queue.Signal(&self.fence, value)?;
            // (Without an event: this waits.)
            self.fence.SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default())?;
        }
        Ok(())
    }
}

impl Job {
    /// # Safety
    /// `list` is an open copy list, and the job lives until it has run.
    unsafe fn record(&self, list: &ID3D12GraphicsCommandList) {
        let (s, texture) = (&self.staging, &self.copy.texture);
        for (i, footprint) in s.footprints.iter().enumerate() {
            let to = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: a borrowed pointer the location never releases.
                pResource: unsafe { std::mem::transmute_copy(texture) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: s.first - s.level0 + i as u32 },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: as above.
                pResource: unsafe { std::mem::transmute_copy(&s.buffer) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: s.base + footprint.Offset, ..*footprint },
                },
            };
            // SAFETY: the caller's.
            unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
        }
    }
}

/// `DILIH_AHEAD_KEEP_REFRESH` (on unless `0`; after Darner's cc3a00d, PR #104 by tyr0nsur,
/// rewritten): a job that lands after a list took its staging buffer over leaves the list's
/// marks as they are.
///
/// A list waits for a job on its way at most a second ([`wait_landed`]); past that it goes on
/// with the staging buffer as its own (`once` false: checked at each submission from then on,
/// and refreshed there, which marks it `dirty` when the memory changed). A job that landed
/// later still marked it uploaded and clean, and noted the host copy as holding the newest
/// fill: a refresh made in between was dropped, the next list saw nothing to upload, and the
/// texture kept the older texels until the title wrote it again. Only a job whose staging
/// buffer is still its one upload's marks it now (looked at under the fill's lock, which a
/// refresh holds); otherwise the list's own steps mark it, as for any list's upload. With the
/// switch at `0`, as before.
fn keep_refresh_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_AHEAD_KEEP_REFRESH"))
}

/// A job's copy into `staging`'s host copy has run: uploaded and clean, unless (with `keep`) a
/// list has taken the staging buffer over since ([`keep_refresh_on`]).
fn landed(staging: &Staging, keep: bool) {
    let held = {
        let last = staging.last.lock().unwrap_or_else(|e| e.into_inner());
        let ours = !keep || staging.once.load(Relaxed);
        if ours {
            staging.uploaded.store(true, Relaxed);
            staging.dirty.store(false, Relaxed);
        }
        ours.then_some(last.hash)
    };
    if let Some(hash) = held {
        staging.note_held_as(hash);
    }
}

/// The jobs' copies have run.
fn finish(jobs: Vec<Arc<Job>>) {
    for job in &jobs {
        // (One whose copy was left out put nothing in the host copy.)
        if !job.skipped.load(Relaxed) {
            landed(&job.staging, keep_refresh_on());
        }
        job.copy.ahead.store(DONE, Relaxed);
        BYTES.fetch_sub(job.staging.read as u64, Relaxed);
    }
    for job in &jobs {
        let us = job.asked.elapsed().as_micros() as u64;
        let n = STATS[0].fetch_add(1, Relaxed) + 1;
        let bytes = STATS[1].fetch_add(job.staging.read as u64, Relaxed) + job.staging.read as u64;
        let all = STATS[2].fetch_add(us, Relaxed) + us;
        let most = STATS[3].fetch_max(us, Relaxed).max(us);
        if n == 1 || n.is_multiple_of(5000) {
            tracing::info!(
                "textures uploaded ahead of the lists (DILIH_UPLOAD_AHEAD=1), since the start: {n}, {} MB, {:.1} ms from the asking until they were there, the longest {:.0}; {} turned down, {} waited for by lists",
                bytes >> 20,
                all as f64 / n as f64 / 1e3,
                most as f64 / 1e3,
                STATS[4].load(Relaxed),
                STATS[5].load(Relaxed)
            );
        }
        let then = job.then.lock().unwrap_or_else(|e| e.into_inner()).take();
        for f in then.into_iter().flatten() {
            f();
        }
    }
    // Remove from `ON_THEIR_WAY` only after `job.then` callbacks have queued
    // their `FLIPS` entries so `drain()` observes every flip ready to apply.
    {
        let mut way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
        way.retain(|(serial, _)| !jobs.iter().any(|job| job.copy.serial == *serial));
        IN_FLIGHT.store(way.len(), std::sync::atomic::Ordering::Release);
        LANDED.notify_all();
    }
    crate::descriptor::host::flip_now();
}

/// Whether `resource`'s host copy was filled here: no list still brings what
/// it shows.
pub(crate) fn there(resource: This) -> bool {
    crate::resource::made_copy(resource).is_some_and(|copy| copy.ahead.load(Relaxed) == DONE)
}

/// The state of [`HostTexture::ahead`] of a new host copy.
pub(crate) fn fresh() -> AtomicU8 {
    AtomicU8::new(NONE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_is_left_out_only_when_the_card_wrote_the_texture_and_the_switch_is_on() {
        assert!(left_out(true, true));
        assert!(!left_out(true, false));
        assert!(!left_out(false, true), "as before");
        assert!(!left_out(false, false));
    }

    /// What `claim` looked at, for a test that expected a job and got none (#98).
    fn why_not(texture: This) -> String {
        let Some(copy) = crate::resource::host_copy(texture) else { return "no host copy".into() };
        format!(
            "workers {} growth {} retry {} bytes {} flags {:#x} state {} grown {} tiled {} holds {} fresh {} wrote {} alias {} ahead {}",
            workers().is_some(),
            crate::residency::allow_staging_growth(false),
            crate::residency::upload_refused(),
            BYTES.load(Relaxed),
            copy.flags(),
            copy.state.load(Relaxed),
            copy.grown.load(Relaxed),
            copy.tiled.is_some(),
            copy.holds.lock().unwrap_or_else(|e| e.into_inner()).is_some(),
            crate::pool::fresh(&copy.texture),
            super::super::host_wrote(texture as usize),
            crate::resource::alias_of(texture).is_some(),
            copy.ahead.load(Relaxed),
        )
    }


    /// The texels of a placed texture arrive by the copy queue, all levels of
    /// them, and what waits for them is called then; a second asking finds the
    /// first on its way, and a later one is the list's.
    #[test]
    fn a_placed_texture_is_filled_ahead_of_the_lists() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let Some(host) = crate::host::host() else { return };
        crate::residency::GROWTH_IN_TEST.set(true);
        // 256x256 BC7, nine levels.
        let desc = [3u32, 0, 0, 0, 256, 0, 256, 0x9_0001, 98, 1, 0, 0x105, 0, 0];
        let whole = crate::resource::placed_bytes(&desc).unwrap() as usize;
        // SAFETY: memory of our own that stays.
        let at = unsafe { VirtualAlloc(std::ptr::null(), whole, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
        // SAFETY: as above.
        unsafe { (0..whole).for_each(|i| at.add(i).write((i * 13 + i / 509) as u8)) };
        let texture = crate::resource::texture_at(at as u64, &desc).unwrap();
        crate::resource::want_level(texture, 0);
        let copy = crate::resource::host_copy(texture).unwrap();
        if !crate::pool::fresh(&copy.texture) {
            return;
        }
        assert!(!there(texture));
        let Some(Taken::New(job)) = claim(texture, 0, u64::MAX) else { panic!("not taken: {}", why_not(texture)) };
        let (told, heard) = std::sync::mpsc::channel();
        let also = told.clone();
        let Some(Taken::Known(same)) = claim(texture, 0, u64::MAX) else { panic!("not known") };
        assert!(Arc::ptr_eq(&job, &same));
        job.then(move || told.send(1).unwrap());
        same.then(move || also.send(2).unwrap());
        send(&job);
        let wait = std::time::Duration::from_secs(20);
        assert_eq!((heard.recv_timeout(wait), heard.recv_timeout(wait)), (Ok(1), Ok(2)));
        assert!(there(texture) && claim(texture, 0, u64::MAX).is_none());
        // Level 0 as the card has it, and as the layout says.
        let layout = crate::resource::texture_memory(texture)
            .and_then(|(_, d)| crate::resource::texture_layout(&d).map(|t| t.planes[0].layout.clone()))
            .unwrap();
        let (pitch, rows) = (1024usize, 64usize);
        let mut expected = vec![0u8; pitch * rows];
        // SAFETY: the memory above.
        let tiled = unsafe { std::slice::from_raw_parts(at, whole) };
        layout.detile(tiled, 0, 0, &mut expected, pitch, pitch * rows).unwrap();
        let back = host.read_back_buffer((pitch * rows) as u64).unwrap();
        let list = host.new_list().unwrap();
        list.close();
        list.reset();
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(98),
                Width: 256,
                Height: 256,
                Depth: 1,
                RowPitch: pitch as u32,
            },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(&back) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(&copy.texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        // SAFETY: an open list, live resources; the mapping spans the buffer.
        unsafe {
            list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            list.close();
            host.execute(&[&list]);
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data)).unwrap();
            let seen = std::slice::from_raw_parts(data.cast::<u8>(), pitch * rows);
            assert!(seen == expected.as_slice(), "level 0's blocks");
            back.Unmap(0, None);
        }
    }

    /// A job that lands after a list took its staging buffer over (and that list's refresh
    /// found the memory changed) leaves it dirty for the next list; one still alone is marked
    /// uploaded and clean; with the switch at 0, as before, both are.
    #[test]
    fn a_late_job_keeps_a_newer_list_refresh() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let Some(_host) = crate::host::host() else { return };
        crate::residency::GROWTH_IN_TEST.set(true);
        let desc = [3u32, 0, 0, 0, 128, 0, 128, 0x8_0001, 98, 1, 0, 0x105, 0, 0];
        let whole = crate::resource::placed_bytes(&desc).unwrap() as usize;
        // SAFETY: memory of our own that stays for the test.
        let at = unsafe { VirtualAlloc(std::ptr::null(), whole, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
        // SAFETY: as above.
        unsafe { std::ptr::write_bytes(at, 0x3c, whole) };
        let texture = crate::resource::texture_at(at as u64, &desc).unwrap();
        crate::resource::want_level(texture, 0);
        let copy = crate::resource::host_copy(texture).unwrap();
        if !crate::pool::fresh(&copy.texture) {
            return;
        }
        let Some(Taken::New(job)) = claim(texture, 0, u64::MAX) else { panic!("not taken: {}", why_not(texture)) };
        let s = &job.staging;
        let marks = || (s.uploaded.load(Relaxed), s.dirty.load(Relaxed));
        // Still the job's alone: uploaded and clean.
        assert!(s.once.load(Relaxed));
        s.dirty.store(true, Relaxed);
        landed(s, true);
        assert_eq!(marks(), (true, false));
        // A list took it over (`upload_from`) and its refresh found the memory changed.
        s.uploaded.store(false, Relaxed);
        s.once.store(false, Relaxed);
        s.dirty.store(true, Relaxed);
        landed(s, true);
        assert_eq!(marks(), (false, true), "the list's refresh is kept for the next list");
        // (`DILIH_AHEAD_KEEP_REFRESH=0`) As before: dropped.
        landed(s, false);
        assert_eq!(marks(), (true, false));
        finish(vec![job]);
        assert!(there(texture));
    }

    #[test]
    fn drain_waits_until_then_callbacks_have_run() {
        use std::sync::atomic::AtomicBool;
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let Some(_host) = crate::host::host() else { return };
        crate::residency::GROWTH_IN_TEST.set(true);
        let desc = [3u32, 0, 0, 0, 128, 0, 128, 0x8_0001, 98, 1, 0, 0x105, 0, 0];
        let whole = crate::resource::placed_bytes(&desc).unwrap() as usize;
        // SAFETY: memory of our own that stays for the test.
        let at = unsafe { VirtualAlloc(std::ptr::null(), whole, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
        // SAFETY: as above.
        unsafe { std::ptr::write_bytes(at, 0x5a, whole) };
        let texture = crate::resource::texture_at(at as u64, &desc).unwrap();
        crate::resource::want_level(texture, 0);
        let copy = crate::resource::host_copy(texture).unwrap();
        if !crate::pool::fresh(&copy.texture) {
            return;
        }
        let Some(Taken::New(job)) = claim(texture, 0, u64::MAX) else { panic!("not taken: {}", why_not(texture)) };
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        job.then(move || flag.store(true, std::sync::atomic::Ordering::Release));
        send(&job);
        assert!(drain() >= 1);
        assert!(ran.load(std::sync::atomic::Ordering::Acquire), "job.then callback must run before drain() returns");
        assert_eq!(drain(), 0);
    }
}
