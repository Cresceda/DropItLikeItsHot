//! Host pipelines are made by workers, not by the title thread that first
//! records a draw with them. Translating a shader and the host driver's
//! compile take from milliseconds to seconds each (structurisation of the
//! biggest compute programs ~0.4 s, some driver compiles 3.4 s), and
//! the title's first world frame wants over 1,200 new pipelines: made
//! on its recording threads, that frame took more than 30 s and the
//! title's GPU watchdog ended the run (decision 0007, "Pipelines made off
//! the title's threads").
//!
//! A first use queues the pipeline and waits for it within a budget per
//! frame, so the cheap ones (menus, one-off passes such as a colour-grading
//! bake) are there at once as before; past the budget a draw or dispatch
//! whose pipeline is not ready is dropped, as an untranslated one is.
//!
//! The default budget is half a second per title frame. A pass the title runs
//! only once and whose pipeline takes longer is lost. Passes over the screen
//! (no vertex input, no depth) have workers and a longer budget of their own
//! ([`screen_budget`]): the title fills its lighting tables with such draws
//! once, at the world's first frame, and behind a world's worth of pipelines
//! they were dropped; that run had no lamps and no diffuse light to its end.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline, TargetFormats};

/// (`DILIH_PIPE_BOOST`, `DILIH_PIPE_NO_WAIT_SLOW_MS`) Pipelines a draw waits for.
mod boost;

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    /// Taken by a worker from [`Queue::slow`].
    was_slow: AtomicBool,
    made: OnceLock<Option<HostPipeline>>,
    /// With the driver compile guard running ([`super::driver_guard`]): a
    /// thread is building it ([`Pending::make`]); given back by
    /// [`worker_lost`] when that thread's compile faulted.
    claimed: AtomicBool,
    /// What identifies it across runs (shader containers and state), and
    /// whether a draw or dispatch has requested it yet.
    key: String,
    used: AtomicBool,
    /// A pass over the screen ([`GraphicsState::screen_pass`]) or a confirmed
    /// opening-scene / bake producer that must never sit behind cold RT shaders;
    /// with `DILIH_COMPUTE_FIRST=1`, a compute pipeline too ([`compute_first`]); with
    /// `DILIH_COLOUR_FIRST=1`, a colour draw over a depth pass ([`colour_first`]).
    screen: bool,
    /// Waited for as a pass over the screen only because `DILIH_COMPUTE_FIRST` or
    /// `DILIH_COLOUR_FIRST` says so: in play its wait is a play wait ([`super::playwait`]). A
    /// true pass over the screen or a bake producer is not one of these.
    promoted: bool,
    /// A wait in play ended without it ([`super::playwait`]): not waited for again.
    outlasted: AtomicBool,
    /// (`DILIH_PIPE_BOOST`) The thread id of the worker making it (0: none).
    maker: AtomicU32,
    /// Confirmed first-scene / bake producer prepared early even on a cold cache.
    scene_input: bool,
    /// Why this pipeline is intentionally skipped (e.g. RT resolve without BVH).
    left_out: Option<&'static str>,
    /// Left out only for want of ray-tracing structures (one of [`FAMILIES`]:
    /// a material's `CS_RaytracingResolve`, the probes' ray activation), not
    /// by `DILIH_LEAVE_OUT`: a request for it is listed as a use all the same
    /// ([`ready`]), so that `dilih warm --used` makes it and a run with native RT
    /// starts it early instead of compiling ~1,000 of them at their first hits.
    for_rays: bool,
    /// Which of the programs left out by name ([`FAMILIES`]) it is
    /// one of, made or not: for the per-frame counters.
    #[cfg(feature = "diagnostics")]
    pub(crate) family: Option<usize>,
    /// (diagnostics) When it was first queued, its draws and
    /// dispatches dropped since the last report, and whether the report
    /// already follows it ([`note_dropped`]).
    #[cfg(feature = "diagnostics")]
    queued_at: OnceLock<Instant>,
    #[cfg(feature = "diagnostics")]
    drops: AtomicU64,
    #[cfg(feature = "diagnostics")]
    followed: AtomicBool,
    /// The formats its state declares for what a draw draws into (zeros without a
    /// graphics state), and the same shaders and state for other formats bound at a draw
    /// ([`for_formats`]): a chain, one link per set of formats met.
    pub(crate) formats: TargetFormats,
    variant: OnceLock<Arc<Pending>>,
    /// Its programs' names for the pass times (`DILIH_PASS_TIMES`),
    /// made on first use ([`Pending::label`]).
    #[cfg(feature = "diagnostics")]
    label: OnceLock<Arc<str>>,
    /// Its name for the pipeline profile (`DILIH_PSO_PROF`), made on first
    /// use ([`Pending::prof_label`]).
    prof_label: OnceLock<Arc<str>>,
}

fn named(shaders: &[Arc<Shader>], name: &[u8]) -> bool {
    shaders
        .iter()
        .any(|s| s.stage == "compute" && s.container.windows(name.len()).any(|w| w == name))
}

/// The programs [`left_out`] leaves out by name, the only such list in
/// this tree: one per material (`billboard_nobump:CS_RaytracingResolve_*`,
/// `cloth_default:...`; ~1,000) that shades the hits of the title's rays, and
/// the screen probes' program that activates their rays.
pub(crate) const FAMILIES: [&str; 2] = ["CS_RaytracingResolve", "CS_ScreenProbes_ActivateRays"];

/// (diagnostics) Per family: dispatches run, dropped; indirect ones
/// run, dropped; since the last report.
#[cfg(feature = "diagnostics")]
pub(crate) static FAMILY_RUNS: [[AtomicU64; 4]; 2] = [const { [const { AtomicU64::new(0) }; 4] }; 2];

fn family(shaders: &[Arc<Shader>]) -> Option<usize> {
    FAMILIES.iter().position(|name| named(shaders, name.as_bytes()))
}

fn leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let mut hashes: Vec<String> = std::env::var("DILIH_LEAVE_OUT")
            .unwrap_or_default()
            .split(',')
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .collect();
        // `DILIH_MOTION_BLUR=0`: the title's motion-blur programs too (`crate::passsize`).
        let blur = crate::passsize::motion_blur_left_out(std::env::var("DILIH_MOTION_BLUR").ok().as_deref());
        if !blur.is_empty() {
            tracing::info!(programs = blur.len(), "the title's motion blur left out (DILIH_MOTION_BLUR=0)");
            hashes.extend(blur.iter().map(|h| (*h).to_owned()));
        }
        // (`DILIH_AMD_GLASS_PREPASS`) On AMD cards the glass's alpha prepass (`crate::amdguard`).
        if crate::amdguard::glass_prepass_left_out() && !hashes.iter().any(|h| h == crate::amdguard::GLASS_PREPASS) {
            hashes.push(crate::amdguard::GLASS_PREPASS.to_owned());
        }
        hashes
    })
}

/// Whether one of `shaders` is named in `DILIH_LEAVE_OUT`.
fn listed(shaders: &[Arc<Shader>]) -> bool {
    !leave_out().is_empty() && shaders.iter().any(|s| leave_out().contains(&s.hash))
}

