//! (#59) The terrain's virtual texture is baked once a page: what a page write
//! samples when it is drawn stays in that page for the run.
//!
//! The tessellated terrain (`MST_DS_TerrainTransform + PS_TexturedDeferred`)
//! reads its colour from a virtual texture: a page table (256x256 R16_UINT,
//! `CS_UpdateIndirection`) into an atlas of pages the title draws when the
//! page feedback (`CS_ClearPageFeedback`, read back through the
//! `terrain_virtual_texture` ring) asks for them, with `PS_VirtualTextureWrite`,
//! then compresses (`CS_CompressBC1/BC3/BC7Mip0`) and copies
//! (`CS_CopyTile2D`). The page write picks the ground's material textures by
//! index. The title draws a page once, as on the console, where a texture is
//! there when its bytes are; here a texture picked by index is uploaded by a
//! pass with a budget a frame, and while the world loads that pass meets
//! 13,000-20,000 slots at once (70% save, runs D64-B6: 15,000-19,000 of them
//! "waiting for their memory"). A page drawn before its materials were up
//! read null or stand-in slots and was baked black, for the run: the road and
//! the ground black in patches with page-shaped, blocky edges (D73, B2), the
//! kerbs and props on it lit, in about three runs of four (D64, D67, D68, D70,
//! D74, S2, R2, B6; normal in D66, B3-decode, B5). Not the pipelines: R2 and
//! B6 ran from the pipeline library with no draw dropped for a compile and
//! were black too.
//!
//! The ped decoration bake had the same fault and its fix (`crate::draw`,
//! `is_bake_draw`: the textures picked by index uploaded synchronously before
//! the draw). The page write is that kind of draw too:
//! [`bakes`] says so for a pipeline whose pixel stage is
//! `PS_VirtualTextureWrite_*`. `DILIH_VT_BAKE=0`: not, as before.
//!
//! Always counted, whatever the switch: page writes drawn, and of them those
//! the pass ahead of them uploaded textures for (with the switch off: those
//! drawn while slots were due, which the switch would have uploaded first) -
//! the line "terrain virtual-texture page writes" names the culprit in a run.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The page write's pixel program, as its container names it
/// (`PS_VirtualTextureWrite_e6ebb353_Wrapped`).
const NAME: &[u8] = b"PS_VirtualTextureWrite_";

/// Whether the shader of stage `stage` with container `bytes` is the terrain
/// virtual texture's page write: a pixel program named
/// `PS_VirtualTextureWrite_` and eight hex digits.
pub(crate) fn is_page_write(stage: &str, bytes: &[u8]) -> bool {
    stage == "pixel"
        && bytes.windows(NAME.len() + 9).any(|w| {
            w.starts_with(NAME)
                && w[NAME.len()..NAME.len() + 8]
                    .iter()
                    .all(u8::is_ascii_hexdigit)
                && w[NAME.len() + 8] == b'_'
        })
}

/// `DILIH_VT_BAKE` (on unless `0`).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::default_on("DILIH_VT_BAKE"))
}

/// Whether a draw with these stages' page-write flags is baked like the
/// decoration bake: one of them is the page write and the switch is on.
pub(crate) fn bakes(page_writes: impl IntoIterator<Item = bool>, on: bool) -> bool {
    on && page_writes.into_iter().any(|w| w)
}

/// Since the start: page writes drawn; of them drawn while textures picked
/// by index were due (the slots due at the last pass); textures the pass
/// ahead of them uploaded; page writes it uploaded any for.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A page write is being drawn; `due` the slots due at the last pass.
/// Returns how many have been drawn since the start, this one with them.
pub(crate) fn drawn(due: u64) -> u64 {
    if due > 0 {
        COUNTS[1].fetch_add(1, Relaxed);
    }
    COUNTS[0].fetch_add(1, Relaxed) + 1
}

/// The pass ahead of a page write uploaded `n` textures.
pub(crate) fn served(n: u64) {
    if n > 0 {
        COUNTS[2].fetch_add(n, Relaxed);
        COUNTS[3].fetch_add(1, Relaxed);
    }
}

/// The counts since the start ([`COUNTS`]).
pub(crate) fn counts() -> [u64; 4] {
    COUNTS.each_ref().map(|c| c.load(Relaxed))
}

/// The line for the counts, if any page write was drawn.
pub(crate) fn line(counts: [u64; 4], on: bool) -> Option<String> {
    let [drawn, due, uploaded, rescued] = counts;
    (drawn > 0).then(|| {
        if on {
            format!(
                "terrain virtual-texture page writes since the start: {drawn}, {due} of them drawn while textures picked by index were due; \
                 the pass ahead of them uploaded {uploaded} textures for {rescued} of them (DILIH_VT_BAKE=0: none, those pages baked from what was there)"
            )
        } else {
            format!(
                "terrain virtual-texture page writes since the start: {drawn}, {due} of them drawn while textures picked by index were due: \
                 those pages may be baked black for the run (DILIH_VT_BAKE is 0)"
            )
        }
    })
}

/// Says the line every power of two page writes (and the first).
pub(crate) fn say() {
    let counts = counts();
    if counts[0].is_power_of_two()
        && let Some(line) = line(counts, on())
    {
        tracing::info!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_write_is_found_by_its_name() {
        assert!(is_page_write(
            "pixel",
            b"\0..PS_VirtualTextureWrite_e6ebb353_Wrapped\0"
        ));
        assert!(is_page_write("pixel", b"PS_VirtualTextureWrite_0123abcd_"));
        // Not another stage, not another program, not a short or odd hash.
        assert!(!is_page_write(
            "vertex",
            b"PS_VirtualTextureWrite_e6ebb353_Wrapped"
        ));
        assert!(!is_page_write(
            "compute",
            b"PS_VirtualTextureWrite_e6ebb353_Wrapped"
        ));
        assert!(!is_page_write(
            "pixel",
            b"PS_TexturedDeferred_11edf958_Wrapped"
        ));
        assert!(!is_page_write(
            "pixel",
            b"PS_VirtualTextureWrite_e6ebb35_Wrapped"
        ));
        assert!(!is_page_write(
            "pixel",
            b"PS_VirtualTextureWrite_e6ebb35z_Wrapped"
        ));
        assert!(!is_page_write("pixel", b"PS_VirtualTextureWrite_e6ebb353"));
        assert!(!is_page_write("pixel", b""));
    }

    #[test]
    fn a_page_write_bakes_with_the_switch_alone() {
        assert!(bakes([false, true], true));
        assert!(!bakes([false, true], false));
        assert!(!bakes([false, false], true));
        assert!(!bakes([], true));
    }

    #[test]
    fn the_line_names_the_page_writes_drawn_early() {
        assert_eq!(line([0, 0, 0, 0], true), None);
        let on = line([8, 3, 120, 2], true).unwrap();
        assert!(
            on.contains("page writes since the start: 8, 3 of them"),
            "{on}"
        );
        assert!(on.contains("uploaded 120 textures for 2 of them"), "{on}");
        let off = line([4, 4, 0, 0], false).unwrap();
        assert!(
            off.contains("4, 4 of them") && off.contains("baked black"),
            "{off}"
        );
    }

    #[test]
    fn counts_add_up() {
        let before = counts();
        drawn(0);
        drawn(5);
        served(0);
        served(7);
        let after = counts();
        // (Other tests may count at the same time: at least these.)
        assert!(after[0] >= before[0] + 2);
        assert!(after[1] > before[1]);
        assert!(after[2] >= before[2] + 7);
        assert!(after[3] > before[3]);
    }
}
