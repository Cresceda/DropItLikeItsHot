//! Host pipelines are made by workers, not by the title thread that first
//! records a draw with them. Translating a shader and the host driver's
//! compile take from milliseconds to seconds each (structurisation of the
//! biggest compute programs ~0.4 s, some driver compiles 3.4 s), and Grand
//! Theft Auto VI's first world frame wants over 1,200 new pipelines: made
//! on its recording threads, that frame took more than 30 s and the
//! title's GPU watchdog ended the run (decision 0007, "Pipelines made off
//! the title's threads").
//!
//! A first use queues the pipeline and waits for it within a budget per
//! frame, so the cheap ones (menus, one-off passes such as a colour-grading
//! bake) are there at once as before; past the budget a draw or dispatch
//! whose pipeline is not ready is dropped, as an untranslated one is.
//!
//! shortcut: the budget (half a second of waiting per title frame) is a
//! guess; a pass the title runs only once and whose pipeline takes longer
//! is lost.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queued: AtomicBool,
    made: OnceLock<Option<HostPipeline>>,
    /// What identifies it across runs (shader containers and state), and
    /// whether a draw has requested it yet.
    key: String,
    used: AtomicBool,
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let mut key = blake3::Hasher::new();
        for s in &shaders {
            key.update(s.stage.as_bytes());
            key.update(s.hash.as_bytes());
        }
        key.update(graphics.as_ref().map(|g| g.describe()).unwrap_or_default().as_bytes());
        Pending {
            shaders,
            graphics,
            queued: AtomicBool::new(false),
            made: OnceLock::new(),
            key: key.finalize().to_hex()[..32].to_owned(),
            used: AtomicBool::new(false),
        }
    }

    fn make(&self) {
        self.made
            .get_or_init(|| HostPipeline::new(&self.shaders, self.graphics.as_deref()));
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
const BUDGET: Duration = Duration::from_millis(500);

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    // A setup pass may run only once. Remember its first request even if
    // this frame exhausts the compilation budget before it becomes ready.
    if !p.used.swap(true, Ordering::Relaxed) {
        super::library::note_used(&p.key);
    }
    if p.made.get().is_none() {
        start(p, true);
        wait(p, crate::frame::current());
    }
    p.made.get()?.as_ref()
}

/// Queues `p` for the workers, once.
fn start(p: &Arc<Pending>, priority: bool) {
    if !p.queued.swap(true, Ordering::Relaxed) {
        PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        queue(p.clone(), priority);
    } else if priority {
        work_queue().promote(p);
    }
}

/// At the title's creation of a pipeline: starts it at once if an earlier
/// run drew with it (during loading, so the world's first frames find it).
pub(crate) fn early(p: &Arc<Pending>) {
    if !p.shaders.is_empty() && super::library::wanted_early(&p.key) {
        super::library::EARLY.fetch_add(1, Ordering::Relaxed);
        start(p, false);
    }
}

/// Waits for `p` while frame `frame` has budget left.
fn wait(p: &Pending, frame: u64) {
    static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
    static WAITED_US: AtomicU64 = AtomicU64::new(0);
    if FRAME.swap(frame, Ordering::Relaxed) != frame {
        WAITED_US.store(0, Ordering::Relaxed);
    }
    let left = BUDGET.saturating_sub(Duration::from_micros(WAITED_US.load(Ordering::Relaxed)));
    let started = Instant::now();
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
    WAITED_US.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// Bounded compilation concurrency, with first-use work ahead of speculative preloads.
#[derive(Default)]
struct WorkQueue {
    jobs: Mutex<std::collections::VecDeque<(Arc<Pending>, bool)>>,
    ready: Condvar,
}

impl WorkQueue {
    fn promote(&self, pending: &Arc<Pending>) {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = jobs.iter().position(|(p, _)| Arc::ptr_eq(p, pending)) {
            // Repeated draws must not move an already urgent job ahead of
            // earlier first-use work: that can starve world setup passes.
            if jobs[index].1 { return; }
            let (job, _) = jobs.remove(index).unwrap();
            let at = jobs.iter().position(|(_, urgent)| !urgent).unwrap_or(jobs.len());
            jobs.insert(at, (job, true));
            self.ready.notify_one();
        }
    }
}

fn worker_count(cpus: usize, requested: Option<&str>) -> usize {
    requested.and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0).unwrap_or(2).clamp(1, cpus.clamp(1, 16))
}

