//! (`DILIH_ALIAS_POOL_RESERVE`, off by default) The title's alias pool, its
//! physical pages never committed.
//!
//! Ported from larp (a VIctory fork), crates/larp-hle/src/modules/xmem.rs:376-430,
//! :660-662 and apps/larp/src/hooks.rs:150-207, GPL-3.0-or-later.
//!
//! The alias pool is the title's allocation of physical pages for render
//! targets and buffers aliased by render step (0x2C60 pages, 710 MiB, on
//! Series X; `dilih-hle` xmem knows it by its count). Their contents live in
//! the card's copies; nothing should read or write them in title memory.
//! - `=count`: the pool is committed as before, and every view of it is
//!   mapped with `PAGE_GUARD`: the first access to each 4 KiB page of a view,
//!   by anyone, is counted and said ([`fault`]), then runs on. Where the
//!   watch guards a block of it, its own protection takes the guard's place
//!   (`crate::watch::ours_to_guard`; refused, such blocks were never guarded
//!   and their copies were sent whole at every submission: run AO297), so
//!   what is counted is the touches before the watch's first guard of a block:
//!   our copies' first reads among them. Run this first.
//! - `=1`: the pool's sections are reserved and its views never committed
//!   (`Section::commit_shown`); an access there all the same commits its 4 KiB
//!   page, with a warning that counts them ([`fault`]), and a kernel write
//!   commits its pages first ([`commit_range`]).
//!
//! Writes through our own view of a section (DirectStorage, `write_physical`)
//! commit what they write in both modes, counted ([`written`]).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// What the switch asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    /// Pages committed, views guarded: touches counted.
    Count,
    /// Pages reserved, committed when touched.
    Reserve,
}

fn mode_of(v: Option<&str>) -> Mode {
    match v.map(str::trim) {
        Some("count") => Mode::Count,
        Some("1") => Mode::Reserve,
        _ => Mode::Off,
    }
}

/// [`mode`], once asked (a fault handler reads it without asking).
static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();

/// Whether `=count` guards the pool's views now (read without asking: the watch asks it at every guard).
pub fn counting() -> bool {
    MODE.get() == Some(&Mode::Count)
}

/// `DILIH_ALIAS_POOL_RESERVE`: `count`, `1`, or off.
pub fn mode() -> Mode {
    *MODE.get_or_init(|| {
        let m = mode_of(std::env::var("DILIH_ALIAS_POOL_RESERVE").ok().as_deref());
        if m != Mode::Off {
            install();
        }
        m
    })
}

/// Pages touched (count: first touches of a page of a view; reserve: pages
/// committed by a touch), of them by the title's code, by kernel writes, and
/// 64 KiB pages written through our own views of the pool's sections.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const TOUCHED: usize = 0;
const BY_TITLE: usize = 1;
const BY_KERNEL: usize = 2;
const WRITTEN: usize = 3;

/// Whether an allocation of `pages` 64 KiB pages is the alias pool: its
/// Series X count, or Series S's (our 1440p patch gives Series S the X one).
pub fn is_pool(pages: usize) -> bool {
    matches!(pages, 0x2C60 | 0x1290)
}

/// The pool's sections were made: said once.
pub fn made(pages: usize, sections: usize) {
    tracing::info!(
        pages,
        mb = (pages * (64 << 10)) >> 20,
        sections,
        mode = ?mode(),
        "alias pool (DILIH_ALIAS_POOL_RESERVE): {}",
        if mode() == Mode::Reserve {
            "reserved, its views never committed; a touch commits its page"
        } else {
            "committed as before, its views guarded: first touches counted"
        }
    );
}

/// `n` 64 KiB pages of the pool written through a view of ours.
pub fn written(n: usize) {
    COUNTS[WRITTEN].fetch_add(n as u64, Relaxed);
}

/// (`=count`) A view of the pool was mapped and committed at `[base, base + len)`: guarded.
pub fn guard(base: usize, len: usize) {
    use windows_sys::Win32::System::Memory::{PAGE_GUARD, PAGE_READWRITE, VirtualProtect};
    let mut old = 0;
    // SAFETY: a view just mapped and committed; only its protection changes.
    unsafe { VirtualProtect(base as *const _, len, PAGE_READWRITE | PAGE_GUARD, &mut old) };
}

/// The memory region holding `at`: (state, type, protection, end).
fn region(at: usize) -> Option<(u32, u32, u32, usize)> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: plain data filled by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: queries the process's own address space into `info`.
    if unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
        return None;
    }
    Some((info.State, info.Type, info.Protect, info.BaseAddress as usize + info.RegionSize))
}

/// Counts a touch of `at` by code at `code` and says it (the first 8, then
/// at each power of two).
fn note(at: usize, code: usize, write: bool, kernel: bool) {
    let title = crate::loadmeter::title_range();
    let by_title = (title.0..title.1).contains(&code);
    if by_title {
        COUNTS[BY_TITLE].fetch_add(1, Relaxed);
    }
    if kernel {
        COUNTS[BY_KERNEL].fetch_add(1, Relaxed);
    }
    let n = COUNTS[TOUCHED].fetch_add(1, Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        let what = if mode() == Mode::Reserve { "its page committed" } else { "first touch of the page in this view (count only)" };
        tracing::warn!(
            n,
            at = format_args!("{at:#x}"),
            code = format_args!("{code:#x}"),
            by_title,
            kernel,
            write,
            by_the_title = COUNTS[BY_TITLE].load(Relaxed),
            "alias pool (DILIH_ALIAS_POOL_RESERVE): an access of its memory, {what}"
        );
    }
}