fn left_out(shaders: &[Arc<Shader>], family: Option<usize>) -> Option<&'static str> {
    if listed(shaders) {
        return Some("named in DILIH_LEAVE_OUT, left out");
    }
    static SKIP_RT_RESOLVE: OnceLock<bool> = OnceLock::new();
    let skip_rt = *SKIP_RT_RESOLVE.get_or_init(|| {
        // (RT v2, `DILIH_HW_RT`/`DILIH_RT_V2`: hardware ray tracing has real
        // structures too, so the hit shading runs; it had been left out and the bounced light
        // was black.) `DILIH_RT_V2_RESOLVE=0` (diagnostic, bisecting): under RT v2 the hit
        // shading is left out again, as without structures (unset: made).
        let rt_v2_resolve = !std::env::var_os("DILIH_RT_V2_RESOLVE").is_some_and(|v| v == "0");
        let builder = std::env::var_os("DILIH_BVH_BUILDER").is_some_and(|v| v == "1")
            || (crate::hwrt::requested() && rt_v2_resolve);
        // Without BVH, ~1,000 CS_RaytracingResolve shaders shade no hits while
        // clogging the cold compiler queue; skip unless DILIH_RT_RESOLVE=1.
        let skip = !builder && std::env::var_os("DILIH_RT_RESOLVE").is_none_or(|v| v == "0");
        tracing::info!(
            left_out = skip,
            builder,
            rt_v2_resolve,
            "programs left out by name: CS_RaytracingResolve (shades the hits of the title's rays, one per material) \
             is left out while the ray-tracing structure builder is off (DILIH_BVH_BUILDER=1 or DILIH_RT_RESOLVE=1: made); \
             its dispatches count as 'left out by name', not 'being made'"
        );
        skip
    });
    if skip_rt && family == Some(0) {
        return Some("shades ray-tracing hits without BVH, left out (DILIH_RT_RESOLVE=1: made)");
    }
    static SKIP_ACTIVATE_RAYS: OnceLock<bool> = OnceLock::new();
    let skip_activate = *SKIP_ACTIVATE_RAYS.get_or_init(|| {
        // (Native RT: real structures, so the probes' rays are activated as with the builder.)
        let builder = std::env::var_os("DILIH_BVH_BUILDER").is_some_and(|v| v == "1") || crate::hwrt::requested();
        if builder {
            return std::env::var_os("DILIH_ACTIVATE_RAYS").is_some_and(|v| v == "0");
        }
        // `DILIH_PROBE_RAYS` (on by default here, with no ray tracing asked for): made, against
        // empty structures, so the probes' buffers are written each frame and not left stale.
        if dilih_shader::emit::probe_rays() {
            return false;
        }
        std::env::var_os("DILIH_ACTIVATE_RAYS").is_none_or(|v| v == "0")
    });
    if skip_activate && family == Some(1) {
        return Some("ray activation shader without BVH, left out (DILIH_ACTIVATE_RAYS=1: made)");
    }
    None
}

/// Confirmed first-scene producers. Prepare these at creation even on a cold
/// launch so cutscene lighting, tiling, and bakes never miss their first frame.
fn scene_input(shaders: &[Arc<Shader>]) -> bool {
    shaders.iter().any(|s| {
        matches!(
            s.hash.as_str(),
            "970c4fbb3b017c0e"
                | "068c90badc86f1fd"
                | "e4a7e088c7780ce8"
                | "ebe4e53f031f5249"
                | "2cc4c197ee29e291"
                | "369cbe906ea72764"
        ) || crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str())
    })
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
        let scene_input = scene_input(&shaders);
        let runs_once = (graphics.as_ref().is_some_and(|g| g.screen_pass())
            && shaders.iter().all(|s| s.stage != "mesh"))
            || scene_input;
        let screen = runs_once
            || (compute_first() && is_compute(&shaders))
            || (colour_first() && graphics.as_ref().is_some_and(|g| g.over_depth()))
            || cull_chain(&shaders);
        let family = family(&shaders);
        let left_out = left_out(&shaders, family);
        let for_rays = family.is_some() && left_out.is_some() && !listed(&shaders);
        Pending {
            #[cfg(feature = "diagnostics")]
            family,
            #[cfg(feature = "diagnostics")]
            queued_at: OnceLock::new(),
            #[cfg(feature = "diagnostics")]
            drops: AtomicU64::new(0),
            #[cfg(feature = "diagnostics")]
            followed: AtomicBool::new(false),
            formats: graphics.as_ref().map_or([0; 9], |g| g.formats()),
            variant: OnceLock::new(),
            screen,
            promoted: screen && !runs_once,
            outlasted: AtomicBool::new(false),
            maker: AtomicU32::new(0),
            scene_input,
            left_out,
            for_rays,
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            was_slow: AtomicBool::new(false),
            made: OnceLock::new(),
            claimed: AtomicBool::new(false),
            key: key.finalize().to_hex()[..32].to_owned(),
            used: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            label: OnceLock::new(),
            prof_label: OnceLock::new(),
        }
    }

    /// What the pass times call it: each stage's program name as its
    /// container carries it (`group:CS_Name_hash`), or the stage and hash
    /// where it carries none; `builder` puts `bvh-builder` in front (the
    /// console's structure builder's stages).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn label(&self, builder: bool) -> Arc<str> {
        self.label
            .get_or_init(|| {
                let parts: Vec<String> = self
                    .shaders
                    .iter()
                    .map(|s| program_name(&s.container).unwrap_or_else(|| format!("{} {}", s.stage, s.hash)))
                    .collect();
                let text = parts.join(" + ");
                Arc::from(if builder { format!("bvh-builder {text}") } else { text })
            })
            .clone()
    }

    /// What the pipeline profile calls it ([`prof_text`]).
    pub(crate) fn prof_label(&self, builder: bool) -> Arc<str> {
        self.prof_label
            .get_or_init(|| {
                let parts: Vec<(&str, &str, Option<String>)> =
                    self.shaders.iter().map(|s| (s.stage, s.hash.as_str(), program_name(&s.container))).collect();
                Arc::from(prof_text(&parts, builder))
            })
            .clone()
    }

    pub(super) fn key(&self) -> &str {
        &self.key
    }

    fn make(&self) {
        if super::driver_guard::installed() {
            self.make_claimed();
        } else {
            self.made.get_or_init(|| self.build());
        }
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }

    /// The host pipeline's build, timed and counted.
    fn build(&self) -> Option<HostPipeline> {
        let began = Instant::now();
        let made = HostPipeline::new(&self.shaders, self.graphics.as_deref());
        super::library::note_time(&self.key, began.elapsed().as_millis() as u64);
        // A creation that fails is final: `made` holds `None`
        // (the reason was logged by `HostPipeline::new`), never "being made".
        if made.is_none() {
            FAILED.fetch_add(1, Ordering::Relaxed);
        }
        MADE_RECENT.fetch_add(1, Ordering::Relaxed);
        made
    }

    /// [`Pending::make`] with the driver compile guard running: not inside
    /// `OnceLock::get_or_init`, since a worker the driver faulted under never
    /// leaves the build and anyone else asking would wait on it for good. The
    /// first thread claims the build; others wait for `made` (as a second
    /// caller of `get_or_init` would), and are woken when it is set, also by
    /// [`worker_lost`].
    fn make_claimed(&self) {
        if self.made.get().is_some() {
            return;
        }
        if !self.claimed.swap(true, Ordering::AcqRel) {
            let made = self.build();
            let _ = self.made.set(made);
            return;
        }
        let (lock, done) = &DONE;
        let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
        while self.made.get().is_none() {
            // (Timed: a claim given back for another worker to build is
            // looked at again, and so is a wake that came before the wait.)
            held = done.wait_timeout(held, Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
            if self.made.get().is_none() && !self.claimed.swap(true, Ordering::AcqRel) {
                drop(held);
                let made = self.build();
                let _ = self.made.set(made);
                return;
            }
        }
    }
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    // A pipeline left out by name is never queued and never made: it
    // was counted as "being made" for whole runs (~600 dispatches a frame).
    if let Some(why) = p.left_out {
        return Some(format!("left out by name: {}", FAMILIES[p.family.unwrap_or(0)]) + ", " + why);
    }
    match p.made.get() {
        Some(Some(_)) => None,
        // Never queued: the draw went to a variant for its bound
        // formats (`for_formats`), which is what is not there.
        None if p.queue_state.load(Ordering::Relaxed) == NOT_QUEUED => {
            Some("its variant for the bound render target formats is not there (DILIH_TARGET_VARIANTS)".into())
        }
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

/// (#75) Whether `p`, or a variant of it for other formats, is queued and not made yet: a draw
/// dropped for it waits on compilation, not on a refusal or a name left out.
pub(crate) fn being_made(p: &Pending) -> bool {
    let mut at = Some(p);
    std::iter::from_fn(|| {
        let q = at?;
        at = q.variant.get().map(|v| &**v);
        Some(q)
    })
    .take(65)
    .any(|q| q.left_out.is_none() && q.made.get().is_none() && q.queue_state.load(Ordering::Relaxed) != NOT_QUEUED)
}

/// (#109) Why a draw or dispatch of `p` was dropped while not [`being_made`]: 0 left out by
/// name, 1 its creation (or a variant's) ended without a host pipeline, 2 a host pipeline is
/// there and the draw itself could not be set up.
pub(crate) fn drop_kind(p: &Pending) -> usize {
    if p.left_out.is_some() {
        return 0;
    }
    let mut at = Some(p);
    let failed = std::iter::from_fn(|| {
        let q = at?;
        at = q.variant.get().map(|v| &**v);
        Some(q)
    })
    .take(65)
    .any(|q| matches!(q.made.get(), Some(None)));
    if failed { 1 } else { 2 }
}

/// The hashes of the shaders `p` is made of.
pub(crate) fn hashes(p: &Pending) -> String {
    let hashes: Vec<&str> = p.shaders.iter().map(|s| s.hash.as_str()).collect();
    hashes.join("+")
}

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
fn wait_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("DILIH_PIPELINE_WAIT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(500);
        tracing::info!(millis, "host pipeline wait budget per frame");
        Duration::from_millis(millis)
    })
}

