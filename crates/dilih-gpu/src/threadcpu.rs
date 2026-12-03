//! (`DILIH_THREAD_CPU`, on unless `0`) Processor time by thread, every 5 s:
//! which threads the frame's milliseconds go to.
//!
//! A thread of ours reads every thread's processor time (user + kernel) with
//! `GetThreadTimes` every five seconds and logs one line: per frame, the
//! groups (the title's presenting thread, its frame-wait thread, its other
//! threads; ours: the thread that prepares submissions, the list translators,
//! the relay and landing helpers, storage, the heap mirror, the rest) and the
//! busiest threads by name, each with its share of the wall clock (a thread
//! near 100 % sets the pace). The title's threads have no names; the ones that
//! wait for frames and present are known from those calls ([`note_frame_thread`],
//! [`note_title_presenting`]).
//!
//! The groups also feed the frame log's "CPU per frame by thread group"
//! (`crate::framelog`, which read 0 without them): title recording takes our
//! list translators (they do the title's list calls), title other every
//! thread of the title, submit the thread that prepares submissions,
//! relay/copy-back the relay and landing helpers, storage the storage and
//! mapping threads, other the rest of ours.
//!
//! With `DILIH_TITLE_WAITS` (`crate::titlewait`, on unless `0`) a second line,
//! "title threads", splits each title thread's wall clock: its work (processor
//! time), its waits on us (present, fences, the frame clock), its own waits
//! (locks, waits, sleeps, yields) and the rest; and gives the floor: the
//! busiest title thread's work a frame.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_THREAD_CPU"))
}

/// The title's thread that waits for frames, and the one that presents (0: not known yet).
static FRAME_THREAD: AtomicU32 = AtomicU32::new(0);
static PRESENTING_THREAD: AtomicU32 = AtomicU32::new(0);

fn this_thread() -> u32 {
    // SAFETY: a plain query.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

fn start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if !on() || STARTED.swap(true, Relaxed) {
        return;
    }
    if let Err(e) = std::thread::Builder::new().name("dilih-thread-cpu".into()).spawn(sample) {
        tracing::warn!("DILIH_THREAD_CPU: the sampling thread could not start: {e}");
    }
}

/// On the title's thread at its frame wait (once a frame).
pub(crate) fn note_frame_thread() {
    FRAME_THREAD.store(this_thread(), Relaxed);
    start();
}

/// From the frame-rate line (about once a second). That line is made by whichever thread hands the
/// present to the swap chain, with the submissions sent by a thread of ours (`queue::behind`) that
/// thread: not the title's, which [`note_title_presenting`] knows.
pub(crate) fn note_presenting_thread() {
    // (`DILIH_CPU_SAMPLE`, a sampler of its own, begins here too.)
    crate::cpusample::note_presenting_thread();
    start();
}

/// On the title's thread in its Present call (once a frame).
pub(crate) fn note_title_presenting() {
    PRESENTING_THREAD.store(this_thread(), Relaxed);
    start();
}

/// A thread's group.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Group {
    TitlePresenting,
    TitleFrame,
    Title,
    Submit,
    Lists,
    Relay,
    Storage,
    Mirror,
    Ours,
}

const GROUPS: [(Group, &str); 9] = [
    (Group::TitlePresenting, "title presenting"),
    (Group::TitleFrame, "title frame-wait"),
    (Group::Title, "title other"),
    (Group::Submit, "preparing submissions (dilih-submit)"),
    (Group::Lists, "list translation (dilih-list)"),
    (Group::Relay, "relay and landing"),
    (Group::Storage, "storage and mapping"),
    (Group::Mirror, "heap mirror"),
    (Group::Ours, "other of ours"),
];

fn group_of(name: &str, id: u32, presenting: u32, frame: u32) -> Group {
    if name.is_empty() || name == "title-main" {
        return if id == presenting {
            Group::TitlePresenting
        } else if id == frame {
            Group::TitleFrame
        } else {
            Group::Title
        };
    }
    if name == "dilih-submit" {
        Group::Submit
    } else if name.starts_with("dilih-list-") {
        Group::Lists
    } else if name == "dilih-relay" || name.starts_with("dilih-land") || name == "dilih-late-wait" || name == "texture read-backs" {
        Group::Relay
    } else if name.starts_with("dstorage ") || name.starts_with("mapping ") || name.starts_with("prefetch ") {
        Group::Storage
    } else if name == "dilih-heap-mirror" {
        Group::Mirror
    } else {
        Group::Ours
    }
}

/// The name of the group a thread is counted in (`crate::cpusample` uses the same groups).
pub(crate) fn group_label(name: &str, id: u32) -> &'static str {
    let group = group_of(name, id, PRESENTING_THREAD.load(Relaxed), FRAME_THREAD.load(Relaxed));
    GROUPS.iter().find(|(g, _)| *g == group).map_or("other of ours", |g| g.1)
}

