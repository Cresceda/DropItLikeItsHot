//! How much more commit the PC can give once its limit of now is reached: the page files'
//! room to grow (`DILIH_COMMIT_GROWABLE=1`; off by default, until a run has tested it).
//!
//! `GlobalMemoryStatusEx` says how much commit is left under the limit as it is now: the
//! PC's memory and the page files at their size of now. With a page file the system manages,
//! or one given a range, that limit is not the end: a commit that reaches it makes Windows
//! grow the file, up to the file's maximum and to what its disk has free. The layer's floors
//! go by the commit left alone: under 1.5 GB of it the pass over the textures shaders pick
//! by index is cut to 16 MiB a frame, under 1 GB it gets no new staging block, under 512 MB
//! it makes no texture (`crate::residency`; `DILIH_TEXTURE_RAM_CAPS=0` lifts none of those
//! three), and the commit guard ([`super::guard`], when on) lets idle copies go under its
//! floor. On a PC
//! whose page file had room to grow those fired for most of a run (AO21: 9,982 frames cut,
//! 777 MB of commit left) while Windows had hardly been asked to grow the file.
//!
//! With the switch, the commit those floors and the guard go by is the commit left and what
//! the page files can still grow by ([`growable_of`]): per disk, what its files have left to
//! their maximum as Windows reports it (`NtQuerySystemInformation`: the page files with
//! their minimum and maximum; nothing is assumed of a maximum it does not say), and no more
//! than the disk has free less a margin (`DILIH_PAGEFILE_MARGIN_MB`, 8192 and never less: a
//! run was seen to take a disk from 25 GB free to 4.6). A page file of a fixed size, a disk
//! without that room, or a system that does not say: nothing more is counted, and the floors
//! are as before.
//!
//! What it risks: an allocation at the limit waits for Windows to grow the file, and fails
//! if the file does not grow.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const MB: u64 = 1 << 20;
/// The kernel's page, which the system counts page files in.
const KERNEL_PAGE: u64 = 4096;
/// Bytes of an entry before its name (`SYSTEM_PAGEFILE_INFORMATION_EX`).
const ENTRY: usize = 40;
/// Milliseconds between two looks.
const EVERY_MS: u64 = 2_000;

/// A page file as the system has it now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PageFile {
    /// The letter of its disk, upper case (0: not known).
    pub(crate) drive: u8,
    /// Its size now and the most it may grow to, in bytes.
    pub(crate) current: u64,
    pub(crate) most: u64,
}

/// `DILIH_COMMIT_GROWABLE=1` (off by default).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("DILIH_COMMIT_GROWABLE").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                "commit floors count what the page files can still grow by (DILIH_COMMIT_GROWABLE=1): the texture pass's \
                 16 MiB cap and its two floors, host memory pressure and the commit guard go by the commit left and the \
                 page files' room to their maximum as Windows reports it, held to their disk's free space less {} MB \
                 (DILIH_PAGEFILE_MARGIN_MB)",
                margin() / MB
            );
        }
        on
    })
}

/// The margin for a `DILIH_PAGEFILE_MARGIN_MB` of `given_mb`: 8 GB, more if given, never less.
pub(crate) fn margin_of(given_mb: Option<u64>) -> u64 {
    given_mb.unwrap_or(0).clamp(8192, 1 << 20) * MB
}

/// The bytes of a disk's free space that are not counted as room for its page files.
pub(crate) fn margin() -> u64 {
    static MARGIN: OnceLock<u64> = OnceLock::new();
    *MARGIN.get_or_init(|| margin_of(std::env::var("DILIH_PAGEFILE_MARGIN_MB").ok().and_then(|v| v.trim().parse().ok())))
}