/// As [`wait_budget`], for passes over the screen (`DILIH_SCREEN_WAIT_MS`,
/// 10 s; 0: like the others). Below the title's 30 s watchdog.
fn screen_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("DILIH_SCREEN_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10_000);
        Duration::from_millis(millis)
    })
}

/// (#75) `DILIH_COMPUTE_FIRST=1`: compute pipelines are queued and waited for as passes
/// over the screen are. The skinning passes are compute: one dropped while its pipeline is
/// made leaves its characters T-posed. Off by default: a first use can hold the frame.
fn compute_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DILIH_COMPUTE_FIRST").is_some_and(|v| v == "1");
        tracing::info!(on, "compute pipelines queued and waited for as passes over the screen (DILIH_COMPUTE_FIRST)");
        on
    })
}

/// (#86) `DILIH_COLOUR_FIRST=1`: colour draws over a depth pass ([`GraphicsState::over_depth`],
/// a G-buffer pass after its depth prepass) are queued and waited for as passes over the
/// screen are. One dropped while its pipeline is made leaves its object drawn in depth and
/// black (signs, buildings, an ATM). Off by default: a first use can hold the frame.
fn colour_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DILIH_COLOUR_FIRST").is_some_and(|v| v == "1");
        tracing::info!(on, "colour draws over a depth pass queued and waited for as passes over the screen (DILIH_COLOUR_FIRST)");
        on
    })
}

/// (`DILIH_CULL_FIRST`, on) Whether `shaders` are a compute pipeline of the title's culling
/// chain ([`crate::cullwatch`]: its depth pyramid, culling and count resets): queued and
/// waited for as passes over the screen are, as all compute is with `DILIH_COMPUTE_FIRST`. One
/// dropped while it is made leaves the indirect mesh draws with another frame's counts: objects
/// pop in late or vanish for frames.
fn cull_chain(shaders: &[Arc<Shader>]) -> bool {
    is_compute(shaders) && shaders.iter().any(|s| s.cull.chain()) && crate::cullwatch::cull_first()
}

/// Whether `shaders` are those of a compute pipeline.
fn is_compute(shaders: &[Arc<Shader>]) -> bool {
    matches!(shaders, [s] if s.stage == "compute")
}

/// Whether passes over the screen go before the others.
fn screens_first() -> bool {
    !screen_budget().is_zero()
}

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// Pipelines made again for the formats bound at a draw, since the start.
pub(crate) static VARIANTS: AtomicU64 = AtomicU64::new(0);

/// Whether a draw into views of other formats than its pipeline declares gets a host
/// pipeline for those formats ([`for_formats`]); `DILIH_TARGET_VARIANTS=0` sends such a
/// draw with the title's pipeline, as before.
fn variants_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_TARGET_VARIANTS").is_none_or(|v| v != "0"))
}

/// The host pipeline for a draw with `p` into views of the formats `bound`, which `p` does
/// not declare (`host::formats_differ`): that of the same shaders and state for those
/// formats, a pipeline like the title's own (queued at its first draw, the draw dropped
/// while it is not there, [`ready`]).
#[cold]
pub(crate) fn for_formats<'a>(p: &'a Arc<Pending>, bound: &TargetFormats) -> Option<&'a HostPipeline> {
    match p.graphics.as_deref() {
        Some(g) if variants_on() => ready(variant(p, g, &super::host::formats_for(&p.formats, bound), true)),
        _ => ready(p),
    }
}

/// The pipeline of `p`'s shaders and its state `g` for the formats `bound`: found in the
/// chain that starts at `p`, or added to it. One added for a draw (`drawn`) is logged,
/// once per pipeline and formats, and listed for the next run's early start
/// (`library::note_variant`); with `DILIH_PSO_VARIANTS` on (the default) every one
/// added is written in the pipeline book under its own key, for `dilih warm`.
fn variant<'a>(p: &'a Arc<Pending>, g: &GraphicsState, bound: &TargetFormats, drawn: bool) -> &'a Arc<Pending> {
    let mut at = p;
    for _ in 0..64 {
        let next = at.variant.get_or_init(|| {
            if drawn {
                let so_far = VARIANTS.fetch_add(1, Ordering::Relaxed) + 1;
                tracing::info!(
                    pipeline = ?p.shaders.iter().map(|s| s.hash.as_str()).collect::<Vec<_>>(),
                    declared = ?p.formats,
                    bound = ?bound,
                    so_far,
                    "a pipeline is made again for the render target formats bound at its draw (eight render targets, then depth; DILIH_TARGET_VARIANTS=0: the draw goes out with the title's pipeline)"
                );
                super::library::note_variant(&p.key, bound);
            }
            let v = Arc::new(Pending::new(p.shaders.clone(), Some(Box::new(g.with_formats(bound)))));
            // (A sample-mask variant is not booked: `dilih warm` would make it with the plain
            // translation.)
            if super::library::variants_on() && !v.shaders.iter().any(|s| s.masked) {
                super::known::note(&v.key, &v.shaders, v.graphics.as_deref());
            }
            v
        });
        if next.formats == *bound {
            return next;
        }
        at = next;
    }
    p
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    if p.left_out.is_some() {
        // Asked for though left out for want of ray-tracing structures: a
        // use for the next warm-up and the next run with them ([`Pending::for_rays`]).
        if p.for_rays && !p.used.load(Ordering::Relaxed) && !p.used.swap(true, Ordering::Relaxed) {
            super::library::note_used(&p.key);
        }
        return None;
    }
    // A still-pending pipeline was requested by the title too. Prewarm it
    // on the next launch, even if this run never got to use it.
    if !p.used.load(Ordering::Relaxed) && !p.used.swap(true, Ordering::Relaxed) {
        super::library::note_used(&p.key);
    }
    if p.made.get().is_none() {
        start(p, REQUESTED);
        wait(p, crate::frame::current());
    }
    p.made.get()?.as_ref()
}

/// (`DILIH_SAMPLE_MASK`) The host pipeline of `p`, or of its variant for the formats `bound`
/// when they are not those `p` declares (as [`for_formats`]), if it is made; else it is started
/// and `None` comes back at once: the draw takes the plain pipeline meanwhile (Darner's
/// `made_or_start`).
pub(crate) fn made_or_start<'a>(p: &'a Arc<Pending>, bound: &TargetFormats) -> Option<&'a HostPipeline> {
    let p = match p.graphics.as_deref() {
        Some(g) if variants_on() && p.formats != *bound && super::host::formats_differ(&p.formats, bound) => {
            variant(p, g, &super::host::formats_for(&p.formats, bound), true)
        }
        _ => p,
    };
    if p.left_out.is_some() {
        return None;
    }
    if let Some(made) = p.made.get() {
        return made.as_ref();
    }
    start(p, REQUESTED);
    None
}

/// Whether `p` is left out on purpose (no host pipeline is made for it).
pub(crate) fn is_left_out(p: &Pending) -> bool {
    p.left_out.is_some()
}

/// (`DILIH_SAMPLE_MASK`) A draw under the console's sample mask asked for the masked variant of
/// the title pipeline `plain` for the first time: noted on the early list under the plain
/// pipeline's key, which is known when the title creates the pipeline (the variant's own is
/// not, until a draw).
pub(crate) fn masked_drawn(plain: &Pending) {
    super::library::note_used(&masked_entry(&plain.key));
}

fn masked_entry(key: &str) -> String {
    format!("{key}+mask")
}

/// (`DILIH_SAMPLE_MASK`) Whether an earlier run drew with the sample-mask variant of `plain`: it
/// is made at the title's creation then, as the plain one is. Darner ee0136e (RTX 5080, after a
/// full preload): plain pipelines ~6 ms in play, the masked ones ~440 ms each at their first
/// draw. `DILIH_MASKED_EARLY=0`: made at the first masked draw only.
pub(crate) fn masked_wanted(plain: &Pending) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    super::sample_mask_on()
        && *ON.get_or_init(|| std::env::var_os("DILIH_MASKED_EARLY").is_none_or(|v| v != "0"))
        && plain.left_out.is_none()
        && super::library::listed(&masked_entry(&plain.key))
}

/// Makes `p` on this thread if it is not made yet (waiting for a worker
/// that is making it); whether it has a host pipeline.
pub(crate) fn now(p: &Arc<Pending>) -> bool {
    if p.left_out.is_some() {
        return false;
    }
    p.make();
    p.made.get().is_some_and(|made| made.is_some())
}

