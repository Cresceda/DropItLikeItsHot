//! (`DILIH_IMPORT_COUNT=1`, off unless asked for) How often the title calls
//! each function it imports, ours and the host's: a line every 5 s with the
//! busiest by calls a frame, to find the console calls worth making cheaper.
//!
//! Each import that is code (in an executable page) is bound to a thunk of
//! its own that counts and jumps on: `mov r11, counter; lock inc qword
//! [r11]; mov r11, function; jmp r11`. No register the call passes is
//! touched (r11 is scratch in the x64 convention), the stack is as the
//! caller left it, and the function returns straight to the caller. The
//! stack probes (`__chkstk` and kin, which take rax) and data imports are
//! left alone. The counters of the busiest functions are shared by every
//! thread that calls them: a measuring switch, not one to leave on.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// `DILIH_IMPORT_COUNT=1`.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("DILIH_IMPORT_COUNT").is_ok_and(|v| v.trim() == "1"))
}

/// Imports counted at most (the title has some five hundred).
const MOST: usize = 4096;
const THUNK: usize = 32;

static COUNTS: [AtomicU64; MOST] = [const { AtomicU64::new(0) }; MOST];

struct Thunks {
    /// Executable memory for [`MOST`] thunks, and how many are made.
    at: usize,
    made: usize,
    /// (function, its thunk), so that an import bound twice shares one.
    by_function: HashMap<usize, usize>,
}

static THUNKS: Mutex<Option<Thunks>> = Mutex::new(None);
static NAMES: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

/// The bytes of a thunk that adds one at `counter` and jumps to `target`.
fn thunk_bytes(counter: u64, target: u64) -> [u8; THUNK] {
    let mut b = [0xccu8; THUNK];
    // mov r11, imm64
    b[0] = 0x49;
    b[1] = 0xbb;
    b[2..10].copy_from_slice(&counter.to_le_bytes());
    // lock inc qword [r11]
    b[10..14].copy_from_slice(&[0xf0, 0x49, 0xff, 0x03]);
    // mov r11, imm64
    b[14] = 0x49;
    b[15] = 0xbb;
    b[16..24].copy_from_slice(&target.to_le_bytes());
    // jmp r11
    b[24..27].copy_from_slice(&[0x41, 0xff, 0xe3]);
    b
}

/// Imports that take something in a register a thunk would change, or that must not be wrapped.
fn left_alone(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("chkstk") || lower.contains("alloca_probe")
}

/// Whether `address` lies in executable memory (data imports do not).
fn code(address: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY,
        VirtualQuery,
    };
    // SAFETY: a query into a local of its size.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let got = unsafe { VirtualQuery(address as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
    got != 0
        && info.State == MEM_COMMIT
        && info.Protect & (PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0
}

/// What the title's import `name` (resolved to `address`) is bound to: a counting thunk with the
/// switch on, else `address`.
pub(crate) fn import(name: &str, address: usize) -> usize {
    if !on() || address == 0 || left_alone(name) || !code(address) {
        return address;
    }
    let mut thunks = THUNKS.lock().unwrap_or_else(|e| e.into_inner());
    if thunks.is_none() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
        // SAFETY: a fresh allocation of our own.
        let at = unsafe { VirtualAlloc(std::ptr::null(), MOST * THUNK, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as usize;
        if at == 0 {
            tracing::warn!("DILIH_IMPORT_COUNT: no memory for the thunks; nothing counted");
            return address;
        }
        *thunks = Some(Thunks { at, made: 0, by_function: HashMap::new() });
        start();
    }
    let t = thunks.as_mut().expect("made above");
    if let Some(&thunk) = t.by_function.get(&address) {
        return thunk;
    }
    if t.made == MOST {
        return address;
    }
    let i = t.made;
    let thunk = t.at + i * THUNK;
    let bytes = thunk_bytes((&raw const COUNTS[i]) as u64, address as u64);
    // SAFETY: the thunk's own 32 bytes of our executable allocation, not yet handed out.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), thunk as *mut u8, THUNK) };
    t.made += 1;
    t.by_function.insert(address, thunk);
    NAMES.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap_or_else(|e| e.into_inner()).push(name.to_string());
    MADE.store(t.made, Relaxed);
    thunk
}

static MADE: AtomicUsize = AtomicUsize::new(0);

fn start() {
    let _ = std::thread::Builder::new().name("dilih-import-count".into()).spawn(|| {
        let mut before = vec![0u64; MOST];
        let mut frame = dilih_gpu::frame::current();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(5));
            let now_frame = dilih_gpu::frame::current();
            let frames = now_frame.saturating_sub(frame);
            frame = now_frame;
            let made = MADE.load(Relaxed);
            let names = NAMES.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap_or_else(|e| e.into_inner()).clone();
            let mut calls: Vec<(String, u64)> = Vec::new();
            for (i, name) in names.iter().enumerate().take(made) {
                let now = COUNTS[i].load(Relaxed);
                calls.push((name.clone(), now.saturating_sub(before[i])));
                before[i] = now;
            }
            if frames > 0 {
                tracing::info!("{}", text(calls, frames, 25));
            }
        }
    });
}

