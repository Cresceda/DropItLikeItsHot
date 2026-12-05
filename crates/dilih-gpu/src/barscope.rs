//! The title's waits and ours, counted, and ours cut to the title's own scope.
//!
//! **`DILIH_BARRIER_STATS=1`** (live; off unless `1`): a line at the frame lines (every 5 s), per
//! frame: what the title emitted (barrier calls with their transitions, named and null unordered
//! access barriers, aliasing, entries naming buffers; pipeline syncs by their `(flags, control)`
//! shape; enhanced barrier groups with their buffer, texture and global barriers, how many need a
//! wait by their own access masks and how many are compute-to-compute only), then the host barriers
//! we recorded by origin (the title's barrier as translated, our wait for buffers it names, our wait
//! for a pipeline sync, for a barrier group, the argument clamps', the dispatch switches', our
//! texture state changes, our in-list copies' full waits): global unordered access barriers, named
//! ones, aliasing barriers, transitions. Card idle behind a barrier is not in it: the pipeline
//! profile (`DILIH_PSO_PROF`) stamps where each run of a pipeline starts, so a wait's drain lands
//! in the run before it.
//!
//! **`DILIH_BARRIER_SCOPE`** (live; off unless set): `1` our waits only where the title's own say
//! one is needed: a call of barrier groups whose every barrier is read to read (or has nothing
//! before it: sync none, or no access) records no wait; an argument clamp records no wait of its own
//! before its pass where a full wait stands in the list with nothing written since (the title's,
//! [`crate::draw::State::wait_standing`]); a pipeline sync with no shader flush, block flush or cache
//! writeback bit in its flags records no wait ([`sync_needs_wait`]); a title barrier call's buffer
//! transitions that only read, or only begin a split barrier, ask for no wait for buffers. `2` that,
//! and a call of barrier groups that waits does so with one enhanced global barrier of the title's
//! own sync scope (the union of its waiting barriers' sync before and after, PC bits only; access
//! common, so every cache is flushed as by the legacy wait) where the card has enhanced barriers,
//! else the legacy wait. `verify` keeps every wait and counts where `1` would have left one out, and
//! of those how many had something written in the list since its last full wait.
//!
//! The sync flag mask, the read-only buffer transitions, the split-barrier begins and the title's
//! sync scope on a global barrier are ported from `VICTORY_NARROW_BARRIERS` (sandbar/main,
//! `crates/victory-gpu/src/list.rs`, GPL-3.0; also in OP-lite). Not ported: its per-buffer barriers
//! on the overlapping host copies (`shadow::peek_overlapping`, not in this tree): a buffer barrier
//! drains the card as a null one does on this card's driver, and the copies are large shared
//! buffers, so it would order about the same work.
//!
//! The groups' layout is the PC's (16-byte groups `(type, count, barriers)`, 16-byte global,
//! 64-byte texture and 40-byte buffer barriers, the PC's sync and access bits): any bit or type
//! outside the PC's is counted as unknown and that call keeps its wait.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

static STATS: crate::live::Switch =
    crate::live::Switch::new("DILIH_BARRIER_STATS", crate::live::one);
/// Read per barrier call, sync and clamp (a frame half under either value is no harm: each wait
/// is decided alone, and a clamp's wait left out stands on one recorded before it in its list).
static SCOPE: crate::live::Switch = crate::live::Switch::new("DILIH_BARRIER_SCOPE", scope_of);

const OFF: u64 = 0;
const ON: u64 = 1;
const NARROW: u64 = 2;
const VERIFY: u64 = 3;

fn scope_of(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        Some("1") => ON,
        Some("2") => NARROW,
        Some("verify") => VERIFY,
        _ => OFF,
    }
}

fn stats() -> bool {
    STATS.on()
}