/// At the title's creation of a pipeline: starts it at once if an earlier
/// run drew with it (during loading, so the world's first frames find it),
/// or if it is a confirmed opening-scene / bake producer.
pub(crate) fn early(p: &Arc<Pending>) {
    // (For the watch over the library's saves: many in a second is loading.)
    super::library::CREATED.fetch_add(1, Ordering::Relaxed);
    if p.left_out.is_some() {
        return;
    }
    if !p.shaders.is_empty() && (p.scene_input || super::library::wanted_early(&p.key)) {
        super::library::EARLY.fetch_add(1, Ordering::Relaxed);
        start(p, if p.scene_input { REQUESTED } else { EARLY });
    }
    early_variants(p);
}

/// At the title's creation of `p`: the variants earlier runs drew it into other formats
/// with ([`for_formats`]) added to its chain and started, as `p` itself is when an
/// earlier run drew with it (`DILIH_PSO_VARIANTS=0`: made at their first draw, as before).
fn early_variants(p: &Arc<Pending>) {
    let Some(g) = p.graphics.as_deref().filter(|_| variants_on()) else { return };
    for formats in super::library::variants_of(&p.key) {
        let v = variant(p, g, &formats, false);
        if !Arc::ptr_eq(v, p) {
            super::library::EARLY.fetch_add(1, Ordering::Relaxed);
            start(v, EARLY);
        }
    }
}

/// Whether the frame's budget is one for all threads together: a thread
/// that waits takes what is left of it and gives back what it did not
/// use. Counted only when a wait had ended, the budget was one per thread:
/// each of the title's five recording threads began its first wait of a
/// frame with nothing counted yet and waited the whole half second, 2.5 s
/// of waiting in every frame in which pipelines were being made (runs
/// 34-49: "2504 ms waiting for pipelines" in each such frame).
/// On by default; `DILIH_PIPELINE_WAIT_SHARED=0` counts as before.
fn shared_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DILIH_PIPELINE_WAIT_SHARED").is_none_or(|v| v != "0"))
}

/// Waits for `p` while frame `frame` has budget left.
fn wait(p: &Pending, frame: u64) {
    let screen = p.screen && screens_first();
    // (`DILIH_PIPE_NO_WAIT_SLOW_MS`) Known to take longer than any frame's wait.
    if boost::skip_slow(p, screen) {
        return;
    }
    let budget = if screen { screen_budget() } else { wait_budget() };
    // (`DILIH_PLAY_WAIT_MS=<ms>`, `DILIH_WAIT_ONCE=1`; both off unless given, and `play` is
    // then never true) In play a frame does not stand still for a pipeline: a short budget,
    // and no second wait for one that outlasted its first. A pass the title runs once (a
    // true pass over the screen, a bake producer) keeps its budget.
    let play = super::playwait::in_play(WAITING.load(Ordering::Relaxed));
    let runs_once = screen && !p.promoted;
    if super::playwait::skip(play, p.outlasted.load(Ordering::Relaxed), runs_once) {
        return;
    }
    let budget = super::playwait::budget(budget, runs_once, play);
    if budget.is_zero() {
        return;
    }
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now); of the passes over the screen too.
    static SPENT: [Mutex<(u64, Duration)>; 2] = [const { Mutex::new((u64::MAX, Duration::ZERO)) }; 2];
    let spent_of = &SPENT[usize::from(screen)];
    let shared = shared_budget();
    let left = {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = budget.saturating_sub(spent.1);
        if shared {
            spent.1 += left;
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    // (For the hang watch: a frame that stands here is waiting for a compile.)
    let _site = crate::hangwatch::at(&"waiting for a host pipeline being made (pipeline::make::wait)");
    let waiting = boost::Waiting::new(p);
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
    drop(held);
    drop(waiting);
    let waited = started.elapsed().min(left);
    if play && !runs_once && p.made.get().is_none() && !p.outlasted.swap(true, Ordering::Relaxed) {
        super::playwait::outlasted();
    }
    if screen && waited > Duration::from_millis(500) {
        tracing::info!(
            ms = waited.as_millis() as u64,
            made = p.made.get().is_some(),
            shaders = ?p.shaders,
            "a pass over the screen was waited for (DILIH_SCREEN_WAIT_MS=0: dropped past half a second a frame)"
        );
    }
    {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            if shared {
                spent.1 = spent.1.saturating_sub(left - waited);
            } else {
                spent.1 += waited;
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
    crate::framelog::add(crate::framelog::T::PipelineWaitUs, started.elapsed().as_micros() as u64);
}

const NOT_QUEUED: u8 = 0;
const EARLY: u8 = 1;
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

/// How many workers may make pipelines at once that are known to take long
/// and that no draw has asked for: a quarter of them. On a fresh cache (a
/// change of the translator or the driver) the early list begins with
/// programs that take tens of seconds each: all 16 workers were in them
/// through the whole of the title's loading, 97 pipelines made in 20 s, and
/// the first minute and a half of the world ran at 0.5 to 1.6 s a frame,
/// dropping up to 2,900 draws a frame (run shaders-1).
/// `DILIH_PIPELINE_SLOW=0`: in the order the title creates them, as before.
fn slow_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        if std::env::var_os("DILIH_PIPELINE_SLOW").is_some_and(|v| v == "0") {
            usize::MAX
        } else {
            (worker_count(None, std::thread::available_parallelism().map_or(2, |n| n.get())) / 4).max(1)
        }
    })
}

/// How many of `workers` may be in pipelines known to take long at once, with
/// the cap `cap` ([`slow_limit`]) and `idle` ([`slow_idle_now`]): all but a
/// quarter of them (one at least), never fewer than the cap. Pure, for
/// testing.
///
/// A worker comes to the slow ones only when no pipeline a draw asked for and
/// no other early one waits, so while the title loads the cap chose nothing:
/// it left workers with nothing to do. On the development PC it is 2 (a
/// quarter of the 10 the processors alone give), beside 16 workers. Half of
/// the early list is known to take long by now (2,029 of 3,947 keys, each
/// over a second once, most of them while the world ran and the workers, at
/// the lowest priority, had no processor), so on a library that is new (a
/// change of the translator or the driver) the caption stood at
/// "COMPILING SHADERS (857 left)" from 10 s to 70 s of a run, through the
/// menus and the loading screen with 14 workers asleep; 440 of those were
/// then made in the world's first 10 s, when its draws asked for them, and
/// the rest two at a time, 1.8 a second, for 200 s more (run AO3: warmed up
/// at 291 s; AO7 the same with 1,269 left and 7 s frames behind them). With
/// a library that holds them the same two workers loaded them: 11 s for the
/// early list (run AO17).
///
/// The quarter kept free is for what the cap was made for: a pipeline a draw
/// asks for, or a quick early one the title creates meanwhile, finds a worker
/// at once, as it did.
fn slow_most(cap: usize, workers: usize, idle: bool) -> usize {
    if !idle || cap == usize::MAX {
        return cap;
    }
    cap.max(workers.saturating_sub((workers / 4).max(1))).max(1)
}

/// When workers with nothing else to make take the slow early pipelines too
/// ([`slow_most`]): `DILIH_PIPELINE_SLOW_IDLE`, 1 when unset.
/// - `1`: until the world is first drawn (`crate::loadphase`). Through the
///   title's own screens and its loading the processors and the PC's memory
///   are free (9 to 13 GB of it in run AO17); the same pipelines, made sooner.
/// - `0`: a quarter of the processors' count at most, as before.
/// - `2`: in the world too. Not the default: there the title's threads want
///   the processors, and the PC's memory is short (under 1 GB free in the
///   same run), where compiles beside each other wait for admission
///   (`crate::compileadmit`) and start all the same past their patience.
fn slow_idle() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| slow_idle_mode(std::env::var("DILIH_PIPELINE_SLOW_IDLE").ok().as_deref()))
}

/// [`slow_idle`] of the variable's `value`.
fn slow_idle_mode(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("0") => 0,
        Some("2") => 2,
        _ => 1,
    }
}

/// Whether idle workers take the slow ones now: by `mode` ([`slow_idle`]) and
/// whether the world has been drawn.
fn slow_idle_now(mode: u8, world_drawn: bool) -> bool {
    mode == 2 || (mode == 1 && !world_drawn)
}

/// [`slow_most`] of this moment: of this run's workers but those for passes
/// over the screen alone ([`MAKERS`]).
fn slow_limit_now() -> usize {
    let idle = slow_idle_now(slow_idle(), crate::loadphase::world_drawn());
    slow_most(slow_limit(), MAKERS.load(Ordering::Relaxed) as usize, idle)
}

