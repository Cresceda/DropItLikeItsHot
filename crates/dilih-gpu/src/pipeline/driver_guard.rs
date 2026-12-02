//! A pipeline worker whose driver compile dies is given up, not the run.
//!
//! On AMD cards the driver's shader compiler has been seen to fault inside
//! `CreateGraphicsPipelineState` / `CreateComputePipelineState`: a read of
//! one of the first pages of the address space from inside the driver's
//! compiler DLL, on a different pipeline from run to run. Unhandled, that
//! access violation ends the whole process. With the guard on, such a fault
//! on a pipeline worker (and only while that worker is inside the driver's
//! compile, [`in_driver`]) is caught: the handler notes which worker, wakes
//! the watcher thread and parks the faulting thread for good. It does no
//! more there (no allocation, no lock, no log): the fault may have come
//! while the driver's heap or a lock of the process was held. The watcher
//! (`make::worker_lost`) then queues the pipeline again or gives it up, and
//! starts another worker in place of the parked one.
//!
//! What it cannot help: a driver that faulted while holding a lock of its
//! own keeps it, and later compiles that need that lock wait for good (the
//! pipelines they make are then dropped as ones not ready are); and each
//! parked worker keeps its stack. Faults at other addresses, on other
//! threads, or outside the compile go on to the next handler as before.
//!
//! `DILIH_COMPILE_GUARD`: unset, on where the host card is AMD's and off
//! elsewhere; `1` on for any card; `0` off.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// Workers the guard tells apart over a run; one started past these (a
/// replacement of a replacement, many times over) runs unguarded.
pub(super) const SLOTS: usize = 128;

/// Addresses below this are the null pages: the faults that are caught.
const NULL_PAGES: usize = 0x1_0000;

static TRIPPED: [AtomicBool; SLOTS] = [const { AtomicBool::new(false) }; SLOTS];
static FAULT_AT: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
static FAULT_CODE_AT: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);
/// The auto-reset event the handler sets for the watcher (a raw handle; 0:
/// the guard is not installed).
static WAKE: AtomicUsize = AtomicUsize::new(0);
/// Workers given up since the start.
pub(crate) static LOST: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// This thread's worker slot (`usize::MAX`: not a guarded worker).
    static SLOT: Cell<usize> = const { Cell::new(usize::MAX) };
    /// Whether this thread is inside the driver's compile of a pipeline.
    static IN_DRIVER: Cell<bool> = const { Cell::new(false) };
}

/// Whether the guard is wanted (see the module's notes); decided once.
pub(super) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("DILIH_COMPILE_GUARD").ok();
        match asked.as_deref().map(str::trim) {
            Some("0") => false,
            Some("1") => true,
            _ => crate::host::host().is_some_and(|h| crate::indirect::amd(&h.device)),
        }
    })
}

/// Whether the guard's handler and watcher are running.
pub(super) fn installed() -> bool {
    WAKE.load(Ordering::Acquire) != 0
}

/// Gives the calling worker thread a slot of its own, if the guard runs and
/// slots are left; the slot, if any.
pub(super) fn enlist() -> Option<usize> {
    if !installed() {
        return None;
    }
    let slot = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
    if slot >= SLOTS {
        return None;
    }
    SLOT.set(slot);
    Some(slot)
}

/// Runs `compile` (a call into the driver that makes a pipeline) with this
/// thread marked as inside it, if it is a guarded worker.
pub(crate) fn in_driver<R>(compile: impl FnOnce() -> R) -> R {
    struct Leave(bool);
    impl Drop for Leave {
        fn drop(&mut self) {
            if self.0 {
                IN_DRIVER.set(false);
            }
        }
    }
    let guarded = SLOT.try_with(Cell::get).is_ok_and(|slot| slot < SLOTS);
    if guarded {
        IN_DRIVER.set(true);
    }
    let _leave = Leave(guarded);
    compile()
}

/// Where the worker at `slot` faulted: (address read or written, address of
/// the faulting instruction).
pub(super) fn fault_of(slot: usize) -> (u64, u64) {
    (FAULT_AT[slot].load(Ordering::Relaxed), FAULT_CODE_AT[slot].load(Ordering::Relaxed))
}

/// Starts the watcher, which calls `lost` with the slot of each worker the
/// handler parked, and puts the handler first in the process's chain. Once;
/// whether the guard runs.
pub(super) fn install(lost: fn(usize)) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler;
    use windows_sys::Win32::System::Threading::CreateEventW;
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: an unnamed auto-reset event, unsignalled, default security.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            tracing::warn!("driver compile guard: no event, so compiler faults are not caught");
            return;
        }
        // (As a number: the raw handle may not cross to the watcher's thread.)
        let raw = event as usize;
        let watcher = std::thread::Builder::new().name("dilih-compile-guard".into()).spawn(move || watch(raw, lost));
        if let Err(e) = watcher {
            tracing::warn!(error = %e, "driver compile guard: no watcher thread, so compiler faults are not caught");
            return;
        }
        WAKE.store(raw, Ordering::Release);
        // SAFETY: a plain function that lives as long as the process.
        unsafe { AddVectoredExceptionHandler(1, Some(on_exception)) };
        tracing::info!(
            "driver compile guard on: a worker the driver's compiler faults under is replaced, its pipeline made again once (DILIH_COMPILE_GUARD=0: off)"
        );
    });
    installed()
}

/// The watcher: waits for the handler's wake and hands each parked worker's
/// slot to `lost`.
fn watch(event: usize, lost: fn(usize)) {
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    loop {
        // SAFETY: the event lives as long as the process.
        unsafe { WaitForSingleObject(event as windows_sys::Win32::Foundation::HANDLE, INFINITE) };
        for (slot, tripped) in TRIPPED.iter().enumerate() {
            if tripped.swap(false, Ordering::AcqRel) {
                LOST.fetch_add(1, Ordering::Relaxed);
                lost(slot);
            }
        }
    }
}

/// The handler (see the module's notes): an access violation in the null
/// pages on a guarded worker inside the driver's compile parks that worker.
unsafe extern "system" fn on_exception(info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
    use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
    use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_CONTINUE_SEARCH;
    use windows_sys::Win32::System::Threading::{INFINITE, SetEvent, Sleep};
    // SAFETY: the system passes a live record.
    let record = unsafe { &*(*info).ExceptionRecord };
    if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION
        || record.NumberParameters < 2
        || record.ExceptionInformation[1] >= NULL_PAGES
    {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let slot = SLOT.try_with(Cell::get).unwrap_or(usize::MAX);
    if slot >= SLOTS || !IN_DRIVER.try_with(Cell::get).unwrap_or(false) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let _ = IN_DRIVER.try_with(|c| c.set(false));
    FAULT_AT[slot].store(record.ExceptionInformation[1] as u64, Ordering::Relaxed);
    FAULT_CODE_AT[slot].store(record.ExceptionAddress as usize as u64,Ordering::Relaxed);
    TRIPPED[slot].store(true, Ordering::Release);
    let event = WAKE.load(Ordering::Acquire);
    if event != 0 {
        // SAFETY: the event lives as long as the process.
        unsafe { SetEvent(event as windows_sys::Win32::Foundation::HANDLE) };
    }
    loop {
        // SAFETY: a plain sleep; this thread never runs on.
        unsafe { Sleep(INFINITE) };
    }
}
