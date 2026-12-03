//! Tracy (`--features tracy`): zones for our spans, the frame mark, plots,
//! names for the title's threads and GPU zones per submission.
//!
//! Tracy runs on demand (nothing is gathered until a viewer connects) and
//! listens on the local machine only. A zone's source location is made once
//! per span name (leaked: some 60 names) and found again by the name's
//! address ([`super::stages::location`]).

use std::cell::Cell;
use std::ffi::{CString, c_void};
use std::sync::Mutex;

use tracy_client::sys;
use windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue;

/// Whether a viewer is connected.
#[inline]
pub(super) fn connected() -> bool {
    // SAFETY: a plain query of the profiler.
    unsafe { sys::___tracy_connected() != 0 }
}

/// A zone's colour by what its name says it is (0xRRGGBB; 0: Tracy's own).
fn colour(name: &str) -> u32 {
    let starts = |p: &str| name.starts_with(p);
    if starts("submit: ") {
        0x4C_AF_50
    } else if starts("sending: ") {
        0x00_96_88
    } else if starts("landing: ") || starts("relay") {
        0x21_96_F3
    } else if starts("the title's") {
        0xFF_98_00
    } else if name.contains("wait") {
        0x9E_9E_9E
    } else if starts("list translation") {
        0x9C_27_B0
    } else if starts("pipeline") {
        0xE9_1E_63
    } else {
        0
    }
}

/// A source location for spans named `name`, kept for good.
fn location(name: &'static str) -> *mut c_void {
    let text = |s: &str| CString::new(s.replace('\0', " ")).unwrap_or_default().into_raw().cast_const();
    let data = Box::new(sys::___tracy_source_location_data {
        name: text(name),
        function: c"dilih".as_ptr(),
        file: c"dilih-gpu".as_ptr(),
        line: 0,
        color: colour(name),
    });
    Box::into_raw(data).cast()
}

/// A Tracy zone (inactive: no viewer, or the name table full).
pub(super) struct Zone(Option<sys::___tracy_c_zone_context>);

impl Zone {
    #[inline]
    pub(super) fn begin(name: &'static str) -> Zone {
        let at = super::stages::location(name, || location(name));
        if at.is_null() {
            return Zone(None);
        }
        // SAFETY: a source location that lives for good.
        let ctx = unsafe { sys::___tracy_emit_zone_begin(at.cast_const().cast(), 1) };
        Zone((ctx.active != 0).then_some(ctx))
    }

    #[inline]
    pub(super) fn end(&mut self) {
        if let Some(ctx) = self.0.take() {
            // SAFETY: the zone begun on this thread (zones are not sent).
            unsafe { sys::___tracy_emit_zone_end(ctx) };
        }
    }
}

/// The frame mark (at each present).
#[inline]
pub(super) fn frame_mark() {
    // SAFETY: the default frame set.
    unsafe { sys::___tracy_emit_frame_mark(std::ptr::null()) };
}

/// The frame's numbers as plots.
pub(super) fn plots(row: &super::csv::Row) {
    const PLOTS: [(&std::ffi::CStr, &str); 8] = [
        (c"frame ms", "frame_ms"),
        (c"preparing ms", "preparing_ms"),
        (c"copies ms", "copies_ms"),
        (c"textures ms", "textures_ms"),
        (c"GPU wait ms", "gpu_wait_ms"),
        (c"copy-back ms", "copy_back_ms"),
        (c"submissions", "submissions"),
        (c"draws", "draws"),
    ];
    for (name, column) in PLOTS {
        if let Some(v) = row.get(column) {
            // SAFETY: a static name.
            unsafe { sys::___tracy_emit_plot(name.as_ptr(), v) };
        }
    }
}

thread_local! {
    /// 0: not looked at; 1: has a name of its own, or named as a title
    /// thread that presents; 2: named by us as another title thread.
    static NAMED: Cell<u8> = const { Cell::new(0) };
}

/// Names a title thread for Tracy if it has no name of its own
/// (`title thread <id>`, or `title render <id>` for the one that presents).
pub(super) fn title_thread(present: bool) {
    let _ = NAMED.try_with(|named| {
        let state = named.get();
        if state == 1 || (state == 2 && !present) {
            return;
        }
        if state == 0 && !own_name_empty() {
            named.set(1);
            return;
        }
        // SAFETY: a plain query.
        let id = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        let name = format!("title {} {id}", if present { "render" } else { "thread" });
        if let Ok(text) = CString::new(name) {
            // SAFETY: Tracy copies the name.
            unsafe { sys::___tracy_set_thread_name(text.as_ptr()) };
        }
        named.set(if present { 1 } else { 2 });
    });
}