fn work_queue() -> &'static Arc<WorkQueue> {
    static QUEUE: OnceLock<Arc<WorkQueue>> = OnceLock::new();
    QUEUE.get_or_init(|| {
        let queue = Arc::new(WorkQueue::default());
        let cpus = std::thread::available_parallelism().map_or(2, usize::from);
        let requested = std::env::var("VICTORY_PIPELINE_THREADS").ok();
        let workers = worker_count(cpus, requested.as_deref());
        tracing::info!(workers, "ProjectAmericas pipeline compilation budget");
        let mut started = 0;
        for i in 0..workers {
            let queue = queue.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("victory-pipelines-{i}"))
                .stack_size(16 << 20)
                .spawn(move || {
                    // SAFETY: a plain call on our own thread.
                    unsafe {
                        use windows::Win32::System::Threading::*;
                        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                    }
                    loop {
                        let p = {
                            let mut jobs = queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
                            while jobs.is_empty() {
                                jobs = queue.ready.wait(jobs).unwrap_or_else(|e| e.into_inner());
                            }
                            jobs.pop_front().unwrap().0
                        };
                        // A released title pipeline should not consume driver memory just for a preload.
                        if Arc::strong_count(&p) > 1 { p.make(); }
                        if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
                            drained();
                        } else {
                            super::library::save(false);
                        }
                    }
                });
            match spawned {
                Ok(_) => started += 1,
                Err(e) => tracing::warn!(error = %e, "no pipeline worker"),
            }
        }
        assert!(started > 0, "no pipeline compilation worker could be started");
        queue
    })
}

fn queue(p: Arc<Pending>, priority: bool) {
    let queue = work_queue();
    let mut jobs = queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
    let at = if priority {
        jobs.iter().position(|(_, urgent)| !urgent).unwrap_or(jobs.len())
    } else {
        jobs.len()
    };
    jobs.insert(at, (p, priority));
    queue.ready.notify_one();
}

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: logged after a batch of 10 or more, and
/// the cache saved (at most every 20 s).
fn drained() {
    use super::library::{EARLY, LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::info!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            "host pipelines all made"
        );
    }
    super::library::save(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compilation_concurrency_is_bounded_and_configurable() {
        assert_eq!(worker_count(16, None), 2);
        assert_eq!(worker_count(1, None), 1);
        assert_eq!(worker_count(8, Some("4")), 4);
        assert_eq!(worker_count(8, Some("0")), 2);
        assert_eq!(worker_count(8, Some("bad")), 2);
        assert_eq!(worker_count(8, Some("999")), 8);
    }

    #[test]
    fn first_use_moves_a_preload_ahead_of_other_work() {
        let q = WorkQueue::default();
        let a = Arc::new(Pending::new(Vec::new(), None));
        let b = Arc::new(Pending::new(Vec::new(), None));
        q.jobs.lock().unwrap().extend([(a.clone(), false), (b.clone(), false)]);
        q.promote(&b);
        let mut jobs = q.jobs.lock().unwrap();
        assert!(Arc::ptr_eq(&jobs.pop_front().unwrap().0, &b));
        assert!(Arc::ptr_eq(&jobs.pop_front().unwrap().0, &a));
    }

    #[test]
    fn repeated_draws_do_not_reorder_first_use_work() {
        let q = WorkQueue::default();
        let a = Arc::new(Pending::new(Vec::new(), None));
        let b = Arc::new(Pending::new(Vec::new(), None));
        let preload = Arc::new(Pending::new(Vec::new(), None));
        q.jobs.lock().unwrap().extend([
            (a.clone(), true), (preload.clone(), false), (b.clone(), false),
        ]);
        q.promote(&b);
        q.promote(&b);
        let mut jobs = q.jobs.lock().unwrap();
        assert!(Arc::ptr_eq(&jobs.pop_front().unwrap().0, &a));
        assert!(Arc::ptr_eq(&jobs.pop_front().unwrap().0, &b));
        assert!(Arc::ptr_eq(&jobs.pop_front().unwrap().0, &preload));
    }

    /// A first use queues the pipeline and, within the budget, gets the
    /// worker's answer (here: no host pipeline for no shaders).
    #[test]
    fn first_use_is_made_by_a_worker() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        assert!(ready(&p).is_none());
        assert!(p.queued.load(Ordering::Relaxed));
        let started = Instant::now();
        while p.made.get().is_none() && started.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
        assert!(matches!(p.made.get(), Some(None)));
    }
}
