//! (Diagnostics, `VICTORY_RIP_SAMPLE=1`, off by default) Where the busiest threads spend their
//! time, without a system profiler (which needs an administrator). Every ten seconds a thread of
//! ours picks the three threads of the process that used the most processor time in the last
//! window, then stops each about once a millisecond, reads where it is executing and lets it go
//! on. Per thread, one line gives the share of samples by module (the title's image, this layer,
//! the driver, Windows) and one the functions most often found executing, named from the
//! modules' symbols (dbghelp).
//!
//! Only the executing function is seen (no callers). Nothing is allocated or locked while a
//! thread is stopped (a lock it holds would stop the sampler too).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RIP_SAMPLE").is_some_and(|v| v == "1"))
}

/// Called on the presenting thread once a second: the first call starts the sampler.
pub(crate) fn note_presenting_thread() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if !on() || STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    #[cfg(windows)]
    {
        let _ = std::thread::Builder::new().name("victory-rip-sample".into()).spawn(sample);
    }
}

/// A thread being sampled.
#[cfg(windows)]
struct Target {
    id: u32,
    handle: windows_sys::Win32::Foundation::HANDLE,
    name: String,
    cpu_ms: f64,
    seen: HashMap<u64, u32>,
    /// Of the samples executing outside this executable: the first frame inside it (the
    /// function of ours that waits, allocates or calls the driver), 0 if none was found.
    callers: HashMap<u64, u32>,
}

/// This executable's range in memory: (start, end).
#[cfg(windows)]
fn our_range() -> (u64, u64) {
    let here: fn() -> (u64, u64) = our_range;
    let Some((_, base)) = module_of(here as usize as u64) else { return (0, 0) };
    // SAFETY: the image's own headers: e_lfanew at 0x3C, SizeOfImage at 0x50 of the NT headers.
    let size = unsafe {
        let nt = base + u64::from(std::ptr::read_unaligned((base + 0x3C) as *const u32));
        u64::from(std::ptr::read_unaligned((nt + 0x50) as *const u32))
    };
    (base, base + size)
}

/// From a stopped thread's context: the first return address inside `ours`, unwinding at most
/// 24 frames with the images' unwind data (no allocation, no lock of ours). 0: none found.
#[cfg(windows)]
fn first_ours(ctx: &mut windows_sys::Win32::System::Diagnostics::Debug::CONTEXT, ours: (u64, u64)) -> u64 {
    use windows_sys::Win32::System::Diagnostics::Debug::{RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER};
    for _ in 0..24 {
        let pc = ctx.Rip;
        if pc == 0 {
            return 0;
        }
        let mut base = 0u64;
        // SAFETY: lookups and an unwind over the stopped thread's own stack, which stays put.
        unsafe {
            let entry = RtlLookupFunctionEntry(pc, &mut base, std::ptr::null_mut());
            if entry.is_null() {
                // A leaf function: the return address is on top of the stack.
                ctx.Rip = std::ptr::read_unaligned(ctx.Rsp as *const u64);
                ctx.Rsp += 8;
            } else {
                let mut data = std::ptr::null_mut();
                let mut frame = 0u64;
                RtlVirtualUnwind(UNW_FLAG_NHANDLER, base, pc, entry, ctx, &mut data, &mut frame, std::ptr::null_mut());
            }
        }
        if (ours.0..ours.1).contains(&ctx.Rip) {
            return ctx.Rip;
        }
    }
    0
}

/// Every thread of this process but `me`, with its processor time so far (100 ns units).
#[cfg(windows)]
fn threads_now(me: u32) -> Vec<(u32, u64)> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    let mut out = Vec::new();
    // SAFETY: a snapshot walked with an entry of its size; handles closed.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let pid = GetCurrentProcessId();
        let mut e: THREADENTRY32 = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut more = Thread32First(snap, &mut e) != 0;
        while more {
            if e.th32OwnerProcessID == pid && e.th32ThreadID != me {
                let h = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, e.th32ThreadID);
                if !h.is_null() {
                    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
                    let (mut c, mut x, mut k, mut u) = (z, z, z, z);
                    if GetThreadTimes(h, &mut c, &mut x, &mut k, &mut u) != 0 {
                        let t = |f: FILETIME| u64::from(f.dwLowDateTime) | u64::from(f.dwHighDateTime) << 32;
                        out.push((e.th32ThreadID, t(k) + t(u)));
                    }
                    CloseHandle(h);
                }
            }
            more = Thread32Next(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    out
}

