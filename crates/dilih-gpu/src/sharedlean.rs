//! Less of the PC's memory shared with the card (Task Manager's "Shared GPU memory"; the
//! research note of 2026-12-03, `xcl-harness/progress/research/2026-12-03-shared-memory.md`).
//! Every switch here is off by default and read once.
//!
//! - `DILIH_WINDOWS_BAR_RESERVE` (step B): room on the card kept for windows of title memory
//!   in card memory the CPU maps (`DILIH_WINDOWS_BAR_MB`). The part of that cap no window has
//!   taken yet, at most [`reserve_cap_of`]'s bytes, counts as used for the textures
//!   (`crate::shadow::card_room_kept`: the queue of textures picked by index, the room rule
//!   that lets idle copies go and the governor's slot release; not the growth of texture
//!   blocks, which would park textures in the PC's memory instead), and a window may then be
//!   made up to 97 % of the card's budget instead of 80 %. Without it, windows made once the
//!   textures had filled the card were whole buffers in the PC's memory (about 0.9 GB in run
//!   AO116 at 95 % of the budget).
//! - `DILIH_CPU_SIDE_PLAIN` (item 2 of the note): the CPU's sides of copies with two sides
//!   (`Card::staging`) are plain memory of the process, not buffers in custom `L0` heaps the
//!   card could read: with `DILIH_SEND_OWN` (on by default) nothing on the card reads them
//!   (`crate::shadow::plain` has the audit). The same bytes, no longer counted as shared.
//! - `DILIH_SHARED_LEAN=1`: both where the switch of its own is not given (a value given wins,
//!   `0` included). Step A's spare caps and `DILIH_REBAR=scratch` are not part of it: run AO126
//!   (2026-12-03) had them and the shared figure stayed at 3.86 GB while the stutter grew
//!   (spares trimmed, so buffers were made inside frames).

use std::sync::OnceLock;

const MB: u64 = 1 << 20;

/// The windows' room with `DILIH_WINDOWS_BAR_RESERVE=1`: as much as the windows ever came to
/// (3,676 to 3,786 MB in runs AO116 and AO119), so with `DILIH_WINDOWS_BAR_MB=4096` the whole
/// cap.
const RESERVE_DEFAULT_MB: u64 = 4096;

/// `DILIH_SHARED_LEAN=1` (off unless given).
pub(crate) fn lean() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("DILIH_SHARED_LEAN");
        if on {
            tracing::info!(
                "shared memory lean (DILIH_SHARED_LEAN=1): where not given, room kept for windows on the BAR \
                 (DILIH_WINDOWS_BAR_RESERVE=1) and CPU sides of two-sided copies in plain memory (DILIH_CPU_SIDE_PLAIN=1)"
            );
        }
        on
    })
}

/// An on/off switch, off by default: on if given and not `0`, or unset with [`lean`].
pub(crate) fn flag(name: &str) -> bool {
    flag_of(std::env::var_os(name).as_deref().map(|v| v != "0"), lean())
}

fn flag_of(given: Option<bool>, lean: bool) -> bool {
    given.unwrap_or(lean)
}

/// The windows' room's cap in bytes from `DILIH_WINDOWS_BAR_RESERVE`'s value: unset, empty or
/// `0` none (off); `1` [`RESERVE_DEFAULT_MB`]; a larger number that many MB (at most 16 GB).
/// Unset with [`lean`]: as `1`.
pub(crate) fn reserve_cap_of(value: Option<&str>, lean: bool) -> u64 {
    let mb = match value.map(str::trim) {
        None => {
            if lean {
                RESERVE_DEFAULT_MB
            } else {
                0
            }
        }
        Some("" | "0") => 0,
        Some("1") => RESERVE_DEFAULT_MB,
        Some(v) => v.parse::<u64>().unwrap_or(0).min(16_384),
    };
    mb * MB
}

/// [`reserve_cap_of`] for this run.
pub(crate) fn reserve_cap() -> u64 {
    static CAP: OnceLock<u64> = OnceLock::new();
    *CAP.get_or_init(|| {
        let cap = reserve_cap_of(std::env::var("DILIH_WINDOWS_BAR_RESERVE").ok().as_deref(), lean());
        if cap > 0 {
            tracing::info!(
                cap_mb = cap / MB,
                "room on the card kept for windows on the BAR (DILIH_WINDOWS_BAR_RESERVE): what DILIH_WINDOWS_BAR_MB's windows \
                 have not taken, up to the cap, counts as used for textures; a window may be made up to 97 % of the budget"
            );
        }
        cap
    })
}

