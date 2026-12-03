//! A texture the host wrote by a copy or resolve keeps its host copy: it is
//! never replaced by one with more levels, and it holds every level from
//! before the first such write (`DILIH_HOST_WRITTEN_WHOLE`, on; `=0` as before).
//!
//! Runs AO15a, AO15b and AO16 (ray tracing off too): the main character's arms
//! black (his arm hair still drawn over them) after the title's idle camera
//! (letterboxed shots from afar when the pad is left alone), for the rest of
//! the run; skin coloured before it. The title bakes a character's skin and
//! decorations and copies the result into block-compressed textures (256x256
//! BC1/BC3/BC7) the skin samples; title memory never holds those texels, the
//! copy writes them on the card (the console's copy does). It baked again
//! when the idle camera began (AO16 at 152 s, AO15a at 04:41:26: the "upload of
//! a texture the host wrote after its list was recorded left out" lines).
//!
//! With `DILIH_HELD_LEVELS` (on) a placed texture's host copy holds the levels
//! from the first one its views show (`crate::resource::want_level`). Seen from
//! afar, the baked texture's host copy began at a smaller level; when the
//! camera came close, a view of its first level replaced that copy with one of
//! every level, made at the next use and filled from title memory, which an
//! upload of a host-written texture never reads (`crate::texture::upload_from`)
//! and which holds nothing there: the skin sampled an empty texture. (The idle
//! sweeps already keep host-written copies; this replacement did not.)
//!
//! - [`keep`]: `want_level` leaves a host-written texture's copy as it is.
//! - [`whole_first`]: before the host first writes a texture by a copy or
//!   resolve, its copy is made with every level, so the write lands in all of
//!   them and nothing replaces it later.
//!
//! A line says the first of each and every power of two of them.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// `DILIH_HOST_WRITTEN_WHOLE` (on unless `0`).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_HOST_WRITTEN_WHOLE"))
}

/// Whether a host copy is kept when a view asks for more levels than it
/// holds: with the switch `on`, when the host wrote the texture.
pub(crate) fn kept_for(on: bool, host_wrote: bool) -> bool {
    on && host_wrote
}

/// Whether a copy's or resolve's destination is grown to every level before
/// the host writes it: with the switch `on`, before its first such write
/// (after it, [`kept_for`] holds and the copy keeps what was written).
pub(crate) fn grown_for(on: bool, host_wrote: bool) -> bool {
    on && !host_wrote
}

/// Since the start: host-written copies kept against a view's level; copy
/// destinations grown to every level before their first host write.
static COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `crate::resource::want_level` would replace `this`'s host copy (`base`
/// its first level) by one from level `first`: whether it is kept instead.
#[cfg(windows)]
pub(crate) fn keep(this: crate::object::This, base: u32, first: u32) -> bool {
    if !kept_for(on(), crate::texture::host_wrote(this as usize)) {
        return false;
    }
    let n = COUNTS[0].fetch_add(1, Relaxed) + 1;
    if n.is_power_of_two() {
        let kind = crate::resource::texture_kind(this);
        tracing::info!(
            ?this,
            ?kind,
            base,
            first,
            kept = n,
            grown_before_first_write = COUNTS[1].load(Relaxed),
            "a host copy the host wrote by a copy kept, not replaced by one with more levels from title memory, which holds none of it (DILIH_HOST_WRITTEN_WHOLE)"
        );
    }
    true
}

/// The host is about to write `dst` by a copy or resolve: before its first
/// such write, its host copy is asked for every level.
#[cfg(windows)]
pub(crate) fn whole_first(dst: crate::object::This) {
    if !grown_for(on(), crate::texture::host_wrote(dst as usize)) {
        return;
    }
    if crate::resource::want_level(dst, 0) {
        let n = COUNTS[1].fetch_add(1, Relaxed) + 1;
        if n.is_power_of_two() {
            let kind = crate::resource::texture_kind(dst);
            tracing::info!(
                ?dst,
                ?kind,
                grown = n,
                "a texture's host copy holds every level before the host first writes it by a copy (DILIH_HOST_WRITTEN_WHOLE)"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_written_copy_is_kept_with_the_switch() {
        assert!(kept_for(true, true));
        assert!(!kept_for(true, false));
        assert!(!kept_for(false, true));
        assert!(!kept_for(false, false));
    }

    #[test]
    fn a_destination_grows_only_before_its_first_host_write() {
        assert!(grown_for(true, false));
        assert!(!grown_for(true, true));
        assert!(!grown_for(false, false));
        assert!(!grown_for(false, true));
    }

    #[test]
    fn keep_and_grow_never_both_apply() {
        for on in [false, true] {
            for wrote in [false, true] {
                assert!(!(kept_for(on, wrote) && grown_for(on, wrote)));
            }
        }
    }
}
