//! Placed views' shapes and the table entries of views without a resource, kept bounded
//! (after trustno1 4eead67 / 144aca0 / 89fd936, via OP-lite c14ec06 and HotScarlett).
//!
//! - `DILIH_PLACED_PAD_IGNORE` (live; off unless `1`; `verify`): a placed view's resource
//!   description loses its filler words (1 and 13) and its view description the words its
//!   dimension does not use (the title leaves its stack there), so the same view written with
//!   other garbage is one shape, not a new one each time. The 4,194,304 shapes ([`super::SHAPES`])
//!   never go; once they are full every new placed view is a table entry, and those were kept for
//!   the run (16.7 GB after 70 minutes on trustno1's runs, frame rate halved after ~40).
//!   `verify`: the words are kept as before; the views that would have changed are counted.
//! - `DILIH_OWNERLESS_VIEWS_MOST=<n>` (live; unset or 0: all kept, as before): at most `n`
//!   table entries of views no resource releases (constant buffer and placed views that did not
//!   fit a record). The oldest go stale, as a released resource's views do.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const OFF: u64 = 0;
const ON: u64 = 1;
const VERIFY: u64 = 2;

static MODE: crate::live::Switch = crate::live::Switch::new("DILIH_PLACED_PAD_IGNORE", mode_of);

/// Read for each new table entry of a view without a resource.
static MOST: crate::live::Switch =
    crate::live::Switch::new("DILIH_OWNERLESS_VIEWS_MOST", crate::live::number);

fn mode_of(text: Option<&str>) -> u64 {
    match text.map(str::trim) {
        Some("1") => ON,
        Some("verify") => VERIFY,
        _ => OFF,
    }
}

/// [`MOST`]'s value (0: no cap).
pub(super) fn most() -> usize {
    MOST.get() as usize
}

/// Since the start: 0 placed views with words left out (on), 1 that would have been (verify);
/// 2 placed views made table entries because the shapes were full, 3 because the address lay
/// past 1 TiB; 4 ownerless entries made, 5 freed by the cap.
pub(super) static N: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
pub(super) const FULL: usize = 2;
pub(super) const FAR: usize = 3;
pub(super) const MADE: usize = 4;
pub(super) const FREED: usize = 5;

/// A placed view's words as the switch has them.
pub(super) fn words(
    unordered: bool,
    resource: [u32; 14],
    desc: [u32; 16],
) -> ([u32; 14], [u32; 16]) {
    words_in(MODE.get(), unordered, resource, desc)
}

fn words_in(
    mode: u64,
    unordered: bool,
    resource: [u32; 14],
    desc: [u32; 16],
) -> ([u32; 14], [u32; 16]) {
    if mode == OFF {
        return (resource, desc);
    }
    let kept = (resource_words(resource), view_words(desc, unordered));
    if kept == (resource, desc) {
        return kept;
    }
    if mode == VERIFY {
        N[1].fetch_add(1, Relaxed);
        return (resource, desc);
    }
    N[0].fetch_add(1, Relaxed);
    kept
}

/// The resource description without its filler: word 1 (after the dimension) and 13 (the end),
/// as `crate::resource::texture_at` keys placed textures (trustno1 4eead67).
fn resource_words(mut r: [u32; 14]) -> [u32; 14] {
    r[1] = 0;
    r[13] = 0;
    r
}

/// The view description with the words its kind does not use zeroed (trustno1 144aca0). Words
/// 0..10 are the PC's description: for a shader resource view the format, the dimension, the
/// component mapping, a word of padding and the union's six words; for an unordered access
/// view the format, the dimension and the union's eight. Each dimension uses only the union's
/// head. Words 10 and on (the address, the console's fields) are kept; an unknown dimension
/// keeps all.
fn view_words(mut d: [u32; 16], unordered: bool) -> [u32; 16] {
    let (start, used) = if unordered {
        // D3D12_UAV_DIMENSION: unknown, buffer, 1D, 1D array, 2D, 2D array, 2D MS, 2D MS array, 3D.
        const USED: [usize; 9] = [0, 7, 1, 3, 2, 4, 0, 2, 3];
        (2, USED.get(d[1] as usize).copied())
    } else {
        // D3D12_SRV_DIMENSION: unknown, buffer, 1D, 1D array, 2D, 2D array, 2D MS, 2D MS array,
        // 3D, cube, cube array, acceleration structure.
        const USED: [usize; 12] = [0, 5, 3, 5, 4, 6, 0, 2, 3, 3, 5, 2];
        (4, USED.get(d[1] as usize).copied())
    };
    if let Some(used) = used.filter(|_| d[1] != 0) {
        if !unordered {
            d[3] = 0;
        }
        d[start + used..10].fill(0);
    }
    d
}