/// One thread's processor time over the window, in microseconds.
struct Used {
    id: u32,
    name: String,
    us: u64,
    group: Group,
}

/// The line for `used` over `seconds` and `frames` (and the groups' microseconds, in [`GROUPS`] order).
fn text(used: &mut [Used], seconds: f64, frames: u64) -> (String, [u64; 9]) {
    let per_frame = |us: u64| us as f64 / 1e3 / frames.max(1) as f64;
    let share = |us: u64| us as f64 / 1e4 / seconds.max(1e-3);
    let mut sums = [0u64; 9];
    let mut counts = [0usize; 9];
    for u in used.iter() {
        let at = GROUPS.iter().position(|(g, _)| *g == u.group).unwrap_or(8);
        sums[at] += u.us;
        counts[at] += 1;
    }
    let groups: Vec<String> = GROUPS
        .iter()
        .enumerate()
        .filter(|&(i, _)| counts[i] > 0)
        .map(|(i, (_, label))| format!("{label} {:.1} ({} threads)", per_frame(sums[i]), counts[i]))
        .collect();
    used.sort_by_key(|u| std::cmp::Reverse(u.us));
    let busiest: Vec<String> = used
        .iter()
        .take(14)
        .map(|u| {
            let who = match u.group {
                Group::TitlePresenting => format!("title {} [presents]", u.id),
                Group::TitleFrame => format!("title {} [frame waits]", u.id),
                Group::Title => format!("title {}", u.id),
                _ => format!("'{}'", u.name),
            };
            format!("{who} {:.1} ({:.0} %)", per_frame(u.us), share(u.us))
        })
        .collect();
    // (The rest of ours has no name in the groups: its busiest.)
    let ours: Vec<String> =
        used.iter().filter(|u| u.group == Group::Ours).take(8).map(|u| format!("'{}' {:.1}", u.name, per_frame(u.us))).collect();
    let total: u64 = sums.iter().sum();
    let ms = seconds * 1e3 / frames.max(1) as f64;
    (
        format!(
            "CPU per frame by thread (DILIH_THREAD_CPU; {frames} frames in {seconds:.1} s, {ms:.1} ms a frame; ms of user+kernel \
             time a frame, and of the wall clock): all {:.1}; {}; busiest: {}; other of ours: {}",
            per_frame(total),
            groups.join(", "),
            busiest.join(", "),
            ours.join(", ")
        ),
        sums,
    )
}

fn sample() {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
    use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    // SAFETY: a plain query.
    let pid = unsafe { GetCurrentProcessId() };
    // Per thread: the name (read once) and the processor time at the last look (100 ns).
    let mut known: HashMap<u32, (String, u64)> = HashMap::new();
    // (`DILIH_TITLE_WAITS`) Every counted thread's waits at the last look.
    let mut waits_before: HashMap<u32, crate::titlewait::Totals> = HashMap::new();
    let mut last_frame = crate::frame::current();
    let mut last_at = std::time::Instant::now();
    let mut first = true;
    loop {
        let mut seen: Vec<(u32, String, u64)> = Vec::new();
        // SAFETY: a snapshot walked with an entry of its size; every handle is closed.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snap != INVALID_HANDLE_VALUE {
                let mut e: THREADENTRY32 = std::mem::zeroed();
                e.dwSize = size_of::<THREADENTRY32>() as u32;
                let mut more = Thread32First(snap, &mut e) != 0;
                while more {
                    if e.th32OwnerProcessID == pid {
                        let h = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, e.th32ThreadID);
                        if !h.is_null() {
                            let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
                            let (mut c, mut x, mut k, mut u) = (z, z, z, z);
                            if GetThreadTimes(h, &mut c, &mut x, &mut k, &mut u) != 0 {
                                let t = |f: FILETIME| u64::from(f.dwLowDateTime) | u64::from(f.dwHighDateTime) << 32;
                                let name = match known.get(&e.th32ThreadID) {
                                    Some((name, _)) => name.clone(),
                                    None => name_of(h),
                                };
                                seen.push((e.th32ThreadID, name, t(k) + t(u)));
                            }
                            CloseHandle(h);
                        }
                    }
                    more = Thread32Next(snap, &mut e) != 0;
                }
                CloseHandle(snap);
            }
        }
        let now_frame = crate::frame::current();
        let seconds = last_at.elapsed().as_secs_f64();
        let frames = now_frame.saturating_sub(last_frame);
        let (presenting, frame) = (PRESENTING_THREAD.load(Relaxed), FRAME_THREAD.load(Relaxed));
        let mut used = Vec::with_capacity(seen.len());
        let mut next = HashMap::with_capacity(seen.len());
        for (id, name, total) in seen {
            // A thread new since the last look counts from its start.
            let before = known.get(&id).map_or(0, |&(_, t)| t);
            let us = total.saturating_sub(before) / 10;
            if us > 0 {
                used.push(Used { id, group: group_of(&name, id, presenting, frame), name: name.clone(), us });
            }
            next.insert(id, (name, total));
        }
        known = next;
        if !first && frames > 0 {
            let (line, sums) = text(&mut used, seconds, frames);
            tracing::info!("{line}");
            // (The stats panel's figures, F3: the title's groups, then ours.)
            let per_frame = |us: u64| us as f64 / 1e3 / frames as f64;
            crate::menu::panel::note_cpu(per_frame(sums[..3].iter().sum()), per_frame(sums[3..].iter().sum()));
            use crate::framelog::T;
            for (t, us) in [
                (T::CpuRecordUs, sums[4]),
                (T::CpuTitleUs, sums[0] + sums[1] + sums[2]),
                (T::CpuSubmitUs, sums[3]),
                (T::CpuRelayUs, sums[5]),
                (T::CpuStorageUs, sums[6]),
                (T::CpuOursUs, sums[7] + sums[8]),
            ] {
                crate::framelog::add(t, us);
            }
        }
        if crate::titlewait::on() {
            let waits_now = crate::titlewait::totals();
            if !first && frames > 0 {
                let mut title: Vec<crate::titlewait::Thread> = used
                    .iter()
                    .filter_map(|u| {
                        let role = match u.group {
                            Group::TitlePresenting => crate::titlewait::Role::Presents,
                            Group::TitleFrame => crate::titlewait::Role::FrameWaits,
                            Group::Title => crate::titlewait::Role::Other,
                            _ => return None,
                        };
                        let now = waits_now.get(&u.id).copied().unwrap_or_default();
                        let waits = now.since(&waits_before.get(&u.id).copied().unwrap_or_default());
                        Some(crate::titlewait::Thread { id: u.id, role, cpu_us: u.us, waits })
                    })
                    .collect();
                tracing::info!("{}", crate::titlewait::line(&mut title, seconds, frames));
            }
            waits_before = waits_now;
        }
        first = false;
        (last_frame, last_at) = (now_frame, std::time::Instant::now());
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
}