/// Where a host barrier we record comes from.
#[derive(Clone, Copy)]
pub(crate) enum Origin {
    /// The title's barrier call, translated (its transitions, named and null waits, aliasing).
    TitleBarrier,
    /// Our full wait for a title barrier call that names buffers (buffers are host copies).
    TitleBuffers,
    /// Our full wait for a title pipeline sync.
    TitleSync,
    /// Our full wait for a title call of barrier groups.
    TitleGroups,
    /// The argument clamps' own waits and state changes.
    Clamp,
    /// `DILIH_RT_BARRIER` / `DILIH_BVH_BARRIER` / `DILIH_DISPATCH_BARRIER` waits.
    Dispatch,
    /// Our state changes of title textures' host copies.
    State,
    /// Our in-list copies of title memory: a full wait before and after each.
    Copy,
}
const ORIGINS: usize = 8;
const ORIGIN_NAMES: [&str; ORIGINS] = [
    "title barrier",
    "ours for buffers it names",
    "ours for a sync",
    "ours for groups",
    "clamps",
    "dispatch switches",
    "texture states",
    "in-list copies",
];

/// Per origin: global unordered access, named unordered access, global aliasing, named aliasing,
/// transitions, enhanced global barriers.
static HOST: [[AtomicU64; 6]; ORIGINS] = [const { [const { AtomicU64::new(0) }; 6] }; ORIGINS];

/// The title's: barrier calls, their transitions, named waits, null waits, aliasing, entries naming
/// buffers; syncs; group calls, buffer / texture / global barriers in them, calls needing a wait,
/// calls compute to compute only, calls with something unknown; left out by the scope, would be
/// (verify), would be with something written since the last full wait (verify).
static TITLE: [AtomicU64; 17] = [const { AtomicU64::new(0) }; 17];
const T_CALLS: usize = 0;
const T_TRANSITIONS: usize = 1;
const T_NAMED: usize = 2;
const T_NULL: usize = 3;
const T_ALIAS: usize = 4;
const T_BUFFERS: usize = 5;
const T_SYNCS: usize = 6;
const T_GROUPS: usize = 7;
const T_G_BUFFER: usize = 8;
const T_G_TEXTURE: usize = 9;
const T_G_GLOBAL: usize = 10;
const T_G_WAIT: usize = 11;
const T_G_COMPUTE: usize = 12;
const T_G_UNKNOWN: usize = 13;
const S_LEFT: usize = 14;
const S_WOULD: usize = 15;
const S_WOULD_WRITTEN: usize = 16;

/// Pipeline sync shapes `(flags, control)` and their counts since the last line.
static SYNC_SHAPES: Mutex<Vec<((u32, u32), u64)>> = Mutex::new(Vec::new());

/// Counts host barriers `barriers` about to be recorded, from `origin`.
pub(crate) fn count(origin: Origin, barriers: &[D3D12_RESOURCE_BARRIER]) {
    if !stats() {
        return;
    }
    let row = &HOST[origin as usize];
    for b in barriers {
        // SAFETY: the union's member is the one its type names.
        let (col, global) = unsafe {
            match b.Type {
                D3D12_RESOURCE_BARRIER_TYPE_UAV => (0, b.Anonymous.UAV.pResource.is_none()),
                D3D12_RESOURCE_BARRIER_TYPE_ALIASING => (
                    2,
                    b.Anonymous.Aliasing.pResourceBefore.is_none()
                        && b.Anonymous.Aliasing.pResourceAfter.is_none(),
                ),
                _ => (4, true),
            }
        };
        let col = if col < 4 && !global { col + 1 } else { col };
        row[col].fetch_add(1, Relaxed);
    }
}

/// Counts one full wait of ours from `origin` (a null unordered access barrier; or an enhanced
/// global barrier with `enhanced`).
pub(crate) fn full(origin: Origin, enhanced: bool) {
    if stats() {
        HOST[origin as usize][if enhanced { 5 } else { 0 }].fetch_add(1, Relaxed);
    }
}

