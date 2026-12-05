//! A list's prelude ([`HostList::prelude`]) in two halves, and `DILIH_ASYNC_PRELUDES=1` (off by
//! default; a live switch, read once per submission) which records the second half off the
//! submitting thread. Port of Darner's `DARNER_ASYNC_PRELUDES` (tyr0nsur/Darner c655878,
//! `PreludeWorker` / `record_preludes`, GPL-3.0; rewritten for DILIH's prelude).
//!
//! - The plan ([`HostList::prelude_plan`]), on the submitting thread, in the lists' order, as the
//!   whole prelude was: it reads and moves the textures' real states and the twins' sides, takes
//!   the detilings due (`Staging::detile_due`, once per submission), and notes the uploads copied
//!   ahead (`crate::thinonce`, `crate::thinstale`) before anything reads those notes. Everything
//!   order-dependent is here.
//! - The recording ([`HostList::record_prelude`]): the plan's barriers and copies into the list's
//!   own prelude list, which nothing else touches and nothing of the submission reads until the
//!   lists go to the queue.
//!
//! With the switch the submitting thread plans each list's prelude right after the list's steps,
//! leaves a place for it in the submission's lists, and hands the plan to a resident worker
//! (`dilih-prelude`; two or more waiting are recorded side by side on helpers,
//! [`crate::land::each_prelude`]) while it goes on with the next lists' steps, the fills, the last
//! refreshes, the snapshots and the take of copies in the card's memory. It waits for them
//! ([`Pending::join`]) before anything is put in front of or behind the lists; each prelude is
//! still the list right in front of its own list. AO207: preludes 2.25 ms of the submitting
//! thread's frame, 1.41 of it in the driver (the recording), which is what moves.
//!
//! Not with `DILIH_REFRESH_OVERLAP=1`, whose owed preludes are made at its join (they are made on
//! the submitting thread, as before).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::{HostList, fail, host, record_twin_copy, transition};

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_ASYNC_PRELUDES", crate::live::one);

/// Whether a submission's preludes are recorded by the worker. Read once per submission, as its
/// lists' steps begin: a submission is all one way or the other, and the next one waits for this
/// one's recordings at its join either way.
pub(super) fn on() -> bool {
    SWITCH.on()
}

/// What a prelude does, planned in the lists' order ([`HostList::prelude_plan`]).
pub(super) struct Plan {
    detiles: Vec<Arc<crate::texture::Staging>>,
    aliasing: Vec<D3D12_RESOURCE_BARRIER>,
    to_copy: Vec<D3D12_RESOURCE_BARRIER>,
    /// (depth texture, twin, whether into the twin)
    syncs: Vec<(Arc<crate::resource::HostTexture>, Arc<crate::resource::Twin>, bool)>,
    /// The uploads copied ahead: staging buffer, host copy.
    ahead: Vec<(Arc<crate::texture::Staging>, Arc<crate::resource::HostTexture>)>,
    barriers: Vec<D3D12_RESOURCE_BARRIER>,
}

/// Since the last line: preludes planned, microseconds planning (submitting thread), recording on
/// the worker, recording on the submitting thread, waiting at the join; submissions whose
/// preludes were recorded side by side.
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