/// A thread's name (its description), empty if it has none.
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
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
        LocalFree(p.cast());
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_fall_into_their_groups() {
        assert_eq!(group_of("", 7, 7, 9), Group::TitlePresenting);
        assert_eq!(group_of("", 9, 7, 9), Group::TitleFrame);
        assert_eq!(group_of("", 3, 7, 9), Group::Title);
        assert_eq!(group_of("dilih-submit", 1, 7, 9), Group::Submit);
        assert_eq!(group_of("dilih-list-2", 1, 7, 9), Group::Lists);
        assert_eq!(group_of("dilih-relay", 1, 7, 9), Group::Relay);
        assert_eq!(group_of("dilih-land-1", 1, 7, 9), Group::Relay);
        assert_eq!(group_of("dstorage 0", 1, 7, 9), Group::Storage);
        assert_eq!(group_of("dilih-heap-mirror", 1, 7, 9), Group::Mirror);
        assert_eq!(group_of("dilih-pipelines-3", 1, 7, 9), Group::Ours);
    }

    #[test]
    fn the_line_gives_groups_and_the_busiest_per_frame() {
        let mut used = vec![
            Used { id: 5, name: String::new(), us: 1_000_000, group: Group::TitlePresenting },
            Used { id: 6, name: "dilih-submit".into(), us: 4_000_000, group: Group::Submit },
            Used { id: 8, name: "dilih-list-0".into(), us: 2_000_000, group: Group::Lists },
            Used { id: 9, name: "dilih-list-1".into(), us: 2_000_000, group: Group::Lists },
        ];
        // 100 frames in 5 s: 50 ms a frame.
        let (line, sums) = text(&mut used, 5.0, 100);
        assert!(line.contains("100 frames in 5.0 s, 50.0 ms a frame"), "{line}");
        assert!(line.contains("all 90.0;"), "{line}");
        assert!(line.contains("preparing submissions (dilih-submit) 40.0 (1 threads)"), "{line}");
        assert!(line.contains("list translation (dilih-list) 40.0 (2 threads)"), "{line}");
        assert!(line.contains("busiest: 'dilih-submit' 40.0 (80 %), "), "{line}");
        assert!(line.contains("title 5 [presents] 10.0 (20 %)"), "{line}");
        assert_eq!(sums[3], 4_000_000);
        assert_eq!(sums[4], 4_000_000);
    }

    #[test]
    fn this_threads_name_reads_back() {
        let name = std::thread::Builder::new()
            .name("dilih-thread-cpu-test".into())
            .spawn(|| {
                // SAFETY: a pseudo handle of this thread.
                name_of(unsafe { windows_sys::Win32::System::Threading::GetCurrentThread() })
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(name, "dilih-thread-cpu-test");
    }
}
