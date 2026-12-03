//! Processor time by thread, for the frame CSV ([`super::csv`]): the
//! process's threads (a system snapshot), each one's name (its description:
//! Rust's thread names are set there) and `GetThreadTimes`, once a second on
//! the CSV's own thread. Threads are put in groups by name; the title's
//! threads are unnamed, but for its first (`title-main`) and the one that
//! presents (noted at each present).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetThreadDescription, GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};

/// The groups, in the CSV's column order.
pub const GROUPS: [&str; 9] = ["title_main", "title_render", "title_other", "submit", "relay", "list", "compile", "storage", "ours"];

/// The thread that presented last.
static PRESENTER: AtomicU32 = AtomicU32::new(0);

/// The title presented on this thread.
#[inline]
pub(super) fn presenter() {
    // SAFETY: a plain query.
    PRESENTER.store(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }, Relaxed);
}

/// The group (index in [`GROUPS`]) of a thread named `name`; `presents`:
/// it is the one that presents.
pub fn group(name: &str, presents: bool) -> usize {
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| name.starts_with(p));
    if presents {
        1
    } else if name == "title-main" {
        0
    } else if name.is_empty() || name == "main" || starts(&["title thread ", "title render "]) {
        2
    } else if starts(&["dilih-submit"]) {
        3
    } else if starts(&["dilih-relay", "dilih-late-wait", "dilih-send", "land"]) {
        4
    } else if starts(&["dilih-list-"]) {
        5
    } else if starts(&["dilih-pipelines", "dilih-nis-compile", "dilih-compile", "dilih-library"]) {
        6
    } else if starts(&["dstorage", "prefetch", "mapping", "dilih-map", "streaming"]) {
        7
    } else {
        8
    }
}

/// A thread's processor time over a second.
#[derive(Clone, Debug, PartialEq)]
pub struct Thread {
    pub id: u32,
    pub name: String,
    pub group: usize,
    pub ms: f64,
}

/// What a sample found: each group's ms, each thread's.
pub struct Sample {
    pub groups: [f64; GROUPS.len()],
    pub threads: Vec<Thread>,
}

/// The threads file's header.
pub const HEADER: &str = "t_s,thread_id,name,group,cpu_ms";

/// The threads file's lines for a sample taken at `at_s`.
pub fn lines(at_s: f64, threads: &[Thread]) -> Vec<String> {
    threads
        .iter()
        .map(|t| format!("{at_s:.3},{},{},{},{:.3}", t.id, super::csv::field(&t.name), GROUPS[t.group], t.ms))
        .collect()
}

struct Known {
    handle: HANDLE,
    name: String,
    /// Processor time when last read (100 ns units).
    last: u64,
}

/// Keeps the threads' handles and last times between samples.
pub(super) struct Sampler {
    known: HashMap<u32, Known>,
}

fn ticks(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

/// A thread's user and kernel time (100 ns units).
fn cpu(handle: HANDLE) -> Option<u64> {
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: an open thread handle and four out pointers.
    let ok = unsafe { GetThreadTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) } != 0;
    ok.then(|| ticks(user) + ticks(kernel))
}

/// A thread's description.
pub(crate) fn name(handle: HANDLE) -> String {
    let mut text: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: an open handle; the text is freed below.
    if unsafe { GetThreadDescription(handle, &mut text) } < 0 || text.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated wide string the call allocated with LocalAlloc.
    unsafe {
        let mut n = 0;
        while *text.add(n) != 0 {
            n += 1;
        }
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
        LocalFree(text.cast());
        name
    }
}

/// The process's thread ids now.
pub(crate) fn thread_ids() -> Vec<u32> {
    // SAFETY: a plain snapshot, closed below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    // SAFETY: a plain query.
    let pid = unsafe { GetCurrentProcessId() };
    let mut ids = Vec::new();
    // SAFETY: plain data, sized as the calls ask.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    // SAFETY: the snapshot and a sized entry.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            ids.push(entry.th32ThreadID);
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    // SAFETY: our snapshot.
    unsafe { CloseHandle(snapshot) };
    ids
}

impl Sampler {
    pub(super) fn new() -> Sampler {
        let mut s = Sampler { known: HashMap::new() };
        // The first reading is the base of the next.
        s.sample();
        s
    }

    /// Each thread's processor time since the last sample.
    pub(super) fn sample(&mut self) -> Sample {
        let ids = thread_ids();
        let presenter = PRESENTER.load(Relaxed);
        let mut sample = Sample { groups: [0.0; GROUPS.len()], threads: Vec::with_capacity(ids.len()) };
        let mut seen = std::collections::HashSet::with_capacity(ids.len());
        for id in ids {
            seen.insert(id);
            let known = match self.known.entry(id) {
                std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
                std::collections::hash_map::Entry::Vacant(v) => {
                    // SAFETY: a plain open of a thread of ours, closed when it is gone.
                    let handle = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id) };
                    if handle.is_null() {
                        continue;
                    }
                    v.insert(Known { handle, name: String::new(), last: 0 })
                }
            };
            if known.name.is_empty() {
                // (Named by the thread itself once it runs, or never.)
                known.name = name(known.handle);
            }
            let Some(now) = cpu(known.handle) else { continue };
            let ms = now.saturating_sub(known.last) as f64 / 1e4;
            known.last = now;
            let group = group(&known.name, id == presenter);
            sample.groups[group] += ms;
            sample.threads.push(Thread { id, name: known.name.clone(), group, ms });
        }
        self.known.retain(|id, k| {
            let keep = seen.contains(id);
            if !keep {
                // SAFETY: our handle of a thread that is gone.
                unsafe { CloseHandle(k.handle) };
            }
            keep
        });
        sample
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_go_in_groups_by_name() {
        let g = |name: &str| GROUPS[group(name, false)];
        assert_eq!(g("title-main"), "title_main");
        assert_eq!(g(""), "title_other");
        assert_eq!(g("title thread 1234"), "title_other");
        assert_eq!(g("dilih-submit"), "submit");
        assert_eq!(g("dilih-relay"), "relay");
        assert_eq!(g("land-3"), "relay");
        assert_eq!(g("dilih-list-5"), "list");
        assert_eq!(g("dilih-pipelines-12"), "compile");
        assert_eq!(g("mapping 2"), "storage");
        assert_eq!(g("dilih-heap-mirror"), "ours");
        assert_eq!(GROUPS[group("title-main", true)], "title_render");
    }

    #[test]
    fn this_thread_is_found_with_its_name_and_time() {
        std::thread::Builder::new()
            .name("dilih-list-test".into())
            .spawn(|| {
                // SAFETY: a plain query.
                let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
                let mut s = Sampler::new();
                let began = std::time::Instant::now();
                let mut x = 0u64;
                while began.elapsed() < std::time::Duration::from_millis(50) {
                    x = x.wrapping_mul(31).wrapping_add(7);
                }
                std::hint::black_box(x);
                let sample = s.sample();
                let t = sample.threads.iter().find(|t| t.id == me).expect("this thread is in the sample");
                assert_eq!(t.name, "dilih-list-test");
                assert_eq!(GROUPS[t.group], "list");
                assert!(t.ms > 0.0);
                let lines = lines(1.5, &sample.threads);
                assert!(lines.iter().any(|l| l.starts_with(&format!("1.500,{me},dilih-list-test,list,"))));
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