/// The title's barrier call of `kinds` (0 transition, 1 aliasing, 2 unordered access), each with
/// whether it names a resource and whether that is a buffer.
pub(crate) fn title_barrier(entries: impl Iterator<Item = (u32, bool, bool)>) {
    if !stats() {
        return;
    }
    TITLE[T_CALLS].fetch_add(1, Relaxed);
    for (kind, named, buffer) in entries {
        let i = match (kind, named) {
            (0, _) => T_TRANSITIONS,
            (1, _) => T_ALIAS,
            (2, true) => T_NAMED,
            (2, false) => T_NULL,
            _ => continue,
        };
        TITLE[i].fetch_add(1, Relaxed);
        if buffer {
            TITLE[T_BUFFERS].fetch_add(1, Relaxed);
        }
    }
}

/// The title's pipeline sync `(flags, control)`.
pub(crate) fn title_sync(flags: u32, control: u32) {
    if !stats() {
        return;
    }
    TITLE[T_SYNCS].fetch_add(1, Relaxed);
    let mut shapes = SYNC_SHAPES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, n)) = shapes.iter_mut().find(|(s, _)| *s == (flags, control)) {
        *n += 1;
    } else if shapes.len() < 16 {
        shapes.push(((flags, control), 1));
    }
}

/// What a call of barrier groups asks, read where the title makes the call (its arrays are gone
/// by the time a thin recording is translated): the union of its barriers' sync and access, its
/// barriers by type, and whether it needs a wait.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(crate) struct Groups {
    /// Sync before, then sync after (high half).
    pub(crate) sync: u64,
    /// Access before, then access after (high half), of the barriers that need a wait.
    pub(crate) access: u64,
    /// [`READ`], [`WAIT`], [`COMPUTE`], [`UNKNOWN`]; buffer barriers << 16, texture << 32,
    /// global << 48 (each up to 0xffff).
    pub(crate) info: u64,
}

const READ: u64 = 1;
const WAIT: u64 = 2;
const COMPUTE: u64 = 4;
const UNKNOWN: u64 = 8;

const SYNC_KNOWN: u32 = (D3D12_BARRIER_SYNC_ALL.0
    | D3D12_BARRIER_SYNC_DRAW.0
    | D3D12_BARRIER_SYNC_INDEX_INPUT.0
    | D3D12_BARRIER_SYNC_VERTEX_SHADING.0
    | D3D12_BARRIER_SYNC_PIXEL_SHADING.0
    | D3D12_BARRIER_SYNC_DEPTH_STENCIL.0
    | D3D12_BARRIER_SYNC_RENDER_TARGET.0
    | D3D12_BARRIER_SYNC_COMPUTE_SHADING.0
    | D3D12_BARRIER_SYNC_RAYTRACING.0
    | D3D12_BARRIER_SYNC_COPY.0
    | D3D12_BARRIER_SYNC_RESOLVE.0
    | D3D12_BARRIER_SYNC_EXECUTE_INDIRECT.0
    | D3D12_BARRIER_SYNC_ALL_SHADING.0
    | D3D12_BARRIER_SYNC_NON_PIXEL_SHADING.0
    | D3D12_BARRIER_SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO.0
    | D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW.0
    | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE.0
    | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE.0) as u32;
const COMPUTE_SYNC: u32 = D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32;
/// Every access that writes. `COMMON` (0) is taken as a write too.
const WRITES: u32 = (D3D12_BARRIER_ACCESS_RENDER_TARGET.0
    | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0
    | D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE.0
    | D3D12_BARRIER_ACCESS_STREAM_OUTPUT.0
    | D3D12_BARRIER_ACCESS_COPY_DEST.0
    | D3D12_BARRIER_ACCESS_RESOLVE_DEST.0
    | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE.0
    | D3D12_BARRIER_ACCESS_VIDEO_DECODE_WRITE.0
    | D3D12_BARRIER_ACCESS_VIDEO_PROCESS_WRITE.0
    | D3D12_BARRIER_ACCESS_VIDEO_ENCODE_WRITE.0) as u32;