/// Whether this thread's description is empty.
fn own_name_empty() -> bool {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadDescription};
    let mut text: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: this thread's pseudo handle; the text is freed below.
    if unsafe { GetThreadDescription(GetCurrentThread(), &mut text) } < 0 || text.is_null() {
        return true;
    }
    // SAFETY: a NUL-terminated wide string the call allocated with LocalAlloc.
    unsafe {
        let empty = *text == 0;
        LocalFree(text.cast());
        empty
    }
}

/// GPU zones from the card's stamps around each submission.
// TODO: GPU zones per title pass. `crate::host::psoprof` already stamps every
// pipeline run and reads the stamps at the list's reset; what is missing is
// giving them to Tracy in the card's order (it wants rising times per
// context), while lists are reset in another order.
struct Ring {
    context: tracy_client::GpuContext,
    queue: ID3D12CommandQueue,
    /// Per place of the stamp ring: the zone of the submission using it.
    spans: Vec<Option<tracy_client::GpuSpan>>,
    /// The last stamp given to Tracy (they must not go back).
    last: u64,
    /// Whether a viewer was connected at the last submission.
    connected: bool,
    /// Submissions since the clocks were last put side by side.
    since_sync: u32,
}

static RING: Mutex<Option<Ring>> = Mutex::new(None);

/// Submissions between two clock syncs.
const SYNC_EVERY: u32 = 2_000;

/// The card's timestamp now (from the queue's clock calibration).
fn gpu_now(queue: &ID3D12CommandQueue) -> Option<i64> {
    let (mut gpu, mut cpu) = (0u64, 0u64);
    // SAFETY: a live queue and two out values.
    unsafe { queue.GetClockCalibration(&mut gpu, &mut cpu) }.ok()?;
    i64::try_from(gpu).ok()
}

/// The stamp ring was made on `queue`, with `slots` places.
pub(super) fn gpu_ring(queue: &ID3D12CommandQueue, slots: usize) {
    let client = tracy_client::Client::start();
    // SAFETY: a live queue.
    let Ok(frequency) = (unsafe { queue.GetTimestampFrequency() }) else { return };
    let Some(now) = gpu_now(queue) else { return };
    let period = 1e9 / frequency.max(1) as f64;
    match client.new_gpu_context(Some("drawing queue (submissions)"), tracy_client::GpuContextType::Direct3D12, now, period as f32) {
        Ok(context) => {
            *RING.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ring {
                context,
                queue: queue.clone(),
                spans: (0..slots).map(|_| None).collect(),
                last: 0,
                connected: false,
                since_sync: 0,
            });
        }
        Err(e) => tracing::warn!(error = %e, "no Tracy GPU context"),
    }
}

/// The ring's place `slot` is about to be used by a submission; the one that
/// used it before ran from `start` to `end` (card ticks; 0: not written).
pub(super) fn gpu_submission(slot: usize, start: u64, end: u64) {
    let mut ring = RING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(r) = ring.as_mut() else { return };
    let connected = connected();
    if connected != r.connected {
        // Zones begun before a viewer came (or for one that went) are not
        // its own: they are dropped without their times.
        r.spans.iter_mut().for_each(|s| *s = None);
        r.connected = connected;
        r.since_sync = SYNC_EVERY;
    }
    if !connected || slot >= r.spans.len() {
        return;
    }
    if let Some(span) = r.spans[slot].take() {
        let start = if start == 0 { r.last } else { start.max(r.last) };
        let end = end.max(start);
        span.upload_timestamp_start(start as i64);
        span.upload_timestamp_end(end as i64);
        r.last = end;
    }
    r.since_sync += 1;
    if r.since_sync >= SYNC_EVERY
        && let Some(now) = gpu_now(&r.queue)
    {
        r.context.sync_gpu_time(now);
        r.since_sync = 0;
    }
    if let Ok(mut span) = r.context.span_alloc("submission", "dilih", "dilih-gpu", 0) {
        span.end_zone();
        r.spans[slot] = Some(span);
    }
}
