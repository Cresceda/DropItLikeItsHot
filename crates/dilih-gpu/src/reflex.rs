//! NVIDIA Reflex without frame generation, through NvAPI (`DILIH_REFLEX`, off
//! by default). With frame generation Streamline's Reflex is on already
//! (`crate::streamline`) and takes this switch's mode instead; frames made by
//! frame generation do not count toward the frame rate we aim for, so this is
//! Reflex with frame generation off.
//!
//! - `DILIH_REFLEX=1`: low latency mode: the driver's sleep
//!   (`NvAPI_D3D_Sleep`) before the title's frame begins (its wait for the
//!   frame's tick returned), so the title's simulation starts as late as the
//!   card allows; latency markers by the frame (`NvAPI_D3D_SetLatencyMarker`):
//!   the simulation's start there, its end and the render submission's start
//!   at the title's first submission of the frame, the submission's end at
//!   the title's present, and our present call's start and end.
//! - `DILIH_REFLEX=2`: the same with boost: the driver keeps the card's clocks
//!   up while it waits for the CPU.
//! - `DILIH_REFLEX_LIMIT_US=<us>`: the driver's frame limit (33333: 30 a
//!   second); 0 or unset: none.
//!
//! A frame is its present's number (`crate::queue`), as for Streamline's
//! markers. No `nvapi64.dll` (not an NVIDIA card), or NvAPI refusing the
//! sleep mode for our device (another vendor's adapter), leaves everything as
//! it was, with a line in the log.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::core::Interface;

const SIMULATION_START: u32 = 0;
const SIMULATION_END: u32 = 1;
const RENDER_SUBMIT_START: u32 = 2;
const RENDER_SUBMIT_END: u32 = 3;
pub(crate) const PRESENT_START: u32 = 4;
pub(crate) const PRESENT_END: u32 = 5;

/// `nvapi_interface.h`'s ids.
const ID_INITIALIZE: u32 = 0x0150_e828;
const ID_SET_SLEEP_MODE: u32 = 0xac1c_a9e0;
const ID_SLEEP: u32 = 0x852c_d1d2;
const ID_SET_LATENCY_MARKER: u32 = 0xd998_4c05;

/// `NV_SET_SLEEP_MODE_PARAMS_V1`.
#[repr(C)]
struct SleepMode {
    version: u32,
    low_latency: u8,
    boost: u8,
    minimum_interval_us: u32,
    use_markers_to_optimize: u8,
    reserved: [u8; 31],
}

/// `NV_LATENCY_MARKER_PARAMS_V1`.
#[repr(C)]
struct Marker {
    version: u32,
    frame_id: u64,
    marker_type: u32,
    reserved: [u8; 64],
}

/// `MAKE_NVAPI_VERSION`: the structure's size and its version 1.
const fn version<T>() -> u32 {
    size_of::<T>() as u32 | (1 << 16)
}

type Initialize = unsafe extern "C" fn() -> i32;
type SetSleepMode = unsafe extern "C" fn(*mut c_void, *const SleepMode) -> i32;
type Sleep = unsafe extern "C" fn(*mut c_void) -> i32;
type SetLatencyMarker = unsafe extern "C" fn(*mut c_void, *const Marker) -> i32;

struct Api {
    /// The host device (it lives as long as the process).
    device: usize,
    sleep: Sleep,
    marker: SetLatencyMarker,
}

static API: OnceLock<Option<Api>> = OnceLock::new();

/// `DILIH_REFLEX`: 0 off, 1 low latency, 2 low latency with boost.
fn parse_level(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        None | Some("" | "0") => 0,
        Some("1") => 1,
        Some("2") => 2,
        Some(other) => {
            tracing::warn!(value = other, "DILIH_REFLEX: 0, 1 (low latency) or 2 (with boost); Reflex stays off");
            0
        }
    }
}

