//! (Shared-memory research, 2026-12-03, measurement 1-3) Who made each allocation the
//! book counts, within its pool: the "buffer copies" of the PC's memory by kind of copy,
//! the upload and read-back memory by the code that asked for it, and the raw allocations
//! of the ray-tracing builds, `hwrt`'s own buffers, page moves, the write watch's mirror ring
//! and the tiled image, which the book did not see before (they stood in "not ours" on both
//! lines). (`texture::direct`, `pipeline::host` and `tiles` make buffers of their own only in
//! their tests.)
//!
//! An allocation's kind is set where it is made or handed out ([`super::kind`], or
//! [`super::book`] for one made outside `crate::host::resident`); one never named stays
//! [`Kind::Unnamed`]. The line ([`text`]) says, per pool that has named bytes, each kind's
//! bytes and what no kind names: what is left there is what still needs a name.

use std::sync::atomic::{AtomicU64, Ordering};

use super::{ALL, MB, POOLS, Pool};

/// Who made an allocation, within its pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Kind {
    /// Not named by its maker.
    Unnamed,
    // Buffer copies (the PC's memory, `Host::shared_buffer`).
    /// A window of title memory outside buffers with one side in the PC's memory (the card
    /// had no room under its line or the cap of `DILIH_WINDOWS_BAR_MB`, or no BAR).
    Window,
    /// The CPU's side of a copy with two sides (`Card::staging`).
    CpuSide,
    /// The card's side of a copy with two sides, made in the PC's memory (`DILIH_CARD_ALL`,
    /// a window's or an arena's that the card had no room for).
    CardSideInPc,
    /// A title buffer's copy with one side (turned down for room or under the least size).
    OneSided,
    /// The CPU's side of an arena found by address (`shadow::by_address`).
    Arena,
    /// A copy of one buffer view's bytes (`shadow::exact`).
    ExactView,
    /// Where pieces shaders wrote are fetched to before they go back to the title.
    Fetch,
    // Upload memory.
    /// Texture staging blocks (`crate::pool`).
    StagingBlock,
    /// Send buffers (`host::send`).
    Send,
    /// List scratch.
    Scratch,
    /// A texture upload's own staging buffer (too big for a block).
    TextureStaging,
    /// The ray-tracing decode's vertex upload (`dxr_decode`).
    DxrDecode,
    /// Descriptor tables' constant bytes.
    Descriptors,
    /// A list's own upload buffer (`HostList::upload`).
    ListUpload,
    /// The write watch's mirrors' upload ring (`pool_mirror`).
    PoolMirror,
    /// Frame generation's rectangles.
    FrameGen,
    /// The menu's drawing.
    Menu,
    // Raw allocations (booked with `super::book`).
    /// The native ray-tracing builds of `dxr_build` (structures, scratch, upload, read-back).
    DxrBuild,
    /// `hwrt`'s own upload and read-back buffers.
    Hwrt,
    /// Page moves (`pool::pages::migrate`).
    Migrate,
    /// The tiled image's own buffers (`tiled`).
    Tiled,
}

/// How many kinds there are.
pub(crate) const KINDS: usize = 22;

const NAMES: [&str; KINDS] = [
    "not named",
    "windows",
    "CPU sides",
    "card sides in the PC",
    "one-sided buffers",
    "arenas",
    "views",
    "fetch",
    "staging blocks",
    "send",
    "list scratch",
    "texture staging",
    "RT decode",
    "descriptors",
    "list uploads",
    "mirror ring",
    "frame generation",
    "menu",
    "RT builds",
    "hwrt",
    "page moves",
    "tiled image",
];

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        NAMES[self as usize]
    }

    pub(crate) fn from_index(i: u8) -> Kind {
        const ALL_KINDS: [Kind; KINDS] = [
            Kind::Unnamed,
            Kind::Window,
            Kind::CpuSide,
            Kind::CardSideInPc,
            Kind::OneSided,
            Kind::Arena,
            Kind::ExactView,
            Kind::Fetch,
            Kind::StagingBlock,
            Kind::Send,
            Kind::Scratch,
            Kind::TextureStaging,
            Kind::DxrDecode,
            Kind::Descriptors,
            Kind::ListUpload,
            Kind::PoolMirror,
            Kind::FrameGen,
            Kind::Menu,
            Kind::DxrBuild,
            Kind::Hwrt,
            Kind::Migrate,
            Kind::Tiled,
        ];
        ALL_KINDS[(i as usize).min(KINDS - 1)]
    }
}