/// The room kept for windows: what of `most` (the windows' cap, `DILIH_WINDOWS_BAR_MB`), at
/// most `cap`, the windows alive (`alive` bytes) have not taken.
pub(crate) fn windows_kept(most: u64, alive: u64, cap: u64) -> u64 {
    most.min(cap).saturating_sub(alive)
}

/// The share of the card's budget (hundredths) up to which a window is made in card memory
/// the CPU maps: 97 with the windows' room kept (it was kept for them, as for buffer copies),
/// else 80.
pub(crate) fn windows_bar_hundredths(reserved: bool) -> u64 {
    if reserved { 97 } else { 80 }
}

/// `DILIH_CPU_SIDE_PLAIN=1` (or [`lean`]), read once.
pub(crate) fn plain_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| flag("DILIH_CPU_SIDE_PLAIN"))
}

/// The owners line's part (`crate::lowvram::owners`): `kept` the windows' room now and its
/// cap; `refused` windows turned down from the BAR for room (how many, bytes) and for the cap;
/// `plain` CPU sides in plain memory (how many, bytes).
pub(crate) fn text(lean: bool, kept: [u64; 2], refused: [u64; 4], plain: (bool, [u64; 2])) -> String {
    let reserve = if kept[1] == 0 {
        "off".to_owned()
    } else {
        format!("{} MB kept of a cap of {} MB", kept[0] / MB, kept[1] / MB)
    };
    format!(
        "shared lean (DILIH_SHARED_LEAN={}): windows' room on the BAR (DILIH_WINDOWS_BAR_RESERVE) {reserve}, windows turned down \
         from the BAR for room {} ({} MB) and for its cap {} ({} MB); CPU sides in plain memory (DILIH_CPU_SIDE_PLAIN) {} {} \
         ({} MB)",
        u8::from(lean),
        refused[0],
        refused[1] / MB,
        refused[2],
        refused[3] / MB,
        if plain.0 { "on," } else { "off," },
        plain.1[0],
        plain.1[1] / MB,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_take_the_lean_value_only_when_unset() {
        assert!(!flag_of(None, false));
        assert!(flag_of(None, true));
        assert!(!flag_of(Some(false), true));
        assert!(flag_of(Some(true), false));
    }

    #[test]
    fn the_reserve_cap_follows_the_switch() {
        assert_eq!(reserve_cap_of(None, false), 0);
        assert_eq!(reserve_cap_of(None, true), 4096 * MB);
        assert_eq!(reserve_cap_of(Some("0"), true), 0);
        assert_eq!(reserve_cap_of(Some("1"), false), 4096 * MB);
        assert_eq!(reserve_cap_of(Some("1500"), false), 1500 * MB);
        assert_eq!(reserve_cap_of(Some("99999"), false), 16_384 * MB);
        assert_eq!(reserve_cap_of(Some("no"), false), 0);
    }

    #[test]
    fn the_room_kept_is_what_the_windows_have_not_taken() {
        // AO116: windows on the card 2783 of a cap of 4096.
        assert_eq!(windows_kept(4096 * MB, 2783 * MB, 4096 * MB), 1313 * MB);
        // A smaller cap of the reserve keeps less, never below nothing.
        assert_eq!(windows_kept(4096 * MB, 2783 * MB, 3000 * MB), 217 * MB);
        assert_eq!(windows_kept(4096 * MB, 3900 * MB, 3000 * MB), 0);
        // No windows on the BAR: nothing kept.
        assert_eq!(windows_kept(0, 0, 4096 * MB), 0);
        assert_eq!(windows_bar_hundredths(true), 97);
        assert_eq!(windows_bar_hundredths(false), 80);
    }

    #[test]
    fn the_text_says_each_switch() {
        let t = text(true, [1313 * MB, 4096 * MB], [3, 96 * MB, 0, 0], (true, [95, 812 * MB]));
        assert!(t.starts_with("shared lean (DILIH_SHARED_LEAN=1): windows' room on the BAR (DILIH_WINDOWS_BAR_RESERVE) 1313 MB kept of a cap of 4096 MB"), "{t}");
        assert!(t.contains("turned down from the BAR for room 3 (96 MB) and for its cap 0 (0 MB)"), "{t}");
        assert!(t.ends_with("CPU sides in plain memory (DILIH_CPU_SIDE_PLAIN) on, 95 (812 MB)"), "{t}");
        let off = text(false, [0, 0], [0; 4], (false, [0, 0]));
        assert!(off.contains("(DILIH_WINDOWS_BAR_RESERVE) off,") && off.contains("off, 0 (0 MB)"), "{off}");
    }
}