/// For the frame lines: shapes kept and what fell back to table entries (totals since the start).
pub(crate) fn line() {
    let (shapes, kept) = {
        let views = super::views_read();
        (views.shapes.len() as u64, views.ownerless.len() as u64)
    };
    let n: [u64; 6] = std::array::from_fn(|i| N[i].load(Relaxed));
    tracing::info!(target: "dilih_gpu::host", "{}", line_text(MODE.get(), MOST.get(), shapes, kept, n));
}

fn line_text(mode: u64, most: u64, shapes: u64, kept: u64, n: [u64; 6]) -> String {
    format!(
        "placed view shapes kept: {shapes} of {} (full: new placed views become table entries); since the start, \
         placed views made table entries: {} with the shapes full, {} past 1 TiB; words left out of {} placed views \
         (DILIH_PLACED_PAD_IGNORE={}: live), {} would have been (verify); table entries of views without a resource \
         (DILIH_OWNERLESS_VIEWS_MOST={most}, 0: all kept): {} made, {} freed by the cap, {kept} kept now",
        super::SHAPES,
        n[FULL],
        n[FAR],
        n[0],
        match mode {
            ON => "1",
            VERIFY => "verify",
            _ => "0",
        },
        n[1],
        n[MADE],
        n[FREED],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_reads_off_on_and_verify() {
        assert_eq!(mode_of(None), OFF);
        assert_eq!(mode_of(Some("0")), OFF);
        assert_eq!(mode_of(Some(" 1")), ON);
        assert_eq!(mode_of(Some("verify")), VERIFY);
    }

    #[test]
    fn filler_and_unused_words_are_left_out() {
        let resource: [u32; 14] = std::array::from_fn(|k| 100 + k as u32);
        // A 2D texture view: format, dimension 4, mapping, padding, then 4 used words of 6.
        let mut srv: [u32; 16] = std::array::from_fn(|k| 200 + k as u32);
        srv[1] = 4;
        let (r, d) = words_in(ON, false, resource, srv);
        assert_eq!((r[0], r[1], r[2], r[12], r[13]), (100, 0, 102, 112, 0));
        assert_eq!(&d[..3], &srv[..3]);
        assert_eq!(d[3], 0, "padding");
        assert_eq!(&d[4..8], &srv[4..8]);
        assert_eq!(&d[8..10], &[0, 0], "unused");
        assert_eq!(&d[10..], &srv[10..], "address and console words kept");
        // Two writes of one view that differ only in garbage: one shape.
        let mut other = srv;
        (other[3], other[9]) = (7, 9);
        let mut other_r = resource;
        other_r[13] = 5;
        assert_eq!(words_in(ON, false, other_r, other), (r, d));
        // A buffer UAV uses 7 of the union's 8 words (2..9).
        let mut uav = srv;
        uav[1] = 1;
        let (_, d) = words_in(ON, true, resource, uav);
        assert_eq!(&d[..9], &uav[..9]);
        assert_eq!(d[9], 0);
        // An unknown or out-of-range dimension keeps every view word.
        for dim in [0, 40] {
            let mut odd = srv;
            odd[1] = dim;
            assert_eq!(words_in(ON, false, resource, odd).1, odd);
        }
    }

    #[test]
    fn off_and_verify_keep_the_words_and_verify_counts() {
        let resource = [3u32; 14];
        let mut desc = [5u32; 16];
        desc[1] = 4;
        assert_eq!(words_in(OFF, false, resource, desc), (resource, desc));
        let before = N[1].load(Relaxed);
        assert_eq!(words_in(VERIFY, false, resource, desc), (resource, desc));
        assert!(N[1].load(Relaxed) > before);
    }

    #[test]
    fn the_line_names_the_switches() {
        let text = line_text(ON, 1 << 20, 4_194_304, 12, [1, 2, 3, 4, 5, 6]);
        assert!(
            text.starts_with("placed view shapes kept: 4194304 of 4194304"),
            "{text}"
        );
        assert!(text.contains("3 with the shapes full, 4 past 1 TiB; words left out of 1 placed views (DILIH_PLACED_PAD_IGNORE=1"), "{text}");
        assert!(text.ends_with("(DILIH_OWNERLESS_VIEWS_MOST=1048576, 0: all kept): 5 made, 6 freed by the cap, 12 kept now"), "{text}");
    }
}