/// A thread's name (its description), if it has one.
#[cfg(windows)]
fn name_of(handle: windows_sys::Win32::Foundation::HANDLE) -> String {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::System::Threading::GetThreadDescription;
    let mut p: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: the description is freed with LocalFree, as documented.
    unsafe {
        if GetThreadDescription(handle, &mut p) < 0 || p.is_null() {
            return String::new();
        }
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
        LocalFree(p.cast());
        s
    }
}

/// The busiest threads, sampled round robin about once a millisecond each; a report per window.
#[cfg(windows)]
fn sample() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext};
    use windows_sys::Win32::System::Threading::{
        GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_LIMITED_INFORMATION,
        THREAD_SUSPEND_RESUME,
    };
    // SAFETY: a plain query.
    let me = unsafe { GetCurrentThreadId() };
    tracing::warn!("VICTORY_RIP_SAMPLE: sampling the six busiest threads, windows of 10 s");
    let ours = our_range();
    let mut before: HashMap<u32, u64> = threads_now(me).into_iter().collect();
    std::thread::sleep(std::time::Duration::from_secs(2));
    let mut window = 2.0f64;
    loop {
        let now = threads_now(me);
        let mut busy: Vec<(u32, f64)> = now
            .iter()
            .map(|&(id, t)| (id, t.saturating_sub(before.get(&id).copied().unwrap_or(t)) as f64 / 1e4 / window))
            .collect();
        busy.sort_by(|a, b| b.1.total_cmp(&a.1));
        before = now.into_iter().collect();
        let mut targets: Vec<Target> = busy
            .iter()
            .take(6)
            .filter_map(|&(id, cpu_ms)| {
                // SAFETY: a thread of this process, opened for these rights.
                let handle =
                    unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION, 0, id) };
                (!handle.is_null()).then(|| Target { id, handle, name: name_of(handle), cpu_ms, seen: HashMap::new(), callers: HashMap::new() })
            })
            .collect();
        let began = std::time::Instant::now();
        while began.elapsed().as_secs() < 10 {
            std::thread::sleep(std::time::Duration::from_millis(1));
            for t in &mut targets {
                // SAFETY: a zeroed context is a valid value of the plain structure.
                let mut ctx: CONTEXT = unsafe { std::mem::zeroed() };
                ctx.ContextFlags = CONTEXT_FULL_AMD64;
                // SAFETY: a thread handle opened for these rights; between the suspend and the
                // resume nothing is allocated or locked (the unwind reads the stopped stack).
                let (rip, caller) = unsafe {
                    if SuspendThread(t.handle) == u32::MAX {
                        (0, 0)
                    } else {
                        let got = GetThreadContext(t.handle, &mut ctx) != 0;
                        let rip = if got { ctx.Rip } else { 0 };
                        let caller = if got && !(ours.0..ours.1).contains(&rip) { first_ours(&mut ctx, ours) } else { 0 };
                        ResumeThread(t.handle);
                        (rip, caller)
                    }
                };
                if rip != 0 {
                    *t.seen.entry(rip).or_default() += 1;
                    if !(ours.0..ours.1).contains(&rip) {
                        *t.callers.entry(caller).or_default() += 1;
                    }
                }
            }
        }
        window = began.elapsed().as_secs_f64();
        for t in targets {
            report(&t);
            // SAFETY: opened above.
            unsafe { CloseHandle(t.handle) };
        }
    }
}

/// The module holding `address`: its file name and base.
#[cfg(windows)]
fn module_of(address: u64) -> Option<(String, u64)> {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut module = std::ptr::null_mut();
    // SAFETY: a lookup by address; no reference is taken.
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut module,
        )
    };
    if ok == 0 || module.is_null() {
        return None;
    }
    let mut name = [0u16; 260];
    // SAFETY: a buffer of its length.
    let n = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) } as usize;
    let path = String::from_utf16_lossy(&name[..n]);
    let file = path.rsplit(['\\', '/']).next().unwrap_or(&path).to_owned();
    Some((file, module as u64))
}