struct Queue {
    /// Requested passes over the screen: before all others, and the only ones
    /// [`SCREEN_WORKERS`] take.
    screen: VecDeque<Arc<Pending>>,
    early: VecDeque<Arc<Pending>>,
    /// Those of the early ones known to take long, and how many of them are
    /// being made ([`slow_limit`]).
    slow: VecDeque<Arc<Pending>>,
    slow_now: usize,
    requested: VecDeque<Arc<Pending>>,
    /// (diagnostics) Every pipeline queued and not seen made yet by
    /// [`report`].
    #[cfg(feature = "diagnostics")]
    all: Vec<Arc<Pending>>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            #[cfg(feature = "diagnostics")]
            all: Vec::new(),
            screen: VecDeque::new(),
            early: VecDeque::new(),
            slow: VecDeque::new(),
            slow_now: 0,
            requested: VecDeque::new(),
        }
    }

    /// Queues an unrequested pipeline or promotes one queued at creation.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        self.push_as(p, priority, slow_limit() != usize::MAX && super::library::slow(&p.key))
    }

    fn push_as(&mut self, p: &Arc<Pending>, priority: u8, slow: bool) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED && p.screen && screens_first() {
            self.screen.push_back(p.clone());
        } else if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if slow {
            self.slow.push_back(p.clone());
        } else {
            self.early.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    fn pop(&mut self, screens_only: bool, slow_limit: usize) -> Option<Arc<Pending>> {
        // An early entry can have been promoted and claimed already.
        let unclaimed = |list: &mut VecDeque<Arc<Pending>>| {
            std::iter::from_fn(|| list.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == EARLY)
        };
        let mut p = self.screen.pop_front();
        if p.is_none() && !screens_only {
            p = self.requested.pop_front().or_else(|| unclaimed(&mut self.early));
            if p.is_none() && self.slow_now < slow_limit {
                p = unclaimed(&mut self.slow);
                if let Some(p) = &p {
                    p.was_slow.store(true, Ordering::Relaxed);
                    self.slow_now += 1;
                }
            }
        }
        let p = p?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Start or promote work for a draw without waiting behind the entire early
/// list. Queue changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    if p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            p.make();
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            {
                let _ = p.queued_at.set(Instant::now());
                queue.all.push(p.clone());
            }
        }
        // (One woken could be a worker that takes passes over the screen
        // alone: it would leave the pipeline to nobody.)
        AVAILABLE.notify_all();
    }
}

/// Workers that make passes over the screen alone, besides the others.
const SCREEN_WORKERS: usize = 2;

fn next(screens_only: bool) -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(p) = queue.pop(screens_only, slow_limit_now()) {
            return p;
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// How many workers make pipelines: `asked` (`DILIH_PIPELINE_WORKERS`, 1 to
/// 64), else as many as the PC can take ([`worker_count_for`]). They run below
/// the title's own threads, and a cold cache queues hundreds at once.
fn worker_count(asked: Option<usize>, processors: usize) -> usize {
    worker_count_for(asked, processors, None)
}

/// RAM kept for the title while pipelines are made, and what one worker's
/// driver compile may take beside it.
const RAM_RESERVE: u64 = 6 << 30;
const RAM_PER_WORKER: u64 = 400 << 20;

/// `asked`, else one worker per logical processor (the compiles come while the
/// title loads, when its own threads leave most of them idle) and no more than
/// the free RAM (`free`, bytes) holds beside [`RAM_RESERVE`] at
/// [`RAM_PER_WORKER`] each; 2 to 32. Without the free RAM: two thirds of the
/// processors. On the development PC (16 threads, ~20 GB free) 16: a cold queue
/// of ~1,300 was empty 155 s into a run, against 5-6 minutes with the 8 the old
/// rule gave every PC of 32 GB or less (runs S1, S3, 2026-12-01).
fn worker_count_for(asked: Option<usize>, processors: usize, free: Option<u64>) -> usize {
    if let Some(n) = asked {
        return n.clamp(1, 64);
    }
    let by_ram = free.map_or(processors * 2 / 3, |f| usize::try_from(f.saturating_sub(RAM_RESERVE) / RAM_PER_WORKER).unwrap_or(usize::MAX));
    let by_cpu = if free.is_some() { processors } else { processors * 2 / 3 };
    by_cpu.min(by_ram).clamp(2, 32)
}

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = worker_count_for(
            std::env::var("DILIH_PIPELINE_WORKERS")
                .ok()
                .and_then(|v| v.trim().parse().ok()),
            std::thread::available_parallelism().map_or(2, |n| n.get()),
            crate::host::available_physical_ram(),
        );
        let slow = slow_most(slow_limit(), workers, slow_idle() != 0);
        tracing::info!(
            workers,
            free_ram_mb = crate::host::available_physical_ram().map_or(0, |b| b >> 20),
            slow_at_once = slow.min(workers),
            slow_idle = slow_idle(),
            "pipeline workers (slow_at_once: those that may be in early pipelines known to take long while nothing else waits, \
             until the world is first drawn; DILIH_PIPELINE_SLOW_IDLE=0: a quarter of the processors' count throughout, as \
             before; =2: in the world too)"
        );
        let screens = if screens_first() { SCREEN_WORKERS } else { 0 };
        let extra = boost::extra(boost::on(), workers + screens, std::thread::available_parallelism().map_or(2, |n| n.get()));
        if boost::on() {
            tracing::info!(extra, "pipeline workers for draws that wait, only while one waits; the maker of a pipeline a draw waits for raised (DILIH_PIPE_BOOST)");
        }
        MAKERS.store(workers as u64, Ordering::Relaxed);
        WORKERS.store((workers + screens + extra) as u64, Ordering::Relaxed);
        // Before the first worker: each one takes a slot of the guard as it starts.
        if super::driver_guard::wanted() {
            super::driver_guard::install(worker_lost);
        }
        for i in 0..workers + screens + extra {
            running |= spawn_worker(i >= workers && i < workers + screens, i >= workers + screens);
        }
        running
    })
}

/// Numbers the workers' threads, replacements included.
static WORKER_NAMES: AtomicU64 = AtomicU64::new(0);

/// With the driver compile guard: what each guarded worker is making now,
/// and whether it makes passes over the screen alone (by its slot). Only the
/// workers and the guard's watcher lock it, never its fault handler.
static WORKER_JOBS: Mutex<Vec<Option<(Arc<Pending>, bool, bool)>>> = Mutex::new(Vec::new());

/// Starts one worker (one for passes over the screen alone with
/// `screens_only`; with `extra`, one of `DILIH_PIPE_BOOST`'s); whether it started.
fn spawn_worker(screens_only: bool, extra: bool) -> bool {
    let i = WORKER_NAMES.fetch_add(1, Ordering::Relaxed);
    let spawned = std::thread::Builder::new()
        .name(format!("dilih-pipelines-{i}"))
        .spawn(move || {
            // Below the title's own threads (loading, recording),
            // and the streaming one, which is below normal itself
            // (`DILIH_PIPELINE_LOWEST=0`: level with it, as before).
            // (`DILIH_PIPE_BOOST`'s extra workers make only what a draw waits for.)
            let lowest = !screens_only && !extra && std::env::var_os("DILIH_PIPELINE_LOWEST").is_none_or(|v| v != "0");
            let priority = {
                use windows::Win32::System::Threading::*;
                if lowest { THREAD_PRIORITY_LOWEST } else { THREAD_PRIORITY_BELOW_NORMAL }
            };
            // SAFETY: a plain call on our own thread.
            unsafe {
                use windows::Win32::System::Threading::*;
                let _ = SetThreadPriority(GetCurrentThread(), priority);
            }
            crate::cores::keep_off_the_frames_cores("dilih-pipelines");
            let slot = super::driver_guard::enlist();
            loop {
                let p = if extra { boost::next() } else { next(screens_only) };
                boost::making(&p, true, priority.0);
                BUSY.fetch_add(1, Ordering::Relaxed);
                // (If the driver's compile faults in here, this thread
                // never comes back: `worker_lost` does the rest for it.)
                if let Some(slot) = slot {
                    let mut jobs = WORKER_JOBS.lock().unwrap_or_else(|e| e.into_inner());
                    if jobs.len() <= slot {
                        jobs.resize(slot + 1, None);
                    }
                    jobs[slot] = Some((p.clone(), screens_only, extra));
                }
                // A creation that panics (translator or
                // driver wrapper) would end this worker and leave the
                // pipeline "being made" for good: it is made final
                // without a host pipeline instead, and said once.
                let made = {
                    let _zone = crate::timeline::span("pipeline compile");
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.make()))
                };
                if let Some(slot) = slot {
                    WORKER_JOBS.lock().unwrap_or_else(|e| e.into_inner())[slot] = None;
                }
                boost::making(&p, false, priority.0);
                if made.is_err() {
                    FAILED.fetch_add(1, Ordering::Relaxed);
                    tracing::error!(shaders = ?p.shaders, "a host pipeline's creation panicked: it goes without one");
                    let _ = p.made.set(None);
                    let (lock, done) = &DONE;
                    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
                    done.notify_all();
                }
                BUSY.fetch_sub(1, Ordering::Relaxed);
                if p.was_slow.load(Ordering::Relaxed) {
                    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                    queue.slow_now -= 1;
                    AVAILABLE.notify_all();
                }
                if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
                    drained();
                } else {
                    super::library::save(false);
                }
            }
        });
    match spawned {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(error = %e, "no pipeline worker");
            false
        }
    }
}

