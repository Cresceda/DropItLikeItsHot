//! (`DILIH_POOL_SMALL=auto|0|1|mixed`, after Darner PR #151) Where small
//! textures lie in the texture blocks: those the host lets lie at multiples
//! of 4 KiB (`D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT`: the most detailed
//! level is 64 KiB or less; with its other levels the texture can be larger).
//!
//! - `auto` (the default): with a discrete NVIDIA card at 4 KiB steps in blocks
//!   of their own; other cards at 64 KiB steps, as every other texture.
//! - `1`: 4 KiB steps in blocks of their own on any card.
//! - `0`: 64 KiB steps on any card.
//! - `mixed`: 4 KiB steps in any block, beside textures at 64 KiB steps (what
//!   every build did before this switch).
//!
//! Darner's evidence (RTX 5070 Ti at its VRAM limit, its PR #151): small
//! textures at 4 KiB in blocks of their own took 1.5 GB less of the card than
//! at 64 KiB, same fps, p99 frame 371 -> 280 ms; at the Series S bench about
//! 2.4 GB less and twice as many textures kept while driving. Blocks of their
//! own: mixed in the same blocks (an RTX 4070 Ti SUPER, VIctory-SandBar), the
//! walls of the prologue's house were black from their first frame, every
//! time; a probe that placed ten kinds of the title's small textures side by
//! side at 4 KiB kept every one's bytes, which leaves a small texture in the
//! same 64 KiB of a block as a texture placed at 64 KiB. Other cards keep
//! 64 KiB steps: the two device losses of an AMD fork's night with the pool
//! (Belobug, 2026-11-25) faulted in a small block-compressed texture at a
//! 4 KiB multiple that is no 64 KiB one, and no other card was tested.
//!
//! Read once at the start, not live: a piece keeps the step it was placed at.
//! The housekeeping line counts what lies at 4 KiB steps ([`line`]).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT;

/// The 4 KiB step.
pub(super) const STEP: u64 = D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT as u64;
/// The step of every other texture.
const PAGE: u64 = 64 << 10;

/// How small textures are placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// At 64 KiB steps, as every texture.
    Off,
    /// At 4 KiB steps, in blocks no texture at 64 KiB steps lies in.
    Apart,
    /// At 4 KiB steps, in any block.
    Mixed,
}

/// What a value of `DILIH_POOL_SMALL` asks for with this card: `0` off,
/// `mixed` mixed, `auto` or nothing by the card, anything else apart.
fn parse(set: &str, discrete_nvidia: bool) -> Mode {
    match set.trim() {
        "0" => Mode::Off,
        "mixed" => Mode::Mixed,
        "" | "auto" if !discrete_nvidia => Mode::Off,
        _ => Mode::Apart,
    }
}

/// Whether the host's card is a discrete NVIDIA one ([`note_card`]).
static NVIDIA: AtomicBool = AtomicBool::new(false);

/// Notes the host's card when the host device is made, before any texture
/// is placed: what `auto` follows.
pub(crate) fn note_card(discrete_nvidia: bool) {
    NVIDIA.store(discrete_nvidia, Ordering::Relaxed);
}

/// The mode, read once (and said once in the log).
pub(crate) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let set = std::env::var("DILIH_POOL_SMALL").unwrap_or_default();
        let nvidia = NVIDIA.load(Ordering::Relaxed);
        let mode = parse(&set, nvidia);
        tracing::info!(
            "small textures: {} (DILIH_POOL_SMALL={}, discrete NVIDIA card: {nvidia})",
            match mode {
                Mode::Off => "at 64 KiB steps",
                Mode::Apart => "at 4 KiB steps in blocks of their own",
                Mode::Mixed => "at 4 KiB steps in any block",
            },
            match set.trim() {
                "" => "auto",
                v => v,
            }
        );
        mode
    })
}

/// The alignment a texture is first asked at: 4 KiB, or 0 (the host's
/// 64 KiB) with the mode off.
pub(super) fn first_alignment(mode: Mode) -> u64 {
    if mode == Mode::Off { 0 } else { STEP }
}

/// The kind of block a piece placed at `alignment` goes to: `Some(true)`
/// small, `Some(false)` other, `None` any block (kinds not kept apart).
pub(super) fn kind(mode: Mode, alignment: u64) -> Option<bool> {
    (mode == Mode::Apart).then_some(alignment < PAGE)
}