/// A fault: `code` the exception's, at `at`, by code at `rip`. Whether it was
/// the pool's (the access may run again).
/// - `=count`: a guard page of a mapped view (the guard is gone already);
///   `crate::loadmeter`'s are taken before this is asked.
/// - `=1`: an access violation on a reserved page of a mapped view: only the
///   pool's sections leave such pages in the title's views (the others are
///   committed when mapped; a page of one of our own lasting views committed
///   here is one it would commit for its write), so its page is committed.
pub(crate) fn fault(code: u32, at: usize, rip: usize, write: bool) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_MAPPED, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
    const GUARD_PAGE_VIOLATION: u32 = 0x8000_0001;
    const ACCESS_VIOLATION: u32 = 0xC000_0005;
    let Some(&m) = MODE.get() else { return false };
    match (m, code) {
        (Mode::Count, GUARD_PAGE_VIOLATION) => {
            if !region(at).is_some_and(|(_, kind, ..)| kind == MEM_MAPPED) {
                return false;
            }
            note(at, rip, write, false);
            true
        }
        (Mode::Reserve, ACCESS_VIOLATION) => {
            match region(at) {
                Some((MEM_RESERVE, MEM_MAPPED, ..)) => {}
                // Another thread's touch committed it between this fault and the look: the access runs again.
                Some((MEM_COMMIT, MEM_MAPPED, PAGE_READWRITE, _)) => return true,
                _ => return false,
            }
            // SAFETY: a reserved page of a view of a reserved section.
            if unsafe { VirtualAlloc((at & !0xFFF) as *const _, 0x1000, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
                return false;
            }
            note(at, rip, write, false);
            true
        }
        _ => false,
    }
}

/// Before a kernel write (or one of ours) into `[at, at + len)`: a kernel
/// write does not fault, it fails. `=1`: reserved pages of mapped views there
/// are committed; `=count`: guarded pages of mapped views lose their guard.
/// Each counted as a touch.
pub(crate) fn commit_range(at: usize, len: usize) {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEM_RESERVE, PAGE_GUARD, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
    };
    let m = mode();
    if m == Mode::Off || len == 0 {
        return;
    }
    let end = at.saturating_add(len);
    let mut p = at & !0xFFF;
    while p < end {
        let Some((state, kind, protect, region_end)) = region(p) else { return };
        let to = region_end.min(end).next_multiple_of(0x1000);
        let ours = kind == MEM_MAPPED
            && match m {
                Mode::Reserve => state == MEM_RESERVE,
                _ => state == MEM_COMMIT && protect & PAGE_GUARD != 0,
            };
        if ours {
            let done = match m {
                // SAFETY: reserved pages of a view of a reserved section.
                Mode::Reserve => !unsafe { VirtualAlloc(p as *const _, to - p, MEM_COMMIT, PAGE_READWRITE) }.is_null(),
                _ => {
                    let mut old = 0;
                    // SAFETY: committed pages of a view; only the guard goes.
                    unsafe { VirtualProtect(p as *const _, to - p, protect & !PAGE_GUARD, &mut old) != 0 }
                }
            };
            if done {
                for page in (p..to).step_by(0x1000) {
                    note(page, 0, true, true);
                }
            }
        }
        p = to.max(p + 0x1000);
    }
}

/// For a line: pages touched, by the title's code, by kernel writes, 64 KiB
/// pages written through our views.
pub fn figures() -> [u64; 4] {
    std::array::from_fn(|i| COUNTS[i].load(Relaxed))
}

/// A handler of its own, for when `crate::watch`'s (which asks [`fault`]
/// after the load-read meter) is not installed yet; and the line every 5 s.
fn install() {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn touched(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        if unsafe { crate::loadmeter::fault(info) } {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // SAFETY: as above.
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.NumberParameters >= 2
            && r.ExceptionInformation[0] <= 1
            && fault(r.ExceptionCode as u32, r.ExceptionInformation[1], r.ExceptionAddress as usize, r.ExceptionInformation[0] == 1)
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        EXCEPTION_CONTINUE_SEARCH
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: a plain function that lives for the process.
        unsafe { AddVectoredExceptionHandler(1, Some(touched)) };
        let _ = std::thread::Builder::new().name("dilih-aliaspool".into()).spawn(|| {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(5));
                let f = figures();
                tracing::info!(
                    "alias pool (DILIH_ALIAS_POOL_RESERVE={:?}): {} pages of 4 KiB touched in title views ({} MB), {} by the \
                     title's code, {} by kernel writes; {} pages of 64 KiB written through our own views",
                    mode(),
                    f[TOUCHED],
                    (f[TOUCHED] * 4096) >> 20,
                    f[BY_TITLE],
                    f[BY_KERNEL],
                    f[WRITTEN]
                );
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_and_the_pool_count() {
        assert_eq!(mode_of(None), Mode::Off);
        assert_eq!(mode_of(Some("0")), Mode::Off);
        assert_eq!(mode_of(Some("count")), Mode::Count);
        assert_eq!(mode_of(Some(" 1 ")), Mode::Reserve);
        assert!(is_pool(0x2C60) && is_pool(0x1290));
        assert!(!is_pool(0x2C61) && !is_pool(97_000));
    }

    #[test]
    fn region_of_a_reserved_page() {
        use windows_sys::Win32::System::Memory::{MEM_PRIVATE, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        // SAFETY: a fresh reservation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0);
        let (state, kind, _, end) = region(at + 5).unwrap();
        assert_eq!((state, kind, end), (MEM_RESERVE, MEM_PRIVATE, at + (1 << 16)));
        // Not a mapped view: never the pool's, in either mode's test.
        assert!(!fault(0xC000_0005, at + 5, 0, false));
        // SAFETY: our own reservation.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }
}