fn add(i: usize, since: Instant) {
    STATS[i].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// The prelude of `list` now, on this thread (the switch off, `DILIH_REFRESH_OVERLAP`).
pub(super) fn now(list: &HostList, submission: u64, uploads: &[crate::thinorder::Upload]) -> Option<ID3D12CommandList> {
    let planning = Instant::now();
    let plan = list.prelude_plan(submission, uploads);
    add(1, planning);
    let plan = plan?;
    STATS[0].fetch_add(1, Ordering::Relaxed);
    let recording = Instant::now();
    let recorded = list.record_prelude(&plan);
    add(3, recording);
    recorded
}

/// A prelude planned for the worker: the list (alive until the submission is sent; the
/// submitting thread joins before), its plan, its place in the submission's lists.
pub(super) struct Job {
    list: *const HostList,
    plan: Plan,
    slot: usize,
}

// SAFETY: D3D12 lists, allocators and resources are free-threaded; `list` stays alive and its
// prelude list is touched by the worker alone until [`Pending::join`] (or its drop) returns.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

/// The plan of `list`'s prelude, if it has one, for the worker; it goes in at `slot` of the
/// submission's lists (the caller leaves the place empty).
pub(super) fn plan(list: &HostList, submission: u64, uploads: &[crate::thinorder::Upload], slot: usize) -> Option<Job> {
    let planning = Instant::now();
    let plan = list.prelude_plan(submission, uploads);
    add(1, planning);
    let plan = plan?;
    STATS[0].fetch_add(1, Ordering::Relaxed);
    Some(Job { list: std::ptr::from_ref(list), plan, slot })
}

/// Whether no list has two jobs (two would record into the same prelude list at once).
fn all_apart(jobs: &[Job]) -> bool {
    let mut lists: Vec<usize> = jobs.iter().map(|j| j.list as usize).collect();
    lists.sort_unstable();
    lists.windows(2).all(|w| w[0] != w[1])
}

/// Whether `jobs` are recorded side by side: two or more, each list's own, and no detiling on
/// the card among them (as Darner: those stay in order on one thread).
fn side_by_side(jobs: &[Job], detiler: bool) -> bool {
    jobs.len() >= 2 && all_apart(jobs) && !(detiler && jobs.iter().any(|j| !j.plan.detiles.is_empty() || !j.plan.ahead.is_empty()))
}

/// Records `jobs`: (slot, prelude) in their order.
fn record_all(jobs: &[Job]) -> Vec<(usize, Option<ID3D12CommandList>)> {
    // SAFETY (each deref): `Job`'s; a list is recorded by one thread at a time (`all_apart`).
    if !side_by_side(jobs, crate::gpu_detile::detiler().is_some()) {
        return jobs.iter().map(|j| (j.slot, unsafe { (*j.list).record_prelude(&j.plan) })).collect();
    }
    STATS[5].fetch_add(1, Ordering::Relaxed);
    let out: Vec<Mutex<Option<ID3D12CommandList>>> = jobs.iter().map(|_| Mutex::new(None)).collect();
    let out = Out(out);
    crate::land::each_prelude(jobs.len(), &|i| {
        let recorded = unsafe { (*jobs[i].list).record_prelude(&jobs[i].plan) };
        *out.0[i].lock().unwrap_or_else(|e| e.into_inner()) = recorded;
    });
    jobs.iter().zip(out.0).map(|(j, m)| (j.slot, m.into_inner().unwrap_or_else(|e| e.into_inner()))).collect()
}

struct Out(Vec<Mutex<Option<ID3D12CommandList>>>);

// SAFETY: closed D3D12 lists are free-threaded; each entry is written once, under its lock.
unsafe impl Sync for Out {}

/// The worker's mailbox: the jobs handed over and not taken yet, the recordings handed back and
/// not joined yet (slot, prelude).
#[derive(Default)]
struct Mailbox {
    todo: Vec<Job>,
    done: Vec<(usize, Option<ID3D12CommandList>)>,
}

// SAFETY: as `Job`; the lists handed back are closed.
unsafe impl Send for Mailbox {}

static MAILBOX: Mutex<Mailbox> = Mutex::new(Mailbox { todo: Vec::new(), done: Vec::new() });
static WAKE: Condvar = Condvar::new();
static DONE: Condvar = Condvar::new();

fn mailbox() -> std::sync::MutexGuard<'static, Mailbox> {
    MAILBOX.lock().unwrap_or_else(|e| e.into_inner())
}

