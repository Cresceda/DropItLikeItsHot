//! (`DILIH_ELSEWHERE_LOOKS=1`, live; off by default) Textures written through another view
//! are looked at every frame or two after their upload.
//!
//! A texture picked by index is uploaded when its view is written and looked at again 4, 12,
//! 40, 120 and 400 frames later ([`super::RECHECK_FRAMES`]): the title may fill its memory
//! after writing the view, with nothing to tell of it. Nearly all such fills come through
//! another address that shows the same pages (249 of the 252 "changed after its upload with
//! nothing to tell of it" lines of the owner's drives AO218, AO233 and AO238 had
//! `blocks_shown_elsewhere` over 0), and the look found them 4 to 576 frames late; until then
//! the slot shows what the memory held at the upload. A car's body textures caught so
//! (AO218 at 298.4 s: five slots, three of them one material's, 12 and 44 frames late) left
//! the body unseen while its wheels, glass and interior were drawn (the shot at 299 s).
//!
//! With the switch a texture whose pages are shown at another address is looked at 1, 1, 2,
//! 4, 8, 16, 40, 120 and 400 frames apart (592 frames in all, as the five looks' 576): a fill
//! is found a frame or two after it lands in the first 16 frames, where most were found.
//! Others keep the five looks. `DILIH_RECHECK_ON` still adds its looks after the last.
//!
//! The cost: up to four more looks of 48 KiB (whole, with `DILIH_RECHECK_ON`) per such
//! texture in its first 16 frames, and the views' lock taken once per look to ask whether
//! its pages are shown elsewhere. Line: `textures shown elsewhere looked at densely`.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::live::Switch;

static ELSEWHERE_LOOKS: Switch = Switch::new("DILIH_ELSEWHERE_LOOKS", crate::live::one);

/// The looks' distances for a texture whose pages are shown elsewhere.
const DENSE: [u64; 9] = [1, 1, 2, 4, 8, 16, 40, 120, 400];

/// Since the last line: looks scheduled on [`DENSE`].
static DENSE_LOOKS: AtomicU64 = AtomicU64::new(0);

/// `normal`, or [`DENSE`] for a texture shown elsewhere.
fn pick(dense: bool, normal: &'static [u64]) -> &'static [u64] {
    if dense { &DENSE } else { normal }
}

/// The looks' distances for a texture at `[at, at + len)`: [`DENSE`] with the switch on and
/// any of its pages shown at another address, else `normal`.
pub(super) fn schedule(at: u64, len: u64, normal: &'static [u64]) -> &'static [u64] {
    let dense = ELSEWHERE_LOOKS.on()
        && !crate::inplace::shown_elsewhere(at as usize & !0xffff, at.saturating_add(len) as usize)
            .is_empty();
    if dense {
        DENSE_LOOKS.fetch_add(1, Ordering::Relaxed);
    }
    pick(dense, normal)
}

/// The frames until the first look after an upload: `wait`, or less on [`DENSE`].
pub(super) fn first_wait(at: u64, len: u64, wait: u64, normal: &'static [u64]) -> u64 {
    wait.min(schedule(at, len, normal)[0])
}

/// For the frame lines, while the switch is on.
pub(super) fn line(frames: f64) {
    let looks = DENSE_LOOKS.swap(0, Ordering::Relaxed);
    if !ELSEWHERE_LOOKS.on() {
        return;
    }
    tracing::info!(
        target: "dilih_gpu::host",
        "textures shown elsewhere looked at densely (DILIH_ELSEWHERE_LOOKS=1) per frame: {:.1} looks scheduled 1 to 16 \
         frames apart (changes found: the \"changed after its upload\" lines, their frames_after_upload)",
        looks as f64 / frames.max(1.0),
    );
}

#[cfg(test)]
mod tests {
    use super::{DENSE, pick};

    const NORMAL: [u64; 5] = [4, 12, 40, 120, 400];

    #[test]
    fn a_texture_shown_elsewhere_is_looked_at_sooner_and_as_long() {
        assert_eq!(pick(false, &NORMAL), &NORMAL);
        let dense = pick(true, &NORMAL);
        assert_eq!(dense[0], 1);
        // Every frame or two until 16 frames after the upload.
        let mut at = 0;
        for &wait in dense.iter().take_while(|&&w| w <= 8) {
            assert!(
                wait <= at.max(1),
                "a look {wait} frames after the one at {at}"
            );
            at += wait;
        }
        assert_eq!(at, 16);
        assert!(DENSE.iter().sum::<u64>() >= NORMAL.iter().sum::<u64>());
    }

    #[test]
    fn the_dense_looks_end_as_the_five_do() {
        let mut looks = 0u8;
        let mut n = 1;
        while let Some((_, next)) = crate::requeue::next_look(&DENSE, looks, 0) {
            looks = next;
            n += 1;
        }
        assert_eq!(n, DENSE.len());
        assert_eq!(
            crate::requeue::next_look(&DENSE, looks, 600),
            Some((600, DENSE.len() as u8))
        );
    }
}