const READS: u32 = (D3D12_BARRIER_ACCESS_VERTEX_BUFFER.0
    | D3D12_BARRIER_ACCESS_CONSTANT_BUFFER.0
    | D3D12_BARRIER_ACCESS_INDEX_BUFFER.0
    | D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ.0
    | D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0
    | D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT.0
    | D3D12_BARRIER_ACCESS_COPY_SOURCE.0
    | D3D12_BARRIER_ACCESS_RESOLVE_SOURCE.0
    | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ.0
    | D3D12_BARRIER_ACCESS_SHADING_RATE_SOURCE.0
    | D3D12_BARRIER_ACCESS_VIDEO_DECODE_READ.0
    | D3D12_BARRIER_ACCESS_VIDEO_PROCESS_READ.0
    | D3D12_BARRIER_ACCESS_VIDEO_ENCODE_READ.0) as u32;
const NO_ACCESS: u32 = D3D12_BARRIER_ACCESS_NO_ACCESS.0 as u32;

/// Whether one barrier `(sync before, sync after, access before, access after)` orders work:
/// something ran before it and something waits after (syncs not none, access before not none),
/// and either side writes.
fn waits(sync_before: u32, sync_after: u32, before: u32, after: u32) -> bool {
    let writes = |a: u32| a == 0 || a & WRITES != 0;
    sync_before != 0
        && sync_after != 0
        && before & NO_ACCESS == 0
        && (writes(before) || writes(after))
}

/// Whether a title pipeline sync's `flags` ask for a wait on the host: colour and depth block
/// flushes (0x3f), shader partial flushes (CS, VS, PS), a full idle, texture and shader cache
/// writebacks and invalidations; `0` too. Front-end, prefetch and constant cache flushes alone do
/// not. (sandbar's `sync_flags_need_uav`, GPL-3.0.)
pub(crate) fn sync_needs_wait(flags: u32) -> bool {
    const SYNC_MASK: u32 = 0x0000_003f
        | 0x0002_0000
        | 0x0010_0000
        | 0x0100_0000
        | 0x0020_0000
        | 0x0000_0800
        | 0x0000_1000
        | 0x0000_2000
        | 0x0004_0000
        | 0x0040_0000
        | 0x0080_0000;
    flags == 0 || flags & SYNC_MASK != 0
}

/// Whether a title buffer transition `(before, after)` (console states) involves anything but read
/// states (common, a write, a console-only bit), and so orders shader writes. (After sandbar's
/// `buffer_transition_needs_uav`, GPL-3.0, which lists the write states instead.)
pub(crate) fn buffer_transition_waits(before: u32, after: u32) -> bool {
    // Vertex and constant, index, depth read, non-pixel and pixel shader resource, indirect
    // arguments, copy source, resolve source.
    const READ_STATES: u32 = 0x1 | 0x2 | 0x20 | 0x40 | 0x80 | 0x200 | 0x800 | 0x2000;
    before == 0 || after == 0 || (before | after) & !READ_STATES != 0
}

/// A title pipeline sync: whether our wait for it is recorded (`DILIH_BARRIER_SCOPE`); counted.
pub(crate) fn sync_kept(flags: u32) -> bool {
    match SCOPE.get() {
        ON | NARROW if !sync_needs_wait(flags) => {
            TITLE[S_LEFT].fetch_add(1, Relaxed);
            false
        }
        VERIFY if !sync_needs_wait(flags) => {
            TITLE[S_WOULD].fetch_add(1, Relaxed);
            true
        }
        _ => true,
    }
}

/// Whether a title barrier call's entry `(kind, flags, state before, state after)` on a buffer
/// orders nothing: a read-only transition, or a split barrier's begin (its end transitions).
pub(crate) fn buffer_entry_quiet(kind: u32, flags: u32, before: u32, after: u32) -> bool {
    const BEGIN_ONLY: u32 = 1;
    kind == 0 && (flags & BEGIN_ONLY != 0 || !buffer_transition_waits(before, after))
}

