//! (`DILIH_NOT_ZEROED=<0|1|2>`, live: read at each creation; 0 unless given; after Darner's
//! `DARNER_NOT_ZEROED`, credit Darner) Card memory made without the system's zeros where
//! the title overwrites every byte before anything reads it. 1: texture blocks and page
//! heaps (only textures the title fills are cut from them: `crate::resource`'s `fills`,
//! "what the piece held before shows in no texel") and committed textures the title fills;
//! 2: render targets and depth buffers too, which the title clears before use. Never
//! memory shaders write freely (unordered access) and never buffers.
//!
//! What it is for: making memory resident with zeros is the system's work at creation
//! (Darner: 2.4 s of a first world frame, 29k calls). It is not a memory cut: the same
//! bytes are taken. A piece of a block reused for another texture already shows the old
//! texture's bytes until uploaded, so for level 1 only fresh blocks change (from zeros to
//! whatever the card held).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{D3D12_HEAP_FLAG_CREATE_NOT_ZEROED, D3D12_HEAP_FLAGS};

static SWITCH: crate::live::Switch = crate::live::Switch::new("DILIH_NOT_ZEROED", crate::live::number);

/// Since the start: memory made without zeros, made with them (at a site that could).
static MADE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether memory of `level` (1 title-filled textures and their blocks, 2 targets and
/// depth) goes without zeros at switch value `asked`.
fn skips(level: u8, asked: u64) -> bool {
    level != 0 && asked >= u64::from(level)
}

/// `crate::host::not_resident()`, without zeros for memory of `level` when asked.
pub(crate) fn fresh(level: u8) -> D3D12_HEAP_FLAGS {
    let skip = skips(level, SWITCH.get());
    let n = MADE[usize::from(!skip)].fetch_add(1, Relaxed) + 1;
    if skip && n >= 16 && n.is_power_of_two() {
        tracing::info!(
            "card memory made without zeros (DILIH_NOT_ZEROED={}), since the start: {n} textures and blocks, {} made with zeros",
            SWITCH.get(),
            MADE[1].load(Relaxed)
        );
    }
    if skip { crate::host::not_resident() | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED } else { crate::host::not_resident() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_go_up_to_the_switch() {
        assert!(!skips(1, 0) && !skips(2, 0) && !skips(0, 2), "off, and level 0 never");
        assert!(skips(1, 1) && !skips(2, 1));
        assert!(skips(1, 2) && skips(2, 2));
    }
}