/// Bytes alive per pool and kind.
static BYTES: [[AtomicU64; KINDS]; POOLS] = [const { [const { AtomicU64::new(0) }; KINDS] }; POOLS];

pub(super) fn add(pool: Pool, kind: Kind, bytes: u64) {
    BYTES[pool as usize][kind as usize].fetch_add(bytes, Ordering::Relaxed);
}

pub(super) fn sub(pool: Pool, kind: Kind, bytes: u64) {
    let _ = BYTES[pool as usize][kind as usize].fetch_update(Ordering::Relaxed, Ordering::Relaxed, |b| {
        Some(b.saturating_sub(bytes))
    });
}

/// The bytes alive per pool and kind now.
pub(crate) fn now() -> [[u64; KINDS]; POOLS] {
    std::array::from_fn(|p| std::array::from_fn(|k| BYTES[p][k].load(Ordering::Relaxed)))
}

/// The line's part: per pool with a named kind in it, each named kind's MB and what no kind
/// names; the pools of the PC's memory (buffer copies, upload, read-back) always.
pub(crate) fn text(bytes: &[[u64; KINDS]; POOLS]) -> String {
    let mut parts = Vec::new();
    for pool in ALL {
        let row = &bytes[pool as usize];
        let named: Vec<String> = (1..KINDS)
            .filter(|&k| row[k] >= MB)
            .map(|k| format!("{} {}", Kind::from_index(k as u8).name(), row[k] / MB))
            .collect();
        let pc = matches!(pool, Pool::PcCopies | Pool::Upload | Pool::Readback);
        if named.is_empty() && !pc {
            continue;
        }
        let mut items = named;
        items.push(format!("{} {}", Kind::Unnamed.name(), row[0] / MB));
        parts.push(format!("{} ({})", pool.name(), items.join(", ")));
    }
    format!("by maker, MB: {}", parts.join("; "))
}

/// The least size [`super::largest`] names.
pub(crate) const LARGE: u64 = 256 * MB;

/// The line's part for the largest allocations of ours ((pool, maker, bytes), largest first).
pub(crate) fn largest_text(largest: &[(Pool, Kind, u64)]) -> String {
    let items: Vec<String> =
        largest.iter().map(|&(pool, kind, bytes)| format!("{} {} in {}", bytes / MB, kind.name(), pool.name())).collect();
    format!(
        "the largest of ours ({} MB or more), MB: {}",
        LARGE / MB,
        if items.is_empty() { "none".to_owned() } else { items.join(", ") }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_has_a_name_and_comes_back_as_itself() {
        for i in 0..KINDS as u8 {
            assert_eq!(Kind::from_index(i) as u8, i);
            assert!(!Kind::from_index(i).name().is_empty());
        }
        assert_eq!(Kind::from_index(200), Kind::Tiled);
    }

    #[test]
    fn the_text_names_kinds_per_pool_and_what_is_left() {
        let mut bytes = [[0u64; KINDS]; POOLS];
        bytes[Pool::PcCopies as usize][Kind::CpuSide as usize] = 800 * MB;
        bytes[Pool::PcCopies as usize][Kind::Window as usize] = 900 * MB;
        bytes[Pool::PcCopies as usize][0] = 30 * MB;
        bytes[Pool::Upload as usize][Kind::Send as usize] = 64 * MB;
        bytes[Pool::Upload as usize][0] = 5 * MB;
        bytes[Pool::RtStructures as usize][Kind::DxrBuild as usize] = 20 * MB;
        // Under a MB: not said.
        bytes[Pool::Upload as usize][Kind::Menu as usize] = 1024;
        let text = text(&bytes);
        assert!(text.contains("buffer copies (windows 900, CPU sides 800, not named 30)"), "{text}");
        assert!(text.contains("upload (send 64, not named 5)"), "{text}");
        assert!(text.contains("read-back (not named 0)"), "{text}");
        assert!(text.contains("RT structures (RT builds 20, not named 0)"), "{text}");
        assert!(!text.contains("menu"), "{text}");
        assert!(!text.contains("targets"), "{text}");
    }

    #[test]
    fn the_largest_are_named_with_their_pool() {
        let some = [(Pool::PcCopies, Kind::Arena, 1024 * MB), (Pool::Upload, Kind::Unnamed, 300 * MB)];
        assert_eq!(
            largest_text(&some),
            "the largest of ours (256 MB or more), MB: 1024 arenas in buffer copies, 300 not named in upload"
        );
        assert_eq!(largest_text(&[]), "the largest of ours (256 MB or more), MB: none");
    }
}