/// A title barrier call whose buffer entries all order nothing: our wait for buffers is left out
/// (`1`, `2`; returns false) or counted only (verify, off; returns true).
pub(crate) fn buffers_wait_kept() -> bool {
    match SCOPE.get() {
        ON | NARROW => {
            TITLE[S_LEFT].fetch_add(1, Relaxed);
            false
        }
        VERIFY => {
            TITLE[S_WOULD].fetch_add(1, Relaxed);
            true
        }
        _ => true,
    }
}

impl Groups {
    /// Whether it was read (else nothing is known of it).
    pub(crate) fn known(&self) -> bool {
        self.info & READ != 0 && self.info & UNKNOWN == 0
    }

    /// The words a thin recording keeps it in, and back.
    pub(crate) fn words(&self) -> [u64; 3] {
        [self.sync, self.access, self.info]
    }
    pub(crate) fn of_words(w: &[u64]) -> Groups {
        match w {
            [sync, access, info, ..] => Groups {
                sync: *sync,
                access: *access,
                info: *info,
            },
            _ => Groups::default(),
        }
    }

    /// The title's `count` groups at `groups`, read only while either switch is on.
    pub(crate) fn read(count: u32, groups: *const u8) -> Groups {
        if groups.is_null() || count == 0 || (!stats() && SCOPE.get() == OFF) {
            return Groups::default();
        }
        // SAFETY: the title's array of `count` groups and the barrier arrays they point at.
        unsafe { Self::read_raw(count, groups) }
    }

    /// # Safety
    /// `groups` holds `count` 16-byte groups, each pointing at its barriers.
    unsafe fn read_raw(count: u32, groups: *const u8) -> Groups {
        let unknown = Groups {
            info: READ | UNKNOWN,
            ..Groups::default()
        };
        if count > 256 {
            return unknown;
        }
        let (mut sync_before, mut sync_after, mut before, mut after) = (0u32, 0u32, 0u32, 0u32);
        let (mut wait, mut compute, mut per_type) = (false, true, [0u64; 3]);
        for g in 0..count as usize {
            // SAFETY: the caller's.
            let (kind, n, at) = unsafe {
                let p = groups.add(16 * g);
                (
                    p.cast::<u32>().read_unaligned(),
                    p.add(4).cast::<u32>().read_unaligned(),
                    p.add(8).cast::<*const u8>().read_unaligned(),
                )
            };
            let size = match kind {
                0 => 16,
                1 => 64,
                2 => 40,
                _ => return unknown,
            };
            if n > 4096 || (n > 0 && at.is_null()) {
                return unknown;
            }
            per_type[[2, 1, 0][kind as usize]] += u64::from(n);
            for i in 0..n as usize {
                // SAFETY: the caller's; every barrier type starts with these four words.
                let [sb, sa, ab, aa] = std::array::from_fn(|k| unsafe {
                    at.add(size * i + 4 * k).cast::<u32>().read_unaligned()
                });
                let split = D3D12_BARRIER_SYNC_SPLIT.0 as u32;
                if (sb | sa) & !(SYNC_KNOWN | split) != 0
                    || (ab | aa) & !(WRITES | READS | NO_ACCESS) != 0
                {
                    return unknown;
                }
                if !waits(sb, sa, ab, aa) {
                    continue;
                }
                wait = true;
                (sync_before, sync_after, before, after) =
                    (sync_before | sb, sync_after | sa, before | ab, after | aa);
                compute &= sb == COMPUTE_SYNC && sa == COMPUTE_SYNC;
            }
        }
        let [b, t, g] = per_type.map(|n| n.min(0xffff));
        let flags = READ | if wait { WAIT } else { 0 } | if wait && compute { COMPUTE } else { 0 };
        Groups {
            sync: u64::from(sync_before) | u64::from(sync_after) << 32,
            access: u64::from(before) | u64::from(after) << 32,
            info: flags | b << 16 | t << 32 | g << 48,
        }
    }
}