/// Faults of the driver's compile a pipeline may cause in a run before it
/// is given up: the first is taken for chance (the faults seen came on
/// other pipelines in other runs), the second is not.
const COMPILE_FAULTS_MOST: u32 = 2;

/// The driver compile guard parked the worker at `slot` (see
/// [`super::driver_guard`]): its pipeline is queued again for another worker,
/// or given up after [`COMPILE_FAULTS_MOST`] faults, and another worker
/// takes the parked one's place. Runs on the guard's watcher thread.
fn worker_lost(slot: usize) {
    static FAULTS: Mutex<Option<std::collections::HashMap<String, u32>>> = Mutex::new(None);
    let job = WORKER_JOBS.lock().unwrap_or_else(|e| e.into_inner()).get_mut(slot).and_then(Option::take);
    let (at, code) = super::driver_guard::fault_of(slot);
    let Some((p, screens_only, extra)) = job else {
        tracing::error!(
            address = format_args!("{at:#x}"),
            code = format_args!("{code:#x}"),
            "driver compile guard: a worker faulted with no pipeline noted; another takes its place"
        );
        let _ = spawn_worker(false, false);
        return;
    };
    let faults = {
        let mut all = FAULTS.lock().unwrap_or_else(|e| e.into_inner());
        let n = all.get_or_insert_with(Default::default).entry(p.key.clone()).or_insert(0);
        *n += 1;
        *n
    };
    BUSY.fetch_sub(1, Ordering::Relaxed);
    let again = faults < COMPILE_FAULTS_MOST;
    tracing::error!(
        key = p.key,
        shaders = ?p.shaders,
        faults,
        address = format_args!("{at:#x}"),
        code = format_args!("{code:#x}"),
        "the driver's compiler faulted making a host pipeline; its worker is replaced and the pipeline {}",
        if again { "made again" } else { "given up for this run" }
    );
    {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if p.was_slow.swap(false, Ordering::Relaxed) {
            queue.slow_now = queue.slow_now.saturating_sub(1);
        }
        if again {
            // Still counted as waiting (its worker never finished it), and
            // asked for: the claim on its build goes back with it.
            p.claimed.store(false, Ordering::Release);
            p.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
            let _ = queue.push_as(&p, REQUESTED, false);
        }
        AVAILABLE.notify_all();
    }
    if !again {
        FAILED.fetch_add(1, Ordering::Relaxed);
        MADE_RECENT.fetch_add(1, Ordering::Relaxed);
        let _ = p.made.set(None);
        {
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
        }
        if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
            drained();
        }
    }
    if !spawn_worker(screens_only, extra) {
        tracing::warn!("driver compile guard: no worker to take the parked one's place");
    }
}

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// Creations that ended without a host pipeline since the start;
/// creations ended since the last [`report`]; workers making one now, of all.
static FAILED: AtomicU64 = AtomicU64::new(0);
static MADE_RECENT: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);
static WORKERS: AtomicU64 = AtomicU64::new(0);
/// The workers that make any pipeline (those for passes over the screen
/// alone not counted): for [`slow_limit_now`].
static MAKERS: AtomicU64 = AtomicU64::new(0);

/// (diagnostics) Pipelines whose draws or dispatches were dropped,
/// followed by [`report`] until they are made and drop nothing.
#[cfg(feature = "diagnostics")]
static DROPPERS: Mutex<Vec<Arc<Pending>>> = Mutex::new(Vec::new());

/// (diagnostics) Counts a draw or dispatch of `p` dropped for want of
/// its host pipeline.
#[cfg(feature = "diagnostics")]
pub(crate) fn note_dropped(p: &Arc<Pending>) {
    p.drops.fetch_add(1, Ordering::Relaxed);
    if !p.followed.load(Ordering::Relaxed) && !p.followed.swap(true, Ordering::Relaxed) {
        DROPPERS.lock().unwrap_or_else(|e| e.into_inner()).push(p.clone());
    }
}

/// The pipeline profile's name of a pipeline from its stages (stage, shader
/// hash, program name if its container carries one): the program names
/// joined by ` + `, then the stages and hashes in brackets
/// (`group:CS_Name_1a2b3c4d [compute 0123456789abcdef]`); a pipeline whose
/// shaders carry no name is its stages and hashes alone. `builder` puts
/// `bvh-builder` in front (the console's structure builder's stages).
fn prof_text(parts: &[(&str, &str, Option<String>)], builder: bool) -> String {
    let hashes: Vec<String> = parts.iter().map(|(stage, hash, _)| format!("{stage} {hash}")).collect();
    let names: Vec<&str> = parts.iter().filter_map(|(_, _, name)| name.as_deref()).collect();
    let text = if names.is_empty() {
        hashes.join(" + ")
    } else {
        format!("{} [{}]", names.join(" + "), hashes.join(", "))
    };
    if builder { format!("bvh-builder {text}") } else { text }
}

/// A program's name as its container carries it (`..._Wrapped`), if any.
pub(super) fn program_name(container: &[u8]) -> Option<String> {
    const END: &[u8] = b"_Wrapped";
    let at = container.windows(END.len()).position(|w| w == END)?;
    let start = container[..at]
        .iter()
        .rposition(|&b| !(b.is_ascii_alphanumeric() || b == b'_' || b == b':'))
        .map_or(0, |i| i + 1);
    (at - start >= 4).then(|| String::from_utf8_lossy(&container[start..at]).into_owned())
}

/// What `p` is made of, for the report: stage, hash and name if known.
#[cfg(feature = "diagnostics")]
fn describe(p: &Pending) -> String {
    let parts: Vec<String> = p
        .shaders
        .iter()
        .map(|s| match program_name(&s.container) {
            Some(name) => format!("{} {} {name}", s.stage, s.hash),
            None => format!("{} {}", s.stage, s.hash),
        })
        .collect();
    parts.join(" + ")
}

/// Where `p` stands, for the report.
#[cfg(feature = "diagnostics")]
fn state(p: &Pending) -> String {
    if let Some(why) = p.left_out {
        return format!("left out by name ({why})");
    }
    match p.made.get() {
        Some(Some(_)) => "made".into(),
        Some(None) => format!("failed: {}", missing(p).unwrap_or_default()),
        None => match p.queue_state.load(Ordering::Relaxed) {
            NOT_QUEUED => "never queued".into(),
            EARLY => "queued early (no draw asked yet)".into(),
            REQUESTED => "queued, asked for by a draw".into(),
            _ => "compiling".into(),
        },
    }
}