/// Whether a block of kind `block` (`None`: empty, or kinds not kept) takes a
/// piece of kind `piece`.
pub(super) fn fits(piece: Option<bool>, block: Option<bool>) -> bool {
    match (piece, block) {
        (Some(p), Some(b)) => p == b,
        _ => true,
    }
}

/// Live textures in card blocks placed at 4 KiB steps: how many, the bytes
/// their pieces hold, and what they would hold at 64 KiB steps (each piece
/// rounded up to 64 KiB: the least it would take).
static LIVE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A piece of `len` bytes at 4 KiB steps was taken (`made`) or given back.
pub(super) fn counted(len: u64, made: bool) {
    let by = [1, len, len.next_multiple_of(PAGE)];
    for (counter, by) in LIVE.iter().zip(by) {
        if made {
            counter.fetch_add(by, Ordering::Relaxed);
        } else {
            counter.fetch_sub(by, Ordering::Relaxed);
        }
    }
}

/// The housekeeping line's part: textures at 4 KiB steps, their MB, the MB
/// they save, the blocks of their own (`blocks`) and the mode.
pub(super) fn line(blocks: u64) -> String {
    let [n, bytes, rounded] = std::array::from_fn(|i| LIVE[i].load(Ordering::Relaxed));
    text(mode(), n, bytes, rounded, blocks)
}

fn text(mode: Mode, n: u64, bytes: u64, rounded: u64, blocks: u64) -> String {
    let mb = |b: u64| b >> 20;
    format!(
        "small textures at 4 KiB steps {n} ({} MB, at least {} MB saved against 64 KiB steps), blocks of their own {blocks} \
         (DILIH_POOL_SMALL: {})",
        mb(bytes),
        mb(rounded.saturating_sub(bytes)),
        match mode {
            Mode::Off => "64 KiB steps",
            Mode::Apart => "apart",
            Mode::Mixed => "mixed",
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only `auto` (or nothing) follows the card; `mixed` is the old
    /// placement on any card.
    #[test]
    fn auto_follows_the_card_and_other_values_do_not() {
        // The value, what it gives with a discrete NVIDIA card, and with another card.
        let cases = [
            ("0", Mode::Off, Mode::Off),
            ("auto", Mode::Apart, Mode::Off),
            ("", Mode::Apart, Mode::Off),
            (" auto ", Mode::Apart, Mode::Off),
            ("1", Mode::Apart, Mode::Apart),
            ("on", Mode::Apart, Mode::Apart),
            ("mixed", Mode::Mixed, Mode::Mixed),
        ];
        for (set, nvidia, other) in cases {
            assert_eq!(parse(set, true), nvidia, "{set:?} with a discrete NVIDIA card");
            assert_eq!(parse(set, false), other, "{set:?} with another card");
        }
    }

    #[test]
    fn kinds_are_kept_only_when_apart() {
        assert_eq!(first_alignment(Mode::Off), 0);
        assert_eq!(first_alignment(Mode::Apart), 4096);
        assert_eq!(first_alignment(Mode::Mixed), 4096);
        assert_eq!(kind(Mode::Apart, 4096), Some(true));
        assert_eq!(kind(Mode::Apart, 65536), Some(false));
        assert_eq!(kind(Mode::Mixed, 4096), None);
        assert_eq!(kind(Mode::Off, 65536), None);
        // An empty block takes either kind; a block of one kind only its own.
        for piece in [None, Some(true), Some(false)] {
            assert!(fits(piece, None));
        }
        assert!(fits(Some(true), Some(true)) && !fits(Some(true), Some(false)));
        assert!(fits(Some(false), Some(false)) && !fits(Some(false), Some(true)));
        assert!(fits(None, Some(true)) && fits(None, Some(false)));
    }

    #[test]
    fn the_line_says_what_lies_at_4_kib_and_what_it_saves() {
        // 3,000 textures of 20 KiB: 58.6 MB held, 187.5 MB at 64 KiB steps.
        let line = text(Mode::Apart, 3_000, 3_000 * (20 << 10), 3_000 * (64 << 10), 2);
        assert_eq!(
            line,
            "small textures at 4 KiB steps 3000 (58 MB, at least 128 MB saved against 64 KiB steps), blocks of their own 2 \
             (DILIH_POOL_SMALL: apart)"
        );
    }
}