/// What to record for a title call of barrier groups (`full_wait`: our full wait after the quiet
/// and merge checks would be recorded): `None` nothing, `Some(false)` the legacy full wait,
/// `Some(true)` one enhanced global barrier of the call's own sync scope. `written`: the
/// list wrote since its last full wait (for verify).
pub(crate) fn groups_wait(g: &Groups, written: impl FnOnce() -> bool) -> Option<bool> {
    let mode = SCOPE.get();
    if stats() {
        let info = g.info;
        TITLE[T_GROUPS].fetch_add(1, Relaxed);
        for (i, shift) in [(T_G_BUFFER, 16), (T_G_TEXTURE, 32), (T_G_GLOBAL, 48)] {
            TITLE[i].fetch_add(info >> shift & 0xffff, Relaxed);
        }
        if info & READ == 0 || info & UNKNOWN != 0 {
            TITLE[T_G_UNKNOWN].fetch_add(1, Relaxed);
        } else if info & WAIT != 0 {
            TITLE[T_G_WAIT].fetch_add(1, Relaxed);
            if info & COMPUTE != 0 {
                TITLE[T_G_COMPUTE].fetch_add(1, Relaxed);
            }
        }
    }
    let no_wait = g.known() && g.info & WAIT == 0;
    match mode {
        ON | NARROW if no_wait => {
            TITLE[S_LEFT].fetch_add(1, Relaxed);
            None
        }
        VERIFY if no_wait => {
            TITLE[S_WOULD].fetch_add(1, Relaxed);
            if written() {
                TITLE[S_WOULD_WRITTEN].fetch_add(1, Relaxed);
            }
            Some(false)
        }
        NARROW if g.known() && g.info & WAIT != 0 && enhanced() => Some(true),
        _ => Some(false),
    }
}

/// Whether the scope is set at all (`1`, `2` or `verify`).
pub(crate) fn active() -> bool {
    SCOPE.get() != OFF
}

/// Whether the scope is on (`1` or `2`); for verify, false.
pub(crate) fn on() -> bool {
    matches!(SCOPE.get(), ON | NARROW)
}

/// Whether an argument clamp leaves out its own wait before its pass: `standing`, a full wait
/// stands in its list with nothing written since. Counted; with verify, only counted.
pub(crate) fn clamp_lead(standing: bool) -> bool {
    match SCOPE.get() {
        ON | NARROW if standing => {
            TITLE[S_LEFT].fetch_add(1, Relaxed);
            true
        }
        VERIFY if standing => {
            TITLE[S_WOULD].fetch_add(1, Relaxed);
            false
        }
        _ => false,
    }
}

std::thread_local! {
    /// (`DILIH_BARRIER_SCOPE`) The next argument clamp recorded on this thread leaves out its
    /// wait before its pass ([`set_lead_skip`]).
    static LEAD_SKIP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// shortcut: a thread-local hands the clamp's lead decision to `crate::indirect` without
/// threading a flag through its many test callers; set right before the clamp, taken in it.
pub(crate) fn set_lead_skip(skip: bool) {
    LEAD_SKIP.with(|c| c.set(skip));
}
pub(crate) fn take_lead_skip() -> bool {
    LEAD_SKIP.with(|c| c.replace(false))
}

/// Whether the card has enhanced barriers (checked once, said once).
fn enhanced() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        #[cfg(windows)]
        let known = crate::host::host().is_some_and(|host| {
            // SAFETY: a feature structure of its size.
            unsafe {
                host.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS12,
                        (&raw mut o).cast(),
                        size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
                    )
                    .is_ok()
            }
        });
        #[cfg(not(windows))]
        let known = false;
        let on =
            known && o.EnhancedBarriersSupported.as_bool() && !crate::hostcaps::pretend_pascal();
        tracing::info!(
            "DILIH_BARRIER_SCOPE=2: enhanced barriers {}",
            if on {
                "supported: group waits in the title's sync scope"
            } else {
                "not supported: legacy waits"
            }
        );
        on
    })
}

