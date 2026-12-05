//! (`DILIH_KEEP_CARD_COPIES=<MiB cap>`, off by default) Host copies of textures
//! the title fills, kept on the card for their texture's life.
//!
//! Ported from larp (a VIctory fork), crates/larp-gpu/src/shadow.rs:186-226
//! and crates/larp-gpu/src/cardmem.rs:236-249, GPL-3.0-or-later. There a copy
//! of 1 MiB or more made while the card's use, with it, stays under four
//! fifths of the budget is kept for its buffer's life, 1 GiB in all, and near
//! the target only what is cached goes.
//!
//! Here the card copies of title buffers live as long as their buffer already
//! (`crate::shadow::card_for`); what the room rule lets go and makes again is
//! the host copies of textures the title fills ([`super::let_go_idle`]). With
//! the switch such a copy of 1 MiB or more, made under four fifths of the
//! budget and within the cap, is kept: the idle sweep, the room rule and the
//! governor's release pass it over (`HostTexture::kept`), so the room is made
//! from the copies not kept. The title's release of the texture, its free of
//! the level and its unmapping still end it.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The least bytes of a copy kept.
const LEAST: u64 = 1 << 20;

/// Kept copies alive and their bytes.
static KEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Copies not kept for the cap alone.
static OVER_CAP: AtomicU64 = AtomicU64::new(0);

/// What [`verdict`] says of a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Keep,
    No,
    /// It would be kept but for the cap.
    Cap,
}

/// Whether a copy of `bytes` (of a texture the title fills: `filled`) is
/// kept, with `kept` bytes kept already, under `cap` (0: the switch is off),
/// the card's `[budget, used]` given (`None`: no figures, it may).
fn verdict(cap: u64, kept: u64, bytes: u64, filled: bool, memory: Option<[u64; 2]>) -> Verdict {
    if cap == 0 || !filled || bytes < LEAST {
        return Verdict::No;
    }
    if let Some([budget, used]) = memory
        && used + bytes > budget / 5 * 4
    {
        return Verdict::No;
    }
    if kept + bytes > cap {
        return Verdict::Cap;
    }
    Verdict::Keep
}

/// The cap in bytes (`DILIH_KEEP_CARD_COPIES`, MiB; 0 or unset: off).
fn cap() -> u64 {
    static CAP: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        let mb = std::env::var("DILIH_KEEP_CARD_COPIES").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
        if mb > 0 {
            tracing::info!(
                "DILIH_KEEP_CARD_COPIES={mb}: host copies of title-filled textures of 1 MiB or more made under 4/5 of the card's \
                 budget are kept for their texture's life, {mb} MB in all; the room rule passes them over"
            );
        }
        mb << 20
    })
}

/// A host copy of `bytes` is made: whether it is kept (counted if so).
#[cfg(windows)]
pub(super) fn keep(filled: bool, bytes: u64) -> bool {
    let cap = cap();
    if verdict(cap, 0, bytes, filled, None) == Verdict::No {
        return false;
    }
    let memory = crate::host::host().and_then(|h| h.video_memory()).map(|[budget, used, ..]| [budget, used]);
    let mut said = Verdict::No;
    let _ = KEPT[1].fetch_update(Relaxed, Relaxed, |kept| {
        said = verdict(cap, kept, bytes, filled, memory);
        (said == Verdict::Keep).then_some(kept + bytes)
    });
    match said {
        Verdict::Keep => {
            let n = KEPT[0].fetch_add(1, Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::info!(
                    "kept card copies (DILIH_KEEP_CARD_COPIES): {n} kept, {} MB of {} MB; {} not kept for the cap",
                    KEPT[1].load(Relaxed) >> 20,
                    cap >> 20,
                    OVER_CAP.load(Relaxed)
                );
            }
            true
        }
        Verdict::Cap => {
            if OVER_CAP.fetch_add(1, Relaxed) == 0 {
                tracing::info!(
                    "kept card copies (DILIH_KEEP_CARD_COPIES): cap reached, {} kept, {} MB of {} MB",
                    KEPT[0].load(Relaxed),
                    KEPT[1].load(Relaxed) >> 20,
                    cap >> 20
                );
            }
            false
        }
        Verdict::No => false,
    }
}

/// A kept copy of `bytes` went (its texture's end).
#[cfg(windows)]
pub(super) fn gone(bytes: u64) {
    KEPT[0].fetch_sub(1, Relaxed);
    KEPT[1].fetch_sub(bytes, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn kept_only_when_on_big_filled_under_four_fifths_and_the_cap() {
        let card = Some([10_000 * MB, 7_000 * MB]);
        assert_eq!(verdict(0, 0, 4 * MB, true, card), Verdict::No, "off");
        assert_eq!(verdict(1024 * MB, 0, 4 * MB, false, card), Verdict::No, "not title-filled");
        assert_eq!(verdict(1024 * MB, 0, MB - 1, true, card), Verdict::No, "under 1 MiB");
        assert_eq!(verdict(1024 * MB, 0, MB, true, card), Verdict::Keep);
        assert_eq!(verdict(1024 * MB, 0, 1001 * MB, true, card), Verdict::No, "past 4/5 of the budget");
        assert_eq!(verdict(1024 * MB, 0, 4 * MB, true, None), Verdict::Keep, "no figures: it may");
        assert_eq!(verdict(1024 * MB, 1022 * MB, 2 * MB, true, card), Verdict::Keep, "up to the cap");
        assert_eq!(verdict(1024 * MB, 1023 * MB, 2 * MB, true, card), Verdict::Cap);
    }
}