/// Takes what is handed over, as it comes (side by side when two or more wait), and hands the
/// recordings back.
fn worker() {
    crate::cores::keep_helper_on_fast_cores("dilih-prelude");
    let ended = std::panic::catch_unwind(|| {
        let mut mail = mailbox();
        loop {
            if mail.todo.is_empty() {
                mail = WAKE.wait(mail).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            let jobs = std::mem::take(&mut mail.todo);
            drop(mail);
            let recording = Instant::now();
            let recorded = record_all(&jobs);
            add(2, recording);
            drop(jobs);
            mail = mailbox();
            mail.done.extend(recorded);
            DONE.notify_all();
        }
    });
    if ended.is_err() {
        // The submitting thread would wait at its join for ever.
        fail(format_args!("the thread that records preludes panicked (DILIH_ASYNC_PRELUDES)"));
    }
}

/// A submission's preludes handed to the worker as its lists' steps are gone over
/// ([`Pending::hand`]): joined before the submission's lists are put together, or at the drop.
/// One submission at a time (under the submission lock).
pub(super) struct Pending {
    handed: usize,
}

impl Pending {
    pub(super) fn new() -> Self {
        Pending { handed: 0 }
    }

    /// Hands `job` (planned in the lists' order) to the worker.
    pub(super) fn hand(&mut self, job: Job) {
        static STARTED: std::sync::Once = std::sync::Once::new();
        STARTED.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("dilih-prelude".into()).spawn(worker) {
                fail(format_args!("no thread to record preludes (DILIH_ASYNC_PRELUDES): {e}"));
            }
            tracing::info!("preludes are planned by the submitting thread and recorded by a thread of their own (DILIH_ASYNC_PRELUDES)");
        });
        self.handed += 1;
        mailbox().todo.push(job);
        WAKE.notify_one();
    }

    /// Waits until every job handed over is recorded; takes the recordings.
    fn wait(&mut self) -> Vec<(usize, Option<ID3D12CommandList>)> {
        if self.handed == 0 {
            return Vec::new();
        }
        let waiting = Instant::now();
        let _span = crate::timeline::span("submit: waiting for the preludes' recording");
        let mut mail = mailbox();
        while mail.done.len() < self.handed {
            mail = DONE.wait(mail).unwrap_or_else(|e| e.into_inner());
        }
        debug_assert_eq!(mail.done.len(), self.handed, "preludes of two submissions at once");
        self.handed = 0;
        add(4, waiting);
        std::mem::take(&mut mail.done)
    }

    /// Waits for the recordings and puts each in its place in `lists`.
    pub(super) fn join(mut self, lists: &mut [Option<ID3D12CommandList>]) {
        for (slot, prelude) in self.wait() {
            lists[slot] = prelude;
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.wait();
    }
}

/// Its line, with the frame-rate line's (per frame over `frames`).
pub(super) fn line(frames: f64) {
    let s: [f64; 6] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if s[0] == 0.0 {
        return;
    }
    tracing::info!(
        "preludes per frame (DILIH_ASYNC_PRELUDES={}): {:.1} preludes; planned on the submitting thread {:.2} ms; recorded on the worker \
         {:.2} ms, on the submitting thread {:.2} ms; the submitting thread waited {:.2} ms for the worker; {:.1} submissions recorded \
         side by side",
        u8::from(on()),
        s[0],
        s[1] / 1000.0,
        s[2] / 1000.0,
        s[3] / 1000.0,
        s[4] / 1000.0,
        s[5],
    );
}