/// The function at `address` from its module's symbols, if dbghelp finds one.
#[cfg(windows)]
fn function_of(address: u64) -> Option<String> {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SYMBOL_INFO, SYMOPT_DEFERRED_LOADS, SYMOPT_UNDNAME, SymFromAddr, SymInitialize, SymSetOptions,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    static INIT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // SAFETY: dbghelp's setup, once, from this thread alone.
    let ready = *INIT.get_or_init(|| unsafe {
        SymSetOptions(SYMOPT_UNDNAME | SYMOPT_DEFERRED_LOADS);
        // Our executable's folder, where its symbols are, first.
        let folder = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_string_lossy().into_owned())).unwrap_or_default();
        let path = std::ffi::CString::new(folder).unwrap_or_default();
        SymInitialize(GetCurrentProcess(), path.as_ptr().cast(), 1) != 0
    });
    if !ready {
        return None;
    }
    const MAX: usize = 512;
    let mut buffer = vec![0u64; (std::mem::size_of::<SYMBOL_INFO>() + MAX).div_ceil(8)];
    let info = buffer.as_mut_ptr().cast::<SYMBOL_INFO>();
    let mut displacement = 0u64;
    // SAFETY: a buffer large enough for the structure and MAX name bytes.
    unsafe {
        (*info).SizeOfStruct = std::mem::size_of::<SYMBOL_INFO>() as u32;
        (*info).MaxNameLen = MAX as u32;
        if SymFromAddr(GetCurrentProcess(), address, &mut displacement, info) == 0 {
            return None;
        }
        let len = ((*info).NameLen as usize).min(MAX);
        let name = std::slice::from_raw_parts((*info).Name.as_ptr().cast::<u8>(), len);
        Some(String::from_utf8_lossy(name).into_owned())
    }
}

#[cfg(windows)]
fn report(t: &Target) {
    let seen = &t.seen;
    let all: u64 = seen.values().map(|&n| u64::from(n)).sum();
    if all == 0 {
        return;
    }
    let mut modules: HashMap<String, u64> = HashMap::new();
    let mut functions: HashMap<String, u64> = HashMap::new();
    // Modules found so far, looked up once per 64 KiB.
    let mut by_page: HashMap<u64, Option<(String, u64)>> = HashMap::new();
    for (&rip, &n) in seen {
        let module = by_page.entry(rip >> 16).or_insert_with(|| module_of(rip)).clone();
        let file = module.as_ref().map_or_else(|| "(no module: generated code)".to_owned(), |m| m.0.clone());
        *modules.entry(file.clone()).or_default() += u64::from(n);
        let name = if file.starts_with("victory-image") {
            // By 256-byte stretch: a few stretches holding most samples are a loop (a wait that
            // spins, if they hold most of the thread's time).
            format!("title+{:#x}", (rip - module.as_ref().map_or(0, |m| m.1)) & !0xff)
        } else {
            function_of(rip)
                .map_or_else(|| format!("{file}+{:#x}", rip - module.as_ref().map_or(0, |m| m.1)), |f| format!("{file}!{f}"))
        };
        *functions.entry(name).or_default() += u64::from(n);
    }
    let share = |n: u64| 100.0 * n as f64 / all as f64;
    let mut m: Vec<_> = modules.into_iter().collect();
    m.sort_by_key(|e| std::cmp::Reverse(e.1));
    let mut f: Vec<_> = functions.into_iter().collect();
    f.sort_by_key(|e| std::cmp::Reverse(e.1));
    tracing::warn!(
        "VICTORY_RIP_SAMPLE: thread {} '{}' ({:.0} ms of processor time a second), {all} samples; by module: {}",
        t.id,
        t.name,
        t.cpu_ms,
        m.iter().take(10).map(|(k, v)| format!("{k} {:.1}%", share(*v))).collect::<Vec<_>>().join(", ")
    );
    let mut c: Vec<(String, u64)> = {
        let mut by: HashMap<String, u64> = HashMap::new();
        for (&pc, &n) in &t.callers {
            let name = if pc == 0 { "(no frame of ours)".to_owned() } else { function_of(pc).unwrap_or_else(|| format!("victory.exe@{pc:#x}")) };
            *by.entry(name).or_default() += u64::from(n);
        }
        by.into_iter().collect()
    };
    c.sort_by_key(|e| std::cmp::Reverse(e.1));
    tracing::warn!(
        "VICTORY_RIP_SAMPLE: thread {}: outside this executable, by the function of ours below: {}",
        t.id,
        c.iter().take(20).map(|(k, v)| format!("{:.1}% {k}", share(*v))).collect::<Vec<_>>().join(" | ")
    );
    tracing::warn!(
        "VICTORY_RIP_SAMPLE: thread {}: functions executing: {}",
        t.id,
        f.iter().take(30).map(|(k, v)| format!("{:.1}% {k}", share(*v))).collect::<Vec<_>>().join(" | ")
    );
}