/// (diagnostics) The line on pipelines not there, for the frame
/// lines (every few seconds, over `frames` frames): pending ones, failed
/// ones, made of late, the queue and the workers; the ten pipelines whose
/// draws and dispatches were dropped most; and the programs left out by name.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    let frames = frames.max(1.0);
    let now = Instant::now();
    let age = |p: &Pending| p.queued_at.get().map_or(0.0, |t| now.duration_since(*t).as_secs_f64());
    let (pending, requested, oldest, lengths) = {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        queue.all.retain(|p| p.made.get().is_none());
        let requested = queue.all.iter().filter(|p| p.queue_state.load(Ordering::Relaxed) >= REQUESTED).count();
        let oldest = queue.all.iter().map(|p| age(p)).fold(0.0, f64::max);
        let lengths = [queue.screen.len(), queue.requested.len(), queue.early.len(), queue.slow.len()];
        (queue.all.len(), requested, oldest, lengths)
    };
    let mut top: Vec<(u64, Arc<Pending>)> = {
        let mut droppers = DROPPERS.lock().unwrap_or_else(|e| e.into_inner());
        let mut top = Vec::new();
        droppers.retain(|p| {
            let n = p.drops.swap(0, Ordering::Relaxed);
            if n > 0 {
                top.push((n, p.clone()));
            }
            let keep = n > 0 || !matches!(p.made.get(), Some(Some(_)));
            if !keep {
                p.followed.store(false, Ordering::Relaxed);
            }
            keep
        });
        top
    };
    top.sort_by(|a, b| b.0.cmp(&a.0));
    let distinct = top.len();
    let total: u64 = top.iter().map(|t| t.0).sum();
    let shown: Vec<String> = top
        .iter()
        .take(10)
        .map(|(n, p)| {
            let pending_for = if p.made.get().is_none() && p.left_out.is_none() {
                format!(", pending for {:.0} s", age(p))
            } else {
                String::new()
            };
            format!("[{} x {:.1}/frame, {}{pending_for}]", describe(p), *n as f64 / frames, state(p))
        })
        .collect();
    tracing::info!(
        "pipelines pending: {pending} distinct ({requested} asked for by a draw; oldest {oldest:.0} s), failed since the start: {}, \
         made in the last {:.1} frames: {}, queue: screen {} asked {} early {} slow {}, workers busy {} of {}{}; \
         draws and dispatches dropped per frame for want of a host pipeline: {:.1} of {distinct} pipelines, the most: {}",
        FAILED.load(Ordering::Relaxed),
        frames,
        MADE_RECENT.swap(0, Ordering::Relaxed),
        lengths[0],
        lengths[1],
        lengths[2],
        lengths[3],
        BUSY.load(Ordering::Relaxed),
        WORKERS.load(Ordering::Relaxed),
        boost::line(),
        total as f64 / frames,
        if shown.is_empty() { "none".to_owned() } else { shown.join(" ") }
    );
    let families: Vec<String> = FAMILIES
        .iter()
        .zip(&FAMILY_RUNS)
        .map(|(name, runs)| {
            let [a, b, c, d] = [0, 1, 2, 3].map(|i| runs[i].swap(0, Ordering::Relaxed) as f64 / frames);
            format!("{name}: dispatches run {a:.1} dropped {b:.1}, indirect run {c:.1} dropped {d:.1}")
        })
        .collect();
    tracing::info!(
        "programs left out by name, per frame: {} (DILIH_RT_RESOLVE=1 / DILIH_ACTIVATE_RAYS=1: made; both made with DILIH_BVH_BUILDER=1 \
         unless =0)",
        families.join("; ")
    );
}

