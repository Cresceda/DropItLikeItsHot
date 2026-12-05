//! (`DILIH_CARD_CPU_FILE=1`, live: read for each plain CPU side made; off unless given; with
//! `DILIH_CPU_SIDE_PLAIN`; after Darner's `fileback.rs` / `DARNER_CARD_CPU_FILE`, credit
//! Darner) A plain CPU side (`super::plain::Plain`) in a view of a temporary file instead of
//! the process's private memory.
//!
//! The bytes are the same and still in RAM while used; what changes is how Windows counts
//! and keeps them. They are no private commit (the file backs them, not the page file) and
//! not in the private working set (Task Manager's Memory column): file pages, shareable.
//! Under pressure Windows writes them to the file and drops them instead of to the page
//! file. The file is made temporary and deleted on close (`FILE_FLAG_DELETE_ON_CLOSE`), so the system keeps
//! it in memory while it can. Cost: a dirty page may be written to the disk by the system's
//! writer at times of its own; a refused file falls back to private memory, counted.
//!
//! Folder: `cpu-sides` in `DILIH_DATA_DIR` (or `%LOCALAPPDATA%\dilih\data`). Files a reset of
//! the PC left behind are removed at the first use (one a running process holds cannot be).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_CARD_CPU_FILE", crate::live::one);

/// Alive in files: how many, their bytes; since the start, refused and made in private
/// memory instead.
static FILES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Whether new plain sides go to files.
pub(super) fn on() -> bool {
    SWITCH.on()
}

/// The folder, made and swept of leftovers at the first ask; `None` if it cannot be made.
fn folder() -> Option<&'static PathBuf> {
    static FOLDER: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOLDER
        .get_or_init(|| {
            let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
            let data = var("DILIH_DATA_DIR").or_else(|| var("LOCALAPPDATA").map(|l| l.join("dilih").join("data")))?;
            let folder = data.join("cpu-sides");
            std::fs::create_dir_all(&folder).ok()?;
            remove_leftovers(&folder);
            Some(folder)
        })
        .as_ref()
}

/// Every file in `folder` no process holds goes.
fn remove_leftovers(folder: &std::path::Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let _ = std::fs::remove_file(entry.path());
    }
}

/// A view of `len` zeroed bytes of a new temporary file, and the file (held for the view's
/// life); `None` (counted) if refused.
pub(super) fn map(len: usize) -> Option<(*mut u8, std::fs::File)> {
    map_in(folder(), len)
}

/// [`map`] in `folder`.
fn map_in(folder: Option<&PathBuf>, len: usize) -> Option<(*mut u8, std::fs::File)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE};
    let made = folder.and_then(|folder| {
        let file = temporary(folder)?;
        file.set_len(len as u64).ok()?;
        // SAFETY: our open, writable file of `len` zeroed bytes; the section handle is closed
        // once the view holds the section.
        let at = unsafe {
            let section = CreateFileMappingW(file.as_raw_handle(), std::ptr::null(), PAGE_READWRITE, 0, 0, std::ptr::null());
            if section.is_null() {
                return None;
            }
            let at = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, len);
            CloseHandle(section);
            at.Value.cast::<u8>()
        };
        (!at.is_null()).then_some((at, file))
    });
    match &made {
        Some(_) => {
            FILES[0].fetch_add(1, Relaxed);
            FILES[1].fetch_add(len as u64, Relaxed);
        }
        None => {
            if FILES[2].fetch_add(1, Relaxed) == 0 {
                tracing::warn!(len, "DILIH_CARD_CPU_FILE: no temporary file for a CPU side; private memory instead");
            }
        }
    }
    made
}

/// A new file in `folder`, temporary (the system keeps it in memory while it can) and deleted
/// when closed.
fn temporary(folder: &std::path::Path) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_TEMPORARY, FILE_FLAG_DELETE_ON_CLOSE};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = format!("side-{}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed));
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .attributes(FILE_ATTRIBUTE_TEMPORARY)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(folder.join(name))
        .ok()
}

/// The view at `at` of `len` bytes goes (before its file closes).
pub(super) fn unmap(at: *mut u8, len: usize) {
    use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
    // SAFETY: a live view [`map`] made, unmapped once.
    unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: at.cast() }) };
    FILES[0].fetch_sub(1, Relaxed);
    FILES[1].fetch_sub(len as u64, Relaxed);
}

/// For the owners' thread (every 5 s): a line while on or while any is alive.
pub(crate) fn line() {
    let [n, bytes, refused] = [0, 1, 2].map(|i| FILES[i].load(Relaxed));
    if on() || n > 0 {
        tracing::info!("{}", text(n, bytes, refused));
    }
}

fn text(n: u64, bytes: u64, refused: u64) -> String {
    format!(
        "CPU sides in temporary files (DILIH_CARD_CPU_FILE): {n} alive, {} MB (no private commit, not in the private working \
         set); refused and made in private memory since the start {refused}",
        bytes >> 20
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_of_a_file_is_zeroed_writable_and_counted_until_it_goes() {
        let folder = std::env::temp_dir();
        let before = FILES[1].load(Relaxed);
        let (at, file) = map_in(Some(&folder), 3 * 65_536 + 5).expect("a view");
        assert_eq!(FILES[1].load(Relaxed), before + 3 * 65_536 + 5);
        // SAFETY: inside the view.
        unsafe {
            assert!(std::slice::from_raw_parts(at, 3 * 65_536 + 5).iter().all(|&b| b == 0));
            at.add(3 * 65_536 + 4).write(7);
            assert_eq!(at.add(3 * 65_536 + 4).read(), 7);
        }
        unmap(at, 3 * 65_536 + 5);
        drop(file);
        assert_eq!(FILES[1].load(Relaxed), before);
        assert!(text(2, 3 << 20, 1).contains("2 alive, 3 MB"));
    }
}