/// `DILIH_REFLEX_LIMIT_US`: microseconds between frames at least, 0 for no limit.
fn parse_limit_us(value: Option<&str>) -> u32 {
    value.and_then(|v| v.trim().parse::<u32>().ok()).filter(|us| *us <= 1_000_000).unwrap_or(0)
}

pub(crate) fn level() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(|| parse_level(std::env::var("DILIH_REFLEX").ok().as_deref()))
}

pub(crate) fn limit_us() -> u32 {
    static LIMIT: OnceLock<u32> = OnceLock::new();
    *LIMIT.get_or_init(|| parse_limit_us(std::env::var("DILIH_REFLEX_LIMIT_US").ok().as_deref()))
}

/// NvAPI's Reflex for the host device, once it is made; `None` while it is
/// not, and for the run when Reflex is off or not available.
fn api() -> Option<&'static Api> {
    if level() == 0 {
        return None;
    }
    if let Some(api) = API.get() {
        return api.as_ref();
    }
    let host = crate::host::made_host()?;
    API.get_or_init(|| start(host.device.as_raw())).as_ref()
}

fn start(device: *mut c_void) -> Option<Api> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    if crate::streamline::reflex_by_streamline() {
        tracing::info!("DILIH_REFLEX: frame generation's Reflex (Streamline) is on and takes the mode; NvAPI's is not used");
        return None;
    }
    let name: Vec<u16> = "nvapi64.dll".encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated name; System32 only.
    let module = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        tracing::info!("DILIH_REFLEX: no nvapi64.dll (not an NVIDIA card): Reflex stays off");
        return None;
    }
    // SAFETY: a loaded module and a NUL-terminated name.
    let query = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) }?;
    // SAFETY: NvAPI's one export: `void* nvapi_QueryInterface(unsigned int id)`.
    let query: unsafe extern "C" fn(u32) -> *mut c_void = unsafe { std::mem::transmute(query) };
    // SAFETY: a plain query; null for an id this driver does not have.
    let function = |id: u32| Some(unsafe { query(id) }).filter(|f| !f.is_null());
    let (Some(initialize), Some(set_sleep_mode), Some(sleep), Some(marker)) =
        (function(ID_INITIALIZE), function(ID_SET_SLEEP_MODE), function(ID_SLEEP), function(ID_SET_LATENCY_MARKER))
    else {
        tracing::warn!("DILIH_REFLEX: this driver's NvAPI lacks Reflex's functions; Reflex stays off");
        return None;
    };
    // SAFETY: the functions of those ids have these signatures (`nvapi.h`).
    let (initialize, set_sleep_mode, sleep, marker) = unsafe {
        (
            std::mem::transmute::<*mut c_void, Initialize>(initialize),
            std::mem::transmute::<*mut c_void, SetSleepMode>(set_sleep_mode),
            std::mem::transmute::<*mut c_void, Sleep>(sleep),
            std::mem::transmute::<*mut c_void, SetLatencyMarker>(marker),
        )
    };
    // SAFETY: no arguments.
    let code = unsafe { initialize() };
    if code != 0 {
        tracing::warn!(code, "DILIH_REFLEX: NvAPI_Initialize failed (no NVIDIA card?); Reflex stays off");
        return None;
    }
    let mode = sleep_mode(level(), limit_us());
    // SAFETY: our live device and filled parameters.
    let code = unsafe { set_sleep_mode(device, &mode) };
    if code != 0 {
        tracing::warn!(code, "DILIH_REFLEX: NvAPI_D3D_SetSleepMode refused (the device is not on an NVIDIA card?); Reflex stays off");
        return None;
    }
    tracing::info!(boost = mode.boost != 0, limit_us = mode.minimum_interval_us, "Reflex low latency on through NvAPI (DILIH_REFLEX)");
    Some(Api { device: device as usize, sleep, marker })
}