/// What `files` can still grow by: per disk, what its files have left to their most, and no
/// more than the disk has free (`free`: a drive's free bytes, `None`: not known) less
/// `margin`. Files whose disk is not known count for nothing.
pub(crate) fn growable_of(files: &[PageFile], free: impl Fn(u8) -> Option<u64>, margin: u64) -> u64 {
    let mut drives: Vec<u8> = files.iter().map(|f| f.drive).filter(|&d| d != 0).collect();
    drives.sort_unstable();
    drives.dedup();
    drives
        .into_iter()
        .map(|drive| {
            let room: u64 = files.iter().filter(|f| f.drive == drive).map(|f| f.most.saturating_sub(f.current)).sum();
            room.min(free(drive).map_or(0, |bytes| bytes.saturating_sub(margin)))
        })
        .sum()
}

/// What the floors add to the commit left for page files that can grow by `growable` bytes:
/// that, with the switch `on`; else nothing.
pub(crate) fn counted_of(growable: u64, on: bool) -> u64 {
    if on { growable } else { 0 }
}

/// The letter of the disk a page file's name lies on (`\??\C:\pagefile.sys`, UTF-16), upper
/// case; 0 if it names none.
fn drive_of(name: &[u16]) -> u8 {
    name.windows(2)
        .find(|w| w[1] == u16::from(b':') && u8::try_from(w[0]).is_ok_and(|c| c.is_ascii_alphabetic()))
        .map_or(0, |w| (w[0] as u8).to_ascii_uppercase())
}

/// The page files in what the system wrote to `buffer`, which lies at address `base` (a
/// name's pointer points into it): entries of [`ENTRY`] bytes, each with the offset of the
/// next (0: the last), sizes in pages, and its name after it. An entry or a name that does
/// not lie in the buffer ends the walk or leaves the disk unknown.
pub(crate) fn parse(buffer: &[u8], base: usize) -> Vec<PageFile> {
    let u32_at = |at: usize| buffer.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let mut files = Vec::new();
    let mut at = 0usize;
    // (An entry's last field is its most, at 36: an entry that is read lies in the buffer whole.)
    while let (Some(next), Some(total), Some(most)) = (u32_at(at), u32_at(at + 4), u32_at(at + ENTRY - 4)) {
        // The name: its bytes at 16, its address at 24.
        let bytes = usize::from(u16::from_le_bytes([buffer[at + 16], buffer[at + 17]]));
        let address = u64::from_le_bytes(buffer[at + 24..at + 32].try_into().unwrap_or([0; 8])) as usize;
        let name: Vec<u16> = address
            .checked_sub(base)
            .and_then(|from| buffer.get(from..from.checked_add(bytes)?))
            .map(|b| b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect())
            .unwrap_or_default();
        files.push(PageFile {
            drive: drive_of(&name),
            current: u64::from(total) * KERNEL_PAGE,
            most: u64::from(most) * KERNEL_PAGE,
        });
        if next == 0 || files.len() >= 64 {
            break;
        }
        at = at.saturating_add(next as usize);
    }
    files
}

/// The page files now; `None` if the system does not say.
fn query() -> Option<Vec<PageFile>> {
    use windows_sys::Wdk::System::SystemInformation::NtQuerySystemInformation;
    /// `SystemPageFileInformationEx`: the page files with their minimum and maximum.
    const PAGE_FILES_EX: i32 = 144;
    // (Of 8-byte words: the entries hold pointers.)
    let mut buffer = [0u64; 1024];
    let size = size_of_val(&buffer);
    let mut wrote = 0u32;
    // SAFETY: a buffer of our own of the size given and a valid out pointer.
    let status = unsafe { NtQuerySystemInformation(PAGE_FILES_EX, buffer.as_mut_ptr().cast(), size as u32, &mut wrote) };
    if status < 0 {
        return None;
    }
    // SAFETY: the buffer's own bytes, as many as the system wrote.
    let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), (wrote as usize).min(size)) };
    Some(parse(bytes, buffer.as_ptr() as usize))
}

/// The bytes free on disk `drive` for this process; `None` if the system does not say.
fn disk_free(drive: u8) -> Option<u64> {
    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(directory: *const u16, free_to_caller: *mut u64, total: *mut u64, total_free: *mut u64) -> i32;
    }
    let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
    let mut free = 0u64;
    // SAFETY: a terminated path of our own and one valid out pointer; the call takes null for the others.
    let ok = unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) } != 0;
    ok.then_some(free)
}