/// Records [`groups_wait`]'s `Some(true)`: one enhanced global barrier in `g`'s sync scope (split
/// bits left out; none left: all), access common. False if the list has no enhanced barriers (the
/// caller records the legacy wait).
#[cfg(windows)]
pub(crate) fn record_scoped_wait(list: &ID3D12GraphicsCommandList, g: &Groups) -> bool {
    use windows::core::Interface;
    let Ok(list7) = list.cast::<ID3D12GraphicsCommandList7>() else {
        return false;
    };
    let scope = |bits: u32| {
        let bits = bits & !(D3D12_BARRIER_SYNC_SPLIT.0 as u32);
        D3D12_BARRIER_SYNC(if bits == 0 {
            D3D12_BARRIER_SYNC_ALL.0
        } else {
            bits as i32
        })
    };
    let global = [D3D12_GLOBAL_BARRIER {
        SyncBefore: scope(g.sync as u32),
        SyncAfter: scope((g.sync >> 32) as u32),
        AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
        AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
    }];
    // SAFETY: an open list; the barrier outlives the call.
    unsafe {
        list7.Barrier(&[D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 {
                pGlobalBarriers: global.as_ptr(),
            },
        }])
    };
    full(Origin::TitleGroups, true);
    true
}

/// For the frame lines.
pub(crate) fn line(frames: f64) {
    let mode = SCOPE.get();
    if !stats() && mode == OFF {
        return;
    }
    let f = frames.max(1.0);
    let t: [f64; 17] = std::array::from_fn(|i| TITLE[i].swap(0, Relaxed) as f64 / f);
    let h: [[f64; 6]; ORIGINS] =
        std::array::from_fn(|o| std::array::from_fn(|c| HOST[o][c].swap(0, Relaxed) as f64 / f));
    let mut shapes = std::mem::take(&mut *SYNC_SHAPES.lock().unwrap_or_else(|e| e.into_inner()));
    shapes.sort_by_key(|s| std::cmp::Reverse(s.1));
    let shapes: Vec<String> = shapes
        .iter()
        .map(|((fl, c), n)| format!("{fl:#x}/{c:#x} {:.0}", *n as f64 / f))
        .collect();
    let origins: Vec<String> = ORIGIN_NAMES
        .iter()
        .zip(&h)
        .filter(|(_, r)| r.iter().any(|&v| v > 0.0))
        .map(|(name, r)| {
            format!("{name}: {:.0} global UAV, {:.0} named UAV, {:.0} global aliasing, {:.0} named aliasing, {:.0} transitions, {:.0} enhanced global", r[0], r[1], r[2], r[3], r[4], r[5])
        })
        .collect();
    let global: f64 = h.iter().map(|r| r[0] + r[2] + r[5]).sum();
    let mode = ["off", "1", "2", "verify"][mode as usize];
    tracing::info!(
        "barriers per frame (DILIH_BARRIER_STATS, live): the title emitted {:.0} barrier calls ({:.0} transitions, {:.0} named UAV, \
         {:.0} null UAV, {:.0} aliasing, {:.0} entries naming buffers), {:.0} pipeline syncs (flags/control: {}), {:.0} calls of \
         barrier groups ({:.0} buffer, {:.0} texture, {:.0} global barriers; {:.0} calls need a wait by their access, {:.0} of them \
         compute to compute only, {:.0} unknown); we recorded {global:.0} full waits: {}; DILIH_BARRIER_SCOPE={mode}: {:.0} waits left \
         out, verify: {:.0} would be, {:.0} of them with something written in the list since its last full wait",
        t[T_CALLS],
        t[T_TRANSITIONS],
        t[T_NAMED],
        t[T_NULL],
        t[T_ALIAS],
        t[T_BUFFERS],
        t[T_SYNCS],
        shapes.join(", "),
        t[T_GROUPS],
        t[T_G_BUFFER],
        t[T_G_TEXTURE],
        t[T_G_GLOBAL],
        t[T_G_WAIT],
        t[T_G_COMPUTE],
        t[T_G_UNKNOWN],
        origins.join("; "),
        t[S_LEFT],
        t[S_WOULD],
        t[S_WOULD_WRITTEN],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(kind: u32, barriers: &[[u32; 4]], size: usize) -> (Vec<u8>, Vec<u8>) {
        let mut data = vec![0u8; size * barriers.len()];
        for (i, b) in barriers.iter().enumerate() {
            for (k, w) in b.iter().enumerate() {
                data[size * i + 4 * k..][..4].copy_from_slice(&w.to_le_bytes());
            }
        }
        let mut g = Vec::new();
        g.extend_from_slice(&kind.to_le_bytes());
        g.extend_from_slice(&(barriers.len() as u32).to_le_bytes());
        g.extend_from_slice(&(data.as_ptr() as usize as u64).to_le_bytes());
        (g, data)
    }

    fn read(kind: u32, barriers: &[[u32; 4]]) -> Groups {
        let size = [16, 64, 40].get(kind as usize).copied().unwrap_or(16);
        let (g, _data) = group(kind, barriers, size);
        // SAFETY: one group pointing at `_data`, alive here.
        unsafe { Groups::read_raw(1, g.as_ptr()) }
    }

    const CS: u32 = D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 as u32;
    const PS: u32 = D3D12_BARRIER_SYNC_PIXEL_SHADING.0 as u32;
    const UAV: u32 = D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0 as u32;
    const SRV: u32 = D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 as u32;

    /// A wait only where a side writes and something ran before; compute-only marked; unknown
    /// bits keep the wait.
    #[test]
    fn groups_need_a_wait_only_where_their_access_says() {
        let raw = read(2, &[[CS, CS, UAV, UAV]]);
        assert!(
            raw.known() && raw.info & WAIT != 0 && raw.info & COMPUTE != 0,
            "{raw:?}"
        );
        assert_eq!(raw.info >> 16 & 0xffff, 1);
        let war = read(2, &[[PS, CS, SRV, UAV]]);
        assert!(war.info & WAIT != 0 && war.info & COMPUTE == 0);
        let rr = read(1, &[[PS, CS, SRV, SRV]]);
        assert!(rr.known() && rr.info & WAIT == 0 && rr.info >> 32 & 0xffff == 1);
        assert_eq!(
            read(2, &[[0, CS, UAV, UAV]]).info & WAIT,
            0,
            "nothing before"
        );
        assert_eq!(
            read(2, &[[CS, 0, UAV, UAV]]).info & WAIT,
            0,
            "nothing after"
        );
        assert_eq!(raw.sync, u64::from(CS) | u64::from(CS) << 32);
        assert_eq!(
            read(1, &[[CS, PS, NO_ACCESS, UAV]]).info & WAIT,
            0,
            "no access before"
        );
        assert_ne!(
            read(0, &[[CS, CS, 0, SRV]]).info & WAIT,
            0,
            "common taken as a write"
        );
        assert!(
            !read(0, &[[1 << 29, CS, UAV, UAV]]).known(),
            "unknown sync bit"
        );
        assert!(!read(7, &[]).known(), "unknown type");
        let g = read(2, &[[CS, CS, UAV, UAV]]);
        assert_eq!(Groups::of_words(&g.words()), g);
        assert!(!Groups::of_words(&[1]).known());
    }

    /// The pipeline sync shapes seen in play: 0x100000 and 0x700000 wait, 0xc280 does not.
    #[test]
    fn syncs_wait_by_their_flush_bits() {
        assert!(sync_needs_wait(0x10_0000) && sync_needs_wait(0x70_0000) && sync_needs_wait(0));
        assert!(!sync_needs_wait(0xc280));
        assert!(!buffer_transition_waits(0x80 | 0x40, 0x200), "read to read");
        assert!(
            buffer_transition_waits(0x8, 0x200)
                && buffer_transition_waits(0x200, 0x8)
                && buffer_transition_waits(0, 0x80)
        );
    }
}
