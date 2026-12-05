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
//! - `DILIH_BAR_YIELD=1` (from JustCity 724c77a, its hot pages; off): while the PC's memory
//!   takes no parked texture (the governor's parked room under a block, commit under 2 GB, and
//!   parked blocks refused since the last look), the windows' room gives itself to textures a
//!   64 MB block a look (once a second), and takes it back a quarter block a look once parked
//!   textures are made again ([`yield_after`]). Without it a PC with little commit left held the
//!   windows' room empty while textures were made nowhere, gray or small. With it the windows'
//!   refusal line is weighed against the mean of the last 32 budgets, not the one read now
//!   (JustCity e4016e7: a line that follows each reading frees and takes the same room back
//!   again and again).
//! - `DILIH_SHARED_LEAN=1`: both where the switch of its own is not given (a value given wins,
//!   `0` included). Step A's spare caps and `DILIH_REBAR=scratch` are not part of it: run AO126
//!   (2026-12-03) had them and the shared figure stayed at 3.86 GB while the stutter grew
//!   (spares trimmed, so buffers were made inside frames).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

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

/// `DILIH_BAR_YIELD=1` (off unless given), read once.
pub(crate) fn yield_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("DILIH_BAR_YIELD");
        if on {
            tracing::info!(
                "windows' room yields to textures (DILIH_BAR_YIELD=1): while the PC's memory takes no parked texture, \
                 the room kept for windows on the BAR goes to textures a 64 MB block a second; windows weighed against the \
                 mean budget of the last 32 looks"
            );
        }
        on
    })
}

/// The steps the yield moves by: the pool's block, the card memory a texture block holds.
const YIELD_STEP: u64 = 64 * MB;

/// The bytes of the windows' room given to textures now ([`yield_after`]).
static YIELDED: AtomicU64 = AtomicU64::new(0);

/// [`YIELDED`].
pub(crate) fn yielded() -> u64 {
    YIELDED.load(Ordering::Relaxed)
}

/// What the windows' room gives up after a look, having given `was`: a block more while
/// textures are `starved` (up to `most`, the room as kept), a quarter of a block less when not.
pub(crate) fn yield_after(starved: bool, was: u64, most: u64) -> u64 {
    if starved { (was + YIELD_STEP).min(most) } else { was.saturating_sub(YIELD_STEP / 4) }
}

/// Whether textures are starved: the PC's memory takes no parked block (`park_room` under a
/// block) and parked blocks were refused since the last look (`refused_since`).
pub(crate) fn starved(park_room: u64, refused_since: u64) -> bool {
    park_room < YIELD_STEP && refused_since > 0
}

/// The governor's look, once a second (`crate::pool`): the yield for `starved`, `kept` the
/// windows' room before it; a line when it starts and ends.
pub(crate) fn look(starved: bool, kept: u64) {
    if !yield_on() {
        return;
    }
    let was = YIELDED.load(Ordering::Relaxed);
    let now = yield_after(starved, was, kept);
    YIELDED.store(now, Ordering::Relaxed);
    if (was == 0) != (now == 0) {
        if now > 0 {
            tracing::warn!(
                kept_mb = kept / MB,
                "windows' room yields to textures (DILIH_BAR_YIELD): the PC's memory takes no parked texture (commit or \
                 physical memory low; a larger page file helps)"
            );
        } else {
            tracing::info!("windows' room taken back: the PC's memory takes parked textures again (DILIH_BAR_YIELD)");
        }
    }
}

/// Looks the mean line is made of.
const LOOKS: usize = 32;

/// The budgets of the last [`LOOKS`] looks.
static BUDGETS: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

/// Takes `budget` into the mean line ([`yield_on`] only).
pub(crate) fn note_budget(budget: u64) {
    if yield_on() {
        mean_push(&mut BUDGETS.lock().unwrap_or_else(|e| e.into_inner()), budget);
    }
}

fn mean_push(last: &mut Vec<u64>, budget: u64) -> u64 {
    if last.len() >= LOOKS {
        last.remove(0);
    }
    last.push(budget);
    last.iter().sum::<u64>() / last.len() as u64
}

/// The budget the windows' refusal weighs: with [`yield_on`] the mean of the last looks'
/// (`budget` until the first), else `budget`.
pub(crate) fn steady_budget(budget: u64) -> u64 {
    if !yield_on() {
        return budget;
    }
    let last = BUDGETS.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_empty() { budget } else { last.iter().sum::<u64>() / last.len() as u64 }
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
    fn starved_textures_take_the_windows_room_block_by_block() {
        let most = 3 * YIELD_STEP;
        assert_eq!(yield_after(true, 0, most), YIELD_STEP);
        assert_eq!(yield_after(true, 3 * YIELD_STEP, most), most);
        assert_eq!(yield_after(true, 0, 10 * MB), 10 * MB, "never more than the room kept");
        assert_eq!(yield_after(false, YIELD_STEP, most), YIELD_STEP - YIELD_STEP / 4);
        assert_eq!(yield_after(false, 0, most), 0);
        // Starved only with no parked room and refusals since the last look.
        assert!(starved(0, 3));
        assert!(!starved(0, 0));
        assert!(!starved(YIELD_STEP, 3));
    }

    #[test]
    fn the_mean_line_holds_still_through_a_dip() {
        let mut last = Vec::new();
        for _ in 0..LOOKS {
            mean_push(&mut last, 8000 * MB);
        }
        // A reading 45 MB under for a moment moves the line by little over 1 MB.
        let line = mean_push(&mut last, 7955 * MB);
        assert!(8000 * MB - line < 2 * MB, "{}", (8000 * MB - line) / MB);
        assert_eq!(last.len(), LOOKS);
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