/// The last look: what the page files can grow by, their size now, their most (bytes), and
/// when (`crate::host::now_ms`; 0: none yet).
static LAST: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Looks at the page files now: what they can still grow by.
pub(crate) fn look() -> u64 {
    let files = query().unwrap_or_default();
    let growable = growable_of(&files, disk_free, margin());
    LAST[0].store(growable, Relaxed);
    LAST[1].store(files.iter().map(|f| f.current).sum(), Relaxed);
    LAST[2].store(files.iter().map(|f| f.most).sum(), Relaxed);
    LAST[3].store(crate::host::now_ms().max(1), Relaxed);
    growable
}

/// Once a second, from the host's sweep: with the switch on, a look every two seconds.
pub(crate) fn tick() {
    if !on() {
        return;
    }
    let now = crate::host::now_ms().max(1);
    let last = LAST[3].load(Relaxed);
    if last == 0 || now >= last + EVERY_MS {
        look();
    }
}

/// What the floors add to the commit left: the page files' room to grow as last looked at,
/// with the switch on; else nothing.
pub(crate) fn counted() -> u64 {
    counted_of(LAST[0].load(Relaxed), on())
}

/// For the memory-by-owner line (looked at there when the switch is off): what the page
/// files can grow by, their size now and their most, in bytes.
pub(crate) fn figures() -> [u64; 3] {
    if !on() {
        look();
    }
    [LAST[0].load(Relaxed), LAST[1].load(Relaxed), LAST[2].load(Relaxed)]
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn file(drive: u8, current: u64, most: u64) -> PageFile {
        PageFile { drive, current, most }
    }

    /// An entry as the system writes it, with its name after it, in a buffer at `base`.
    fn entry(buffer: &mut Vec<u8>, base: usize, pages: u32, most: u32, name: &str, last: bool) {
        let at = buffer.len();
        let wide: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let whole = (ENTRY + wide.len() + 2).next_multiple_of(8);
        buffer.resize(at + whole, 0);
        let next = if last { 0 } else { whole as u32 };
        buffer[at..at + 4].copy_from_slice(&next.to_le_bytes());
        buffer[at + 4..at + 8].copy_from_slice(&pages.to_le_bytes());
        buffer[at + 16..at + 18].copy_from_slice(&(wide.len() as u16).to_le_bytes());
        buffer[at + 18..at + 20].copy_from_slice(&(wide.len() as u16 + 2).to_le_bytes());
        buffer[at + 24..at + 32].copy_from_slice(&((base + at + ENTRY) as u64).to_le_bytes());
        buffer[at + 32..at + 36].copy_from_slice(&(pages / 2).to_le_bytes());
        buffer[at + 36..at + 40].copy_from_slice(&most.to_le_bytes());
        buffer[at + ENTRY..at + ENTRY + wide.len()].copy_from_slice(&wide);
    }

    #[test]
    fn a_file_grows_to_its_most_and_no_further_than_its_disk_less_the_margin() {
        let margin = 8 * GB;
        // 34 GB now, 59 at most, 25 GB free on its disk: 17 GB (the disk less the margin).
        let files = [file(b'C', 34 * GB, 59 * GB)];
        assert_eq!(growable_of(&files, |_| Some(25 * GB), margin), 17 * GB);
        // A roomy disk: the file's own 25 GB.
        assert_eq!(growable_of(&files, |_| Some(400 * GB), margin), 25 * GB);
        // The disk as it was mid-run (4.6 GB free), or as in run AO15a (under 1 GB): none.
        assert_eq!(growable_of(&files, |_| Some(46 * GB / 10), margin), 0);
        assert_eq!(growable_of(&files, |_| Some(GB), margin), 0);
        // The disk's room not known: none.
        assert_eq!(growable_of(&files, |_| None, margin), 0);
    }

    #[test]
    fn a_fixed_file_and_a_file_on_no_known_disk_count_for_nothing() {
        let margin = 8 * GB;
        assert_eq!(growable_of(&[file(b'C', 16 * GB, 16 * GB)], |_| Some(400 * GB), margin), 0);
        // (A most below the size of now: none, not a wrap.)
        assert_eq!(growable_of(&[file(b'C', 16 * GB, 8 * GB)], |_| Some(400 * GB), margin), 0);
        assert_eq!(growable_of(&[file(0, 16 * GB, 64 * GB)], |_| Some(400 * GB), margin), 0);
        assert_eq!(growable_of(&[], |_| Some(400 * GB), margin), 0);
    }

    #[test]
    fn files_on_one_disk_share_its_room_and_disks_add_up() {
        let margin = 8 * GB;
        let files = [file(b'C', 4 * GB, 20 * GB), file(b'C', 4 * GB, 20 * GB), file(b'D', 2 * GB, 6 * GB)];
        let free = |drive: u8| Some(if drive == b'C' { 18 * GB } else { 100 * GB });
        // C: 32 GB between its two files, 10 GB of disk for them; D: its file's 4 GB.
        assert_eq!(growable_of(&files, free, margin), 14 * GB);
    }

    #[test]
    fn the_margin_is_eight_gigabytes_or_more_and_the_headroom_is_counted_only_when_asked() {
        assert_eq!(margin_of(None), 8 * GB);
        assert_eq!(margin_of(Some(1024)), 8 * GB, "never less");
        assert_eq!(margin_of(Some(16_384)), 16 * GB);
        assert_eq!(counted_of(17 * GB, false), 0, "off: the commit left alone, as before");
        assert_eq!(counted_of(17 * GB, true), 17 * GB);
    }

    #[test]
    fn the_systems_entries_are_read_with_their_disks() {
        let base = 0x7000_0000usize;
        let mut buffer = Vec::new();
        // 34 GB of 59 on C, 2 GB fixed on d.
        entry(&mut buffer, base, (34 * GB / KERNEL_PAGE) as u32, (59 * GB / KERNEL_PAGE) as u32, r"\??\C:\pagefile.sys", false);
        entry(&mut buffer, base, (2 * GB / KERNEL_PAGE) as u32, (2 * GB / KERNEL_PAGE) as u32, r"\??\d:\pagefile.sys", true);
        assert_eq!(parse(&buffer, base), [file(b'C', 34 * GB, 59 * GB), file(b'D', 2 * GB, 2 * GB)]);
        // Nothing written: no files.
        assert!(parse(&[], base).is_empty());
        // Cut short inside the second entry: the first alone.
        assert_eq!(parse(&buffer[..buffer.len() / 2 + 8], base), [file(b'C', 34 * GB, 59 * GB)]);
        // A name that points outside the buffer: the sizes, no disk.
        let mut far = Vec::new();
        entry(&mut far, base, 100, 200, r"\??\C:\pagefile.sys", true);
        assert_eq!(parse(&far, base + 4096), [file(0, 100 * KERNEL_PAGE, 200 * KERNEL_PAGE)]);
        assert_eq!(drive_of(&[]), 0);
        assert_eq!(drive_of(&":x".encode_utf16().collect::<Vec<_>>()), 0);
    }

    /// What this PC says, printed (no assertion on its settings): what can grow is no more
    /// than the files' room.
    #[test]
    fn this_pcs_page_files_are_read() {
        let Some(files) = query() else {
            println!("the system does not say what its page files are");
            return;
        };
        for f in &files {
            println!(
                "page file on {}: {} MB now, at most {} MB; its disk has {:?} MB free",
                if f.drive == 0 { '?' } else { f.drive as char },
                f.current / MB,
                f.most / MB,
                disk_free(f.drive).map(|b| b / MB)
            );
        }
        let growable = growable_of(&files, disk_free, margin_of(None));
        println!("can still grow by {} MB with 8 GB of each disk left", growable / MB);
        assert!(growable <= files.iter().map(|f| f.most.saturating_sub(f.current)).sum::<u64>());
    }
}