impl HostList {
    /// The first half of [`HostList::prelude`], on the submitting thread in the lists' order:
    /// what the prelude does, the textures' real states moved on; `None` if it does nothing.
    pub(super) fn prelude_plan(&self, submission: u64, uploads: &[crate::thinorder::Upload]) -> Option<Plan> {
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;
        let host_state = |state: u32| D3D12_RESOURCE_STATES(state as i32);
        // (`DILIH_GPU_DETILE`) The detilings on the card this list's copies
        // read, those no earlier prelude of the submission recorded; those of
        // the uploads copied here first.
        let detiles: Vec<_> = uploads
            .iter()
            .map(|u| &u.staging)
            .chain(self.deferred().detiles.iter())
            .filter(|s| s.detile_due(submission))
            .cloned()
            .collect();
        let states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        // The copies (depth texture, twin, whether into the twin); the
        // sides are then as this list leaves them.
        let mut syncs = Vec::new();
        let twins = self.twins.lock().unwrap_or_else(|e| e.into_inner());
        for u in twins.values() {
            let real = u.twin.behind.load(Ordering::Relaxed);
            let mut behind = [real & 1 != 0, real & 2 != 0];
            for side in [0, 1] {
                if u.needs[side] && behind[side] {
                    syncs.push((u.depth.clone(), u.twin.clone(), side == 1));
                    behind = [false; 2];
                }
            }
            let left = [0, 1].map(|side| u.behind[side].unwrap_or(behind[side]));
            let left = u32::from(left[0]) | (u32::from(left[1]) << 1);
            u.twin.behind.store(left, Ordering::Relaxed);
        }
        drop(twins);
        // A copy runs with its textures in the copy states: each moves
        // there from its real state, and from there to the state the list
        // starts with (back to its real state if the list does not use it).
        let mut to_copy = Vec::new();
        let mut barriers = Vec::new();
        let mut copying = std::collections::HashMap::new();
        for (depth, twin, colour) in &syncs {
            let (from, to) = if *colour {
                (depth, &twin.colour)
            } else {
                (&twin.colour, depth)
            };
            for (texture, state) in [(from, COPY_SOURCE), (to, COPY_DEST)] {
                let key = std::sync::Arc::as_ptr(texture) as usize;
                let real = texture.state.load(Ordering::Relaxed);
                copying.insert(key, state);
                if real != state {
                    to_copy.push(transition(
                        &texture.texture,
                        host_state(real),
                        host_state(state),
                    ));
                    if !states.contains_key(&key) {
                        barriers.push(transition(
                            &texture.texture,
                            host_state(state),
                            host_state(real),
                        ));
                    }
                }
            }
        }
        // (`DILIH_THIN_UPLOAD_ORDER`) The uploads copied ahead: each host copy
        // moves to the copy destination once, and on as above. A first upload
        // begins with an aliasing barrier, as the list's own does
        // (`crate::texture::record_upload`).
        let mut aliasing = Vec::new();
        let mut ahead = Vec::new();
        for upload in uploads {
            let copy = &upload.copy;
            let key = std::sync::Arc::as_ptr(copy) as usize;
            match copying.get(&key).copied() {
                Some(COPY_DEST) => {}
                Some(_) => {
                    crate::thinorder::upload_skipped();
                    continue;
                }
                None => {
                    copying.insert(key, COPY_DEST);
                    let real = copy.state.load(Ordering::Relaxed);
                    if real != COPY_DEST {
                        to_copy.push(transition(&copy.texture, host_state(real), host_state(COPY_DEST)));
                        if !states.contains_key(&key) {
                            barriers.push(transition(&copy.texture, host_state(COPY_DEST), host_state(real)));
                        }
                    }
                }
            }
            if upload.staging.never_uploaded() && crate::pool::first_upload_aliases(&copy.texture) {
                aliasing.push(D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                            pResourceBefore: std::mem::ManuallyDrop::new(None),
                            // SAFETY: a borrowed pointer the barrier never releases.
                            pResourceAfter: unsafe { std::mem::transmute_copy(&copy.texture) },
                        }),
                    },
                });
            }
            ahead.push(upload);
        }
        barriers.extend(states.iter().filter_map(|(key, (first, last, copy))| {
            let real = copy.state.swap(*last, Ordering::Relaxed);
            let real = copying.get(key).copied().unwrap_or(real);
            (real != *first)
                .then(|| transition(&copy.texture, host_state(real), host_state(*first)))
        }));
        drop(states);
        if barriers.is_empty() && syncs.is_empty() && detiles.is_empty() && ahead.is_empty() {
            return None;
        }
        // The uploads copied ahead are noted now, in the lists' order (`crate::thinonce`'s books
        // are this thread's), before anything reads the notes (`crate::thinonce::settle`).
        for upload in &ahead {
            crate::thinonce::copied_ahead(&upload.staging, &upload.copy.texture);
            crate::thinstale::copied_ahead(&upload.staging, &upload.copy, submission);
        }
        let ahead = ahead.into_iter().map(|u| (u.staging.clone(), u.copy.clone())).collect();
        Some(Plan { detiles, aliasing, to_copy, syncs, ahead, barriers })
    }

    /// The second half of [`HostList::prelude`]: `plan` recorded into the list's own prelude list
    /// (made at its first prelude). Touches nothing but that list and its allocator.
    pub(super) fn record_prelude(&self, plan: &Plan) -> Option<ID3D12CommandList> {
        let Some((allocator, list)) = self
            .prelude
            .get_or_init(|| host().and_then(|h| h.make_prelude()))
        else {
            fail(format_args!("no host list for a state prelude"));
        };
        // SAFETY: the prelude is not executing (every submission is waited
        // for); the textures are live.
        let recorded = unsafe {
            allocator.Reset().and_then(|()| {
                list.Reset(allocator, None)?;
                for staging in &plan.detiles {
                    staging.record_detile(list);
                }
                if !plan.aliasing.is_empty() {
                    list.ResourceBarrier(&plan.aliasing);
                }
                if !plan.to_copy.is_empty() {
                    list.ResourceBarrier(&plan.to_copy);
                }
                for (depth, twin, colour) in &plan.syncs {
                    record_twin_copy(list, &depth.texture, twin, *colour);
                }
                for (staging, copy) in &plan.ahead {
                    staging.record_copy_into(list, &copy.texture);
                }
                if !plan.barriers.is_empty() {
                    list.ResourceBarrier(&plan.barriers);
                }
                list.Close()
            })
        };
        if let Err(e) = recorded {
            fail(format_args!("a host state prelude did not record ({e})"));
        }
        list.cast().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(list: usize) -> Job {
        let plan = Plan { detiles: Vec::new(), aliasing: Vec::new(), to_copy: Vec::new(), syncs: Vec::new(), ahead: Vec::new(), barriers: Vec::new() };
        Job { list: list as *const HostList, plan, slot: 0 }
    }

    /// One list's two preludes are never recorded at once: they share its prelude list.
    #[test]
    fn a_list_with_two_preludes_is_recorded_in_order() {
        assert!(all_apart(&[]));
        assert!(all_apart(&[job(8)]));
        assert!(all_apart(&[job(8), job(16), job(24)]));
        assert!(!all_apart(&[job(8), job(16), job(8)]));
        assert!(!side_by_side(&[job(8), job(8)], false));
    }

    /// Side by side only from two, and not with detiling on the card among them.
    #[test]
    fn side_by_side_from_two_apart_lists() {
        assert!(!side_by_side(&[job(8)], false));
        assert!(side_by_side(&[job(8), job(16)], false));
        // No detiling planned: the detiler alone does not hold them back.
        assert!(side_by_side(&[job(8), job(16)], true));
    }

    /// The join puts each recording handed back at the slot its job was given, takes them all,
    /// and a submission with nothing handed over waits for nothing.
    #[test]
    fn recordings_go_back_to_their_places() {
        let mut lists: Vec<Option<ID3D12CommandList>> = vec![None; 4];
        Pending::new().join(&mut lists);
        // (Stand-ins for two recordings handed back: only the slots are read.)
        mailbox().done.extend([(1, None), (3, None)]);
        Pending { handed: 2 }.join(&mut lists);
        assert!(lists.iter().all(Option::is_none));
        assert!(mailbox().done.is_empty());
    }

    /// The plan moves the textures' real states on, once, in the lists' order; the recording,
    /// here or on the worker, is the prelude, and goes back to the place left for it.
    #[test]
    fn a_plan_recorded_by_the_worker_is_the_prelude() {
        const UAV: u32 = 0x8;
        let Some(host) = host() else {
            return; // no host GPU
        };
        let list = host.new_list().expect("a host list");
        list.close();
        let buffer = host.uav_buffer(1 << 16).expect("a buffer");
        let copy = Arc::new(crate::resource::HostTexture::for_tests(buffer, 0));
        list.states.lock().unwrap().insert(Arc::as_ptr(&copy) as usize, (UAV, UAV, copy.clone()));
        let plan = list.prelude_plan(1, &[]).expect("a barrier from the common state");
        assert_eq!(plan.barriers.len(), 1);
        assert_eq!(copy.state.load(Ordering::Relaxed), UAV, "moved on by the plan, before any recording");
        // Planned again: the texture is where the list starts it, so there is no prelude.
        assert!(list.prelude_plan(2, &[]).is_none());
        assert!(list.record_prelude(&plan).is_some());
        copy.state.store(0, Ordering::Relaxed);
        let job = plan_job(&list, 3);
        let mut lists: Vec<Option<ID3D12CommandList>> = vec![None; 3];
        let mut pending = Pending::new();
        pending.hand(job);
        pending.join(&mut lists);
        assert!(lists[0].is_none() && lists[1].is_none() && lists[2].is_some());
    }

    fn plan_job(list: &HostList, submission: u64) -> Job {
        plan(list, submission, &[], 2).expect("a barrier")
    }
}