/// The line for `calls` (name, calls in the window) over `frames`: the `top` busiest, and all.
fn text(mut calls: Vec<(String, u64)>, frames: u64, top: usize) -> String {
    // One name bound to two functions (two DLLs) adds up.
    let mut by_name: HashMap<String, u64> = HashMap::new();
    for (name, n) in calls.drain(..) {
        *by_name.entry(name).or_default() += n;
    }
    let mut calls: Vec<(String, u64)> = by_name.into_iter().collect();
    calls.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let all: u64 = calls.iter().map(|c| c.1).sum();
    let per = |n: u64| n as f64 / frames.max(1) as f64;
    let busiest: Vec<String> = calls.iter().take(top).filter(|c| c.1 > 0).map(|c| format!("{} {:.0}", c.0, per(c.1))).collect();
    format!(
        "title imports by calls a frame (DILIH_IMPORT_COUNT; {frames} frames, {} functions): all {:.0}; busiest: {}",
        calls.len(),
        per(all),
        busiest.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_thunk_is_what_it_says() {
        let b = thunk_bytes(0x1122_3344_5566_7788, 0x99aa_bbcc_ddee_ff00);
        assert_eq!(&b[0..2], &[0x49, 0xbb]);
        assert_eq!(&b[2..10], &0x1122_3344_5566_7788u64.to_le_bytes());
        assert_eq!(&b[10..14], &[0xf0, 0x49, 0xff, 0x03]);
        assert_eq!(&b[14..16], &[0x49, 0xbb]);
        assert_eq!(&b[16..24], &0x99aa_bbcc_ddee_ff00u64.to_le_bytes());
        assert_eq!(&b[24..27], &[0x41, 0xff, 0xe3]);
        assert!(b[27..].iter().all(|&x| x == 0xcc));
    }

    #[test]
    fn a_thunk_counts_and_passes_the_call_on() {
        extern "system" fn add(a: u64, b: u64, c: u64, d: u64, e: u64) -> u64 {
            a + 10 * b + 100 * c + 1000 * d + 10000 * e
        }
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        let counter = AtomicU64::new(0);
        // SAFETY: our own page, written, called through the thunk with add's signature, freed.
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
            assert!(!page.is_null());
            let bytes = thunk_bytes((&raw const counter) as u64, add as *const () as u64);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), page.cast::<u8>(), THUNK);
            let f = std::mem::transmute::<*mut core::ffi::c_void, extern "system" fn(u64, u64, u64, u64, u64) -> u64>(page);
            assert_eq!(f(1, 2, 3, 4, 5), 54321);
            assert_eq!(f(0, 0, 0, 0, 1), 10000);
            VirtualFree(page, 0, MEM_RELEASE);
        }
        assert_eq!(counter.load(Relaxed), 2);
        assert!(code(add as *const () as usize));
        assert!(!code((&raw const counter) as usize));
    }

    #[test]
    fn probes_are_left_alone() {
        assert!(left_alone("__chkstk"));
        assert!(left_alone("_alloca_probe_16"));
        assert!(!left_alone("QueryPerformanceCounter"));
    }

    #[test]
    fn the_line_puts_the_busiest_first_per_frame() {
        let calls = vec![
            ("Sleep".to_string(), 100),
            ("QueryPerformanceCounter".to_string(), 5_000),
            ("XMemAlloc".to_string(), 1_000),
            ("XMemAlloc".to_string(), 1_000),
            ("Unused".to_string(), 0),
        ];
        let line = text(calls, 100, 2);
        assert!(line.contains("100 frames, 4 functions): all 71;"), "{line}");
        assert!(line.ends_with("busiest: QueryPerformanceCounter 50, XMemAlloc 20"), "{line}");
    }
}