fn sleep_mode(level: u8, limit_us: u32) -> SleepMode {
    SleepMode {
        version: version::<SleepMode>(),
        low_latency: u8::from(level >= 1),
        boost: u8::from(level >= 2),
        minimum_interval_us: limit_us,
        use_markers_to_optimize: 0,
        reserved: [0; 31],
    }
}

/// The frame each marker was last set for.
static MARKED: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Whether `marker` is not yet set for `frame` (it is now taken as set).
fn first_for(marker: u32, frame: u64) -> bool {
    MARKED[marker as usize].swap(frame, Relaxed) != frame
}

/// Sets `marker` for `frame`, once.
pub(crate) fn mark(marker: u32, frame: u64) {
    let Some(api) = api() else { return };
    if !first_for(marker, frame) {
        return;
    }
    let params = Marker { version: version::<Marker>(), frame_id: frame, marker_type: marker, reserved: [0; 64] };
    // SAFETY: our device and filled parameters, used at once.
    unsafe { (api.marker)(api.device as *mut c_void, &params) };
}

/// Microseconds slept and frames, since the last frame-rate line.
static SLEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The title's frame begins (`presented`: the presents so far): the driver's
/// sleep, then the simulation's start of its next present.
pub(crate) fn title_frame_begins(presented: u64) {
    let frame = presented + 1;
    let Some(api) = api() else { return };
    if MARKED[SIMULATION_START as usize].load(Relaxed) == frame {
        return;
    }
    let began = std::time::Instant::now();
    // SAFETY: our device.
    unsafe { (api.sleep)(api.device as *mut c_void) };
    SLEPT[0].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    SLEPT[1].fetch_add(1, Relaxed);
    mark(SIMULATION_START, frame);
}

/// The title submits lists: at the first of its frame the simulation ends and
/// the render submission begins.
pub(crate) fn title_submits(presented: u64) {
    mark(SIMULATION_END, presented + 1);
    mark(RENDER_SUBMIT_START, presented + 1);
}

/// The title presents frame `frame`: its render submission ends.
pub(crate) fn title_presents(frame: u64) {
    mark(RENDER_SUBMIT_END, frame);
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    let [slept, sleeps] = [0, 1].map(|i| SLEPT[i].swap(0, Relaxed));
    if api().is_some() {
        tracing::info!(
            "Reflex (DILIH_REFLEX={}, NvAPI): the driver's sleep {:.2} ms a frame before the title's frame, at {sleeps} frames",
            level(),
            slept as f64 / 1000.0 / frames.max(1.0)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structures_have_nvapi_sizes_and_versions() {
        assert_eq!(size_of::<SleepMode>(), 44);
        assert_eq!(size_of::<Marker>(), 88);
        assert_eq!(std::mem::offset_of!(SleepMode, minimum_interval_us), 8);
        assert_eq!(std::mem::offset_of!(Marker, marker_type), 16);
        assert_eq!(version::<SleepMode>(), 0x1_002c);
        assert_eq!(version::<Marker>(), 0x1_0058);
    }

    #[test]
    fn levels_and_limit_are_read_as_asked() {
        assert_eq!(parse_level(None), 0);
        assert_eq!(parse_level(Some("1")), 1);
        assert_eq!(parse_level(Some(" 2 ")), 2);
        assert_eq!(parse_level(Some("on")), 0);
        assert_eq!(parse_limit_us(Some("33333")), 33333);
        assert_eq!(parse_limit_us(Some("x")), 0);
        assert_eq!(parse_limit_us(Some("2000000")), 0);
        let boost = sleep_mode(2, 25000);
        assert_eq!((boost.low_latency, boost.boost, boost.minimum_interval_us), (1, 1, 25000));
        assert_eq!(sleep_mode(1, 0).boost, 0);
    }

    #[test]
    fn a_marker_is_set_once_a_frame() {
        assert!(first_for(PRESENT_END, 7));
        assert!(!first_for(PRESENT_END, 7));
        assert!(first_for(PRESENT_END, 8));
    }
}