/// The workers ran out of work: logged after a batch of 10 or more, and
/// the cache saved (at most every 20 s, with `DILIH_PSO_SAVE_PLAY=1`; without
/// it the library saves only while the title is idle or loading, and at the end).
fn drained() {
    use super::library::{EARLY, LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::info!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            "host pipelines all made"
        );
        crate::loadphase::pipelines_made();
    }
    super::library::save(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_count_follows_the_processors_and_the_switch() {
        assert_eq!(worker_count(None, 1), 2);
        assert_eq!(worker_count(None, 24), 16);
        assert_eq!(worker_count(None, 64), 32);
        assert_eq!(worker_count(Some(0), 24), 1);
        assert_eq!(worker_count(Some(20), 24), 20);
        const GB: u64 = 1 << 30;
        // One per thread while free RAM allows (the development PC: 16 threads, ~20 GB free).
        assert_eq!(worker_count_for(None, 16, Some(20 * GB)), 16);
        assert_eq!(worker_count_for(None, 8, Some(30 * GB)), 8);
        // Free RAM short: (8 - 6) GB at 400 MB each.
        assert_eq!(worker_count_for(None, 16, Some(8 * GB)), 5);
        // Nearly none free: still 2.
        assert_eq!(worker_count_for(None, 16, Some(5 * GB)), 2);
        // Many threads, much RAM: at most 32.
        assert_eq!(worker_count_for(None, 64, Some(128 * GB)), 32);
        assert_eq!(worker_count_for(Some(12), 8, Some(8 * GB)), 12);
    }

    /// A variant made for a draw is listed; at the next creation of the same title
    /// pipeline it is added to the chain and started before any draw.
    #[test]
    fn drawn_variants_are_listed_and_started_early_next_time() {
        let state = || {
            let mut g = GraphicsState::default();
            g.targets.NumRenderTargets = 1;
            g.targets.RTFormats[0] = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(28);
            Some(Box::new(g))
        };
        let mut p = Pending::new(Vec::new(), state());
        p.key = "drawn-variant-test".to_owned();
        let p = Arc::new(p);
        let bound: TargetFormats = [10, 0, 0, 0, 0, 0, 0, 0, 0];
        let drawn = VARIANTS.load(Ordering::Relaxed);
        let v = variant(&p, p.graphics.as_deref().unwrap(), &bound, true);
        assert_eq!(v.formats, bound);
        assert!(VARIANTS.load(Ordering::Relaxed) > drawn);
        assert!(super::super::library::variants_of(&p.key).contains(&bound));
        let mut q = Pending::new(Vec::new(), state());
        q.key = p.key.clone();
        let q = Arc::new(q);
        early_variants(&q);
        let early = q.variant.get().expect("added at the creation");
        assert_eq!(early.formats, bound);
        assert_ne!(early.queue_state.load(Ordering::Relaxed), NOT_QUEUED, "started");
        assert!(q.variant.get().is_some_and(|e| e.variant.get().is_none()), "once per formats");
    }

    /// A first use queues the pipeline and, within the budget, gets the
    /// worker's answer (here: no host pipeline for no shaders).
    #[test]
    fn first_use_is_made_by_a_worker() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        assert!(ready(&p).is_none());
        assert_ne!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        let started = Instant::now();
        while p.made.get().is_none() && started.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
        assert!(matches!(p.made.get(), Some(None)));
    }

    /// A pipeline left out by name is told as such, never as
    /// "being made"; one never queued names the variant.
    #[cfg(feature = "diagnostics")]
    #[test]
    fn left_out_pipelines_are_not_being_made() {
        let mut p = Pending::new(Vec::new(), None);
        p.left_out = Some("test");
        p.family = Some(0);
        let p = Arc::new(p);
        assert!(ready(&p).is_none());
        let why = missing(&p).unwrap();
        assert!(why.starts_with("left out by name: CS_RaytracingResolve"), "{why}");
        let q = Pending::new(Vec::new(), None);
        assert!(missing(&q).unwrap().contains("variant"));
        q.queue_state.store(MAKING, Ordering::Relaxed);
        assert_eq!(missing(&q).unwrap(), "being made");
    }

    #[test]
    fn profile_names_carry_program_names_and_hashes() {
        let compute = [("compute", "0123456789abcdef", Some("material:CS_RaytracingResolve_a56bfb9c".to_owned()))];
        assert_eq!(super::prof_text(&compute, false), "material:CS_RaytracingResolve_a56bfb9c [compute 0123456789abcdef]");
        let unnamed = [("vertex", "0602c2384acbb3b2", None), ("pixel", "a78d088fa55aa495", None)];
        assert_eq!(super::prof_text(&unnamed, false), "vertex 0602c2384acbb3b2 + pixel a78d088fa55aa495");
        let part = [("vertex", "1111111111111111", None), ("pixel", "2222222222222222", Some("PS_Sun_deadbeef".to_owned()))];
        assert_eq!(super::prof_text(&part, false), "PS_Sun_deadbeef [vertex 1111111111111111, pixel 2222222222222222]");
        let builder = [("compute", "052a2316a03b9ba1", None)];
        assert_eq!(super::prof_text(&builder, true), "bvh-builder compute 052a2316a03b9ba1");
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn program_names_are_read_from_the_container() {
        assert_eq!(
            program_name(b"\0\x01billboard_nobump:CS_RaytracingResolve_a56bfb9c_Wrapped\0").as_deref(),
            Some("billboard_nobump:CS_RaytracingResolve_a56bfb9c")
        );
        assert_eq!(program_name(b"nothing here"), None);
    }

    /// (#75) Queued and not made is "being made", for a variant too; never queued, left out
    /// or made (refused included) is not.
    #[test]
    fn being_made_is_queued_and_not_made() {
        let p = Pending::new(Vec::new(), None);
        assert!(!being_made(&p));
        p.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(being_made(&p));
        let _ = p.made.set(None);
        assert!(!being_made(&p));
        let v = Pending::new(Vec::new(), None);
        v.queue_state.store(REQUESTED, Ordering::Relaxed);
        let _ = p.variant.set(Arc::new(v));
        assert!(being_made(&p));
        let mut q = Pending::new(Vec::new(), None);
        q.left_out = Some("test");
        q.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(!being_made(&q));
    }

    /// (#109) Left out, failed (a variant too) and made-but-not-run are told apart.
    #[test]
    fn drop_kinds() {
        let mut q = Pending::new(Vec::new(), None);
        q.left_out = Some("test");
        assert_eq!(drop_kind(&q), 0);
        let p = Pending::new(Vec::new(), None);
        assert_eq!(drop_kind(&p), 2);
        let v = Pending::new(Vec::new(), None);
        let _ = v.made.set(None);
        let _ = p.variant.set(Arc::new(v));
        assert_eq!(drop_kind(&p), 1);
    }

    #[test]
    fn pending_pipeline_is_recorded_for_the_next_launch() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "pending-pipeline-test".to_owned();
        // Simulate a worker that has taken the job but cannot finish it yet.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let p = Arc::new(p);

        assert!(!super::super::library::wanted_early(&p.key));
        assert!(ready(&p).is_none());
        assert!(p.made.get().is_none());
        assert!(super::super::library::wanted_early(&p.key));
    }

    /// A program left out only for want of ray-tracing structures is listed
    /// as used when asked for (the next warm-up makes it); one left out by
    /// name is not.
    #[test]
    fn rays_left_out_pipelines_are_listed_as_used() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "left-out-for-rays-test".to_owned();
        p.left_out = Some("test");
        p.for_rays = true;
        let p = Arc::new(p);
        assert!(!super::super::library::wanted_early(&p.key));
        assert!(ready(&p).is_none());
        assert!(super::super::library::wanted_early(&p.key));
        assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED, "still never made");
        let mut q = Pending::new(Vec::new(), None);
        q.key = "left-out-by-name-test".to_owned();
        q.left_out = Some("test");
        let q = Arc::new(q);
        assert!(ready(&q).is_none());
        assert!(!super::super::library::wanted_early(&q.key));
    }

    #[test]
    fn draws_promote_early_pipelines_without_claiming_them_twice() {
        let earlier = Arc::new(Pending::new(Vec::new(), None));
        let promoted = Arc::new(Pending::new(Vec::new(), None));
        let requested = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();

        assert_eq!(queue.push(&earlier, EARLY), Some(true));
        assert_eq!(queue.push(&promoted, EARLY), Some(true));
        assert_eq!(queue.push(&requested, REQUESTED), Some(true));
        assert_eq!(queue.push(&promoted, REQUESTED), Some(false));
        assert_eq!(queue.push(&promoted, REQUESTED), None);

        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &requested));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &promoted));
        assert_eq!(queue.push(&promoted, REQUESTED), None);
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &earlier));
        assert!(queue.pop(false, 1).is_none());
    }

    #[test]
    fn pipelines_known_to_take_long_leave_workers_for_the_others() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (long, longer, asked, quick) = (new(), new(), new(), new());
        let mut queue = Queue::new();
        for p in [&long, &longer, &asked] {
            assert_eq!(queue.push_as(p, EARLY, true), Some(true));
        }
        assert_eq!(queue.push_as(&quick, EARLY, false), Some(true));
        // The quick one first, then one long one at a time; one a draw asks
        // for waits for nobody.
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &quick));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &long));
        assert!(queue.pop(false, 1).is_none());
        assert_eq!(queue.push_as(&asked, REQUESTED, true), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &asked));
        assert!(!asked.was_slow.load(Ordering::Relaxed));
        assert!(queue.pop(false, 1).is_none());
        queue.slow_now -= 1;
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &longer));
        assert!(queue.pop(false, 1).is_none());
    }

    /// (`DILIH_PIPELINE_SLOW_IDLE`) All but a quarter of the workers may be in
    /// the slow ones; off, or with the slow queue off, the cap as it was.
    #[test]
    fn idle_workers_take_the_slow_ones_but_a_quarter() {
        // The development PC: a cap of 2, 16 workers.
        assert_eq!(slow_most(2, 16, true), 12);
        assert_eq!(slow_most(2, 16, false), 2);
        // Few workers: one is always kept free, and one slow one always runs.
        assert_eq!(slow_most(1, 2, true), 1);
        assert_eq!(slow_most(1, 3, true), 2);
        assert_eq!(slow_most(1, 4, true), 3);
        assert_eq!(slow_most(1, 9, true), 7);
        assert_eq!(slow_most(1, 1, true), 1);
        // Before the workers are counted: the cap.
        assert_eq!(slow_most(2, 0, true), 2);
        // Never under the cap, and `DILIH_PIPELINE_SLOW=0` stays what it is.
        assert_eq!(slow_most(8, 4, true), 8);
        assert_eq!(slow_most(usize::MAX, 16, true), usize::MAX);
        assert_eq!(slow_most(usize::MAX, 16, false), usize::MAX);
    }

    /// (`DILIH_PIPELINE_SLOW_IDLE`) Unset: until the world is first drawn.
    #[test]
    fn idle_workers_take_the_slow_ones_until_the_world_is_drawn() {
        assert_eq!(slow_idle_mode(None), 1);
        assert_eq!(slow_idle_mode(Some("1")), 1);
        assert_eq!(slow_idle_mode(Some(" 0 ")), 0);
        assert_eq!(slow_idle_mode(Some("2")), 2);
        assert_eq!(slow_idle_mode(Some("")), 1);
        // Loading, then the world.
        assert!(slow_idle_now(1, false));
        assert!(!slow_idle_now(1, true));
        assert!(!slow_idle_now(0, false));
        assert!(!slow_idle_now(0, true));
        assert!(slow_idle_now(2, false));
        assert!(slow_idle_now(2, true));
        // The limit of a run with 16 workers and a cap of 2, before and after.
        assert_eq!(slow_most(2, 16, slow_idle_now(1, false)), 12);
        assert_eq!(slow_most(2, 16, slow_idle_now(1, true)), 2);
    }

    /// The quick early ones and those a draw asks for still go first; the
    /// slow ones then take workers up to the limit of the moment.
    #[test]
    fn slow_ones_wait_for_the_others_and_then_take_idle_workers() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let slow: Vec<_> = (0..4).map(|_| new()).collect();
        let (quick, asked) = (new(), new());
        let mut queue = Queue::new();
        for p in &slow {
            assert_eq!(queue.push_as(p, EARLY, true), Some(true));
        }
        assert_eq!(queue.push_as(&quick, EARLY, false), Some(true));
        assert_eq!(queue.push_as(&asked, REQUESTED, false), Some(true));
        let limit = slow_most(1, 4, true);
        assert_eq!(limit, 3);
        assert!(Arc::ptr_eq(&queue.pop(false, limit).unwrap(), &asked));
        assert!(Arc::ptr_eq(&queue.pop(false, limit).unwrap(), &quick));
        for p in &slow[..3] {
            assert!(Arc::ptr_eq(&queue.pop(false, limit).unwrap(), p));
        }
        // The fourth worker stays free for what is asked for next.
        assert!(queue.pop(false, limit).is_none());
        assert_eq!(queue.slow_now, 3);
        let late = new();
        assert_eq!(queue.push_as(&late, REQUESTED, false), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(false, limit).unwrap(), &late));
        queue.slow_now -= 1;
        assert!(Arc::ptr_eq(&queue.pop(false, limit).unwrap(), &slow[3]));
    }

    /// (#75) Only a compute pipeline is one for `DILIH_COMPUTE_FIRST`.
    #[test]
    fn a_compute_pipeline_is_one_compute_shader() {
        let cs = super::super::shader("compute", b"is_compute cs");
        let ps = super::super::shader("pixel", b"is_compute ps");
        assert!(is_compute(std::slice::from_ref(&cs)));
        assert!(!is_compute(&[ps]));
        assert!(!is_compute(&[]));
    }

    /// Passes over the screen go before all others, and workers of their own
    /// take nothing else.
    #[test]
    fn passes_over_the_screen_go_first() {
        let of = |screen| {
            let mut p = Pending::new(Vec::new(), None);
            p.screen = screen;
            Arc::new(p)
        };
        let (world, screen) = (of(false), of(true));
        let mut queue = Queue::new();
        assert_eq!(queue.push(&world, REQUESTED), Some(true));
        assert_eq!(queue.push(&screen, REQUESTED), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(true, 1).unwrap(), &screen));
        assert!(queue.pop(true, 1).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &world));
    }
}
