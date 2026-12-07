//! The settings menu's panel (F10, `larp_hle::settings`), in the DILIH look:
//! a header with the drop mark, a rail of pages on the left, the page's
//! rows (label, tags, a value between arrows), a description of the
//! selected row, and a bar of the pad's prompts at the bottom.
//!
//! Laid out in units of a 1600 x 900 frame (the mockup's), scaled to the
//! output by the smaller of its width / 1600 and height / 900, so the panel
//! covers the same part of a 1080p, 1440p or 4K picture and its text is
//! rasterised at the size it is shown at.

use super::draw::{ASH, BONE, DIVIDER, EMBER, GRAPHITE, PINK, Picture, SOFT, mark};
use super::text::{self, Face};

/// The rows a page shows at once; it scrolls past them.
pub const VISIBLE_ROWS: usize = 6;

/// A mark after a row's label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tag {
    /// A change takes effect at the next start.
    Restart,
    /// The title reads it; its effect on this host is not known.
    Untested,
    /// A variable of the environment fixes it.
    Env,
}

/// One row of a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuRow {
    pub label: String,
    pub tags: Vec<Tag>,
    pub value: String,
    /// The value can be stepped (arrows shown).
    pub arrows: bool,
}

/// The pad whose prompts the bar shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pad {
    Xbox,
    PlayStation,
}

/// The menu as it stands, for [`super::show_menu`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Menu {
    /// "SETTINGS · <version>" in the header.
    pub version: String,
    pub pages: Vec<String>,
    pub page: usize,
    pub title: String,
    pub hint: String,
    pub rows: Vec<MenuRow>,
    pub selected: usize,
    /// The first row shown.
    pub top: usize,
    /// The selected row's value is being chosen (shown in ember, prompts to set or cancel).
    pub editing: bool,
    pub about_title: String,
    pub about: String,
    /// A line under the description: when a change takes effect, how it stands.
    pub status: String,
    /// The status line is a warning (heat pink).
    pub warn: bool,
    pub pad: Pad,
}

/// The panel's size in the frame's units, and its cut corners.
const W: f32 = 1040.0;
const H: f32 = 640.0;
const CUT: f32 = 22.0;
const HEADER: f32 = 72.0;
const PROMPTS_TOP: f32 = 588.0;
const RAIL: f32 = 236.0;
const TAB_TOP: f32 = HEADER + 14.0;
const TAB_H: f32 = 48.0;
const ROWS_TOP: f32 = 132.0;
const ROW_H: f32 = 48.0;
const ROW_LEFT: f32 = RAIL + 17.0;
const ROW_RIGHT: f32 = W - 16.0;
const VALUE_W: f32 = 190.0;
const ARROW_W: f32 = 44.0;
const DESC_TOP: f32 = ROWS_TOP + ROW_H * VISIBLE_ROWS as f32 + 8.0;
const ABOUT_LINES: usize = 4;
/// The panel's graphite is this opaque (the mockup's rgba(18, 16, 20, .92)).
const OPACITY: f32 = 0.92;

/// Where the menu's panel goes on an output, in its pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Geometry {
    /// Pixels of the output for one of the frame's units.
    pub(crate) scale: f32,
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// The corners' cut, pixels.
    pub(crate) cut: f32,
}

/// The menu's panel on an output `width` x `height`, in its middle.
pub(crate) fn geometry(width: u32, height: u32) -> Geometry {
    let scale = (width as f32 / 1600.0).min(height as f32 / 900.0);
    let (w, h) = (((W * scale).round() as u32).min(width), ((H * scale).round() as u32).min(height));
    Geometry { scale, x: (width - w) / 2, y: (height - h) / 2, width: w, height: h, cut: CUT * scale }
}

/// The box of row `slot` (0 the first shown) in the frame's units: left, top, right, bottom.
pub(crate) fn row_box(slot: usize) -> [f32; 4] {
    let top = ROWS_TOP + slot as f32 * ROW_H;
    [ROW_LEFT, top, ROW_RIGHT, top + ROW_H]
}

/// The box of page `i`'s tab in the rail, in the frame's units.
pub(crate) fn tab_box(i: usize) -> [f32; 4] {
    let top = TAB_TOP + i as f32 * TAB_H;
    [0.0, top, RAIL, top + TAB_H]
}

/// The panel for `menu` on an output `width` x `height`; `None` without fonts.
pub(crate) fn raster(menu: &Menu, width: u32, height: u32) -> Option<Picture> {
    if !text::ready() {
        return None;
    }
    let g = geometry(width, height);
    let s = g.scale;
    let mut p = Picture::filled(g.width, g.height, GRAPHITE, OPACITY);
    let px = |v: f32| v * s;
    let line = s.round().max(1.0);
    // Text set in the middle of a box's height, from its capital's height.
    let mid = |face: Face, size: f32, top: f32, bottom: f32| px((top + bottom) / 2.0) + text::cap(face, px(size)) / 2.0;

    // Header: the mark, "dilih", SETTINGS · version, and F10 to close.
    let (outer, hollow) = mark();
    let at = |pts: &[(f32, f32)]| pts.iter().map(|&(x, y)| (px(28.0 + x), px(20.0 + y))).collect::<Vec<_>>();
    p.polygon(&at(&outer), EMBER, 1.0);
    p.polygon(&at(&hollow), GRAPHITE, 1.0);
    let base = mid(Face::Title, 26.0, 0.0, HEADER);
    let end = p.text(Face::Title, px(26.0), px(68.0), base, "dilih", BONE, 0.02);
    let small = mid(Face::Title, 13.0, 0.0, HEADER);
    p.text(Face::Title, px(13.0), end + px(14.0), small, &format!("SETTINGS \u{b7} {}", menu.version).to_uppercase(), ASH, 0.14);
    let close = "F10 to close";
    let cw = text::width(Face::Body, px(13.0), close, 0.0);
    p.text(Face::Body, px(13.0), px(W - 28.0) - cw, mid(Face::Body, 13.0, 0.0, HEADER), close, ASH, 0.0);
    p.fill(0.0, px(HEADER), g.width as f32, px(HEADER) + line, DIVIDER, 1.0);

    // The rail of pages.
    p.fill(px(RAIL), px(HEADER), px(RAIL) + line, px(PROMPTS_TOP), DIVIDER, 1.0);
    for (i, name) in menu.pages.iter().enumerate() {
        let [l, t, r, b] = tab_box(i);
        let on = i == menu.page;
        if on {
            p.fill(px(l), px(t), px(r), px(b), EMBER, 0.12);
            p.fill(px(l), px(t), px(l + 3.0), px(b), EMBER, 1.0);
        }
        let label = text::fit(Face::Title, px(15.0), &name.to_uppercase(), 0.06, px(RAIL - 30.0));
        p.text(Face::Title, px(15.0), px(l + 25.0), mid(Face::Title, 15.0, t, b), &label, if on { BONE } else { ASH }, 0.06);
    }

    // The page's title and hint.
    let title_base = px(118.0);
    let end = p.text(Face::Title, px(28.0), px(RAIL + 28.0), title_base, &menu.title, BONE, 0.02);
    let hint = text::fit(Face::Body, px(13.0), &menu.hint, 0.0, px(W - 28.0) - end - px(12.0));
    p.text(Face::Body, px(13.0), end + px(12.0), title_base, &hint, ASH, 0.0);

    // The rows shown.
    for slot in 0..VISIBLE_ROWS {
        let i = menu.top + slot;
        let Some(row) = menu.rows.get(i) else { break };
        let [l, t, r, b] = row_box(slot);
        let on = i == menu.selected;
        if on {
            p.fill(px(l), px(t), px(r), px(b), EMBER, 0.10);
            p.fill(px(l), px(t), px(l + 3.0), px(b), EMBER, 1.0);
        }
        let value_right = r - 12.0 - ARROW_W;
        let value_left = value_right - VALUE_W;
        // The label, then its tags, as far as the value's arrow.
        let room = px(value_left - ARROW_W - 8.0);
        let label = text::fit(Face::Body, px(16.0), &row.label, 0.0, room - px(l + 15.0));
        let mut x = p.text(Face::Body, px(16.0), px(l + 15.0), mid(Face::Body, 16.0, t, b), &label, BONE, 0.0);
        for tag in &row.tags {
            let (word, colour) = match tag {
                Tag::Restart => ("RESTART", PINK),
                Tag::Untested => ("UNTESTED", ASH),
                Tag::Env => ("ENV", ASH),
            };
            let tw = text::width(Face::Title, px(11.0), word, 0.06);
            let (bx0, bx1) = (x + px(10.0), x + px(10.0) + tw + px(12.0));
            if bx1 > room {
                break;
            }
            let (by0, by1) = (px((t + b) / 2.0 - 10.0), px((t + b) / 2.0 + 10.0));
            p.fill(bx0, by0, bx1, by0 + line, colour, 1.0);
            p.fill(bx0, by1 - line, bx1, by1, colour, 1.0);
            p.fill(bx0, by0, bx0 + line, by1, colour, 1.0);
            p.fill(bx1 - line, by0, bx1, by1, colour, 1.0);
            p.text(Face::Title, px(11.0), bx0 + px(6.0), mid(Face::Title, 11.0, t, b), word, colour, 0.06);
            x = bx1;
        }
        // ◀ value ▶
        let editing = on && menu.editing;
        let colour = if !row.arrows { ASH } else if editing { EMBER } else { BONE };
        let value = text::fit(Face::Title, px(16.0), &row.value, 0.0, px(VALUE_W - 8.0));
        let vw = text::width(Face::Title, px(16.0), &value, 0.0);
        p.text(Face::Title, px(16.0), px((value_left + value_right) / 2.0) - vw / 2.0, mid(Face::Title, 16.0, t, b), &value, colour, 0.0);
        if row.arrows {
            let cy = (t + b) / 2.0;
            let arrow = |cx: f32, dir: f32| vec![(px(cx - 5.0 * dir), px(cy - 7.0)), (px(cx + 6.0 * dir), px(cy)), (px(cx - 5.0 * dir), px(cy + 7.0))];
            p.polygon(&arrow(value_left - ARROW_W / 2.0, -1.0), EMBER, 1.0);
            p.polygon(&arrow(value_right + ARROW_W / 2.0, 1.0), EMBER, 1.0);
            if editing {
                p.fill(px(value_left + 20.0), px(b - 9.0), px(value_right - 20.0), px(b - 9.0) + line * 2.0, EMBER, 1.0);
            }
        }
    }
    // More rows above or below: small ember arrows at the list's right.
    let tri = |cx: f32, cy: f32, up: bool| {
        let d = if up { -1.0 } else { 1.0 };
        vec![(px(cx - 5.0), px(cy - 3.0 * d)), (px(cx + 5.0), px(cy - 3.0 * d)), (px(cx), px(cy + 4.0 * d))]
    };
    if menu.top > 0 {
        p.polygon(&tri(W - 8.0, ROWS_TOP + 8.0, true), EMBER, 1.0);
    }
    if menu.top + VISIBLE_ROWS < menu.rows.len() {
        p.polygon(&tri(W - 8.0, DESC_TOP - 16.0, false), EMBER, 1.0);
    }

    // The description of the selected row.
    let (dl, dr) = (RAIL + 28.0, W - 28.0);
    p.fill(px(dl), px(DESC_TOP), px(dr), px(DESC_TOP) + line, DIVIDER, 1.0);
    let mut base = px(DESC_TOP + 30.0);
    let head = text::fit(Face::Title, px(13.0), &menu.about_title.to_uppercase(), 0.12, px(dr - dl));
    p.text(Face::Title, px(13.0), px(dl), base, &head, EMBER, 0.12);
    for l in text::wrap(Face::Body, px(14.0), &menu.about, px(dr - dl), ABOUT_LINES) {
        base += px(21.0);
        p.text(Face::Body, px(14.0), px(dl), base, &l, SOFT, 0.0);
    }
    if !menu.status.is_empty() {
        let status = text::fit(Face::Body, px(13.0), &menu.status, 0.0, px(dr - dl));
        p.text(Face::Body, px(13.0), px(dl), px(PROMPTS_TOP - 14.0), &status, if menu.warn { PINK } else { ASH }, 0.0);
    }

    // The prompts.
    p.fill(0.0, px(PROMPTS_TOP), g.width as f32, px(PROMPTS_TOP) + line, DIVIDER, 1.0);
    let cy = (PROMPTS_TOP + H) / 2.0;
    let ps = menu.pad == Pad::PlayStation;
    let prompts: Vec<(Key, &str)> = if menu.editing {
        vec![(Key::Arrows, "Choose"), (if ps { Key::Cross } else { Key::Text("A") }, "Set"), (if ps { Key::Circle } else { Key::Text("B") }, "Cancel")]
    } else {
        vec![
            (if ps { Key::Cross } else { Key::Text("A") }, "Change"),
            (if ps { Key::Circle } else { Key::Text("B") }, "Close"),
            (Key::Text(if ps { "L1/R1" } else { "LB/RB" }), "Pages"),
            (if ps { Key::Triangle } else { Key::Text("Y") }, "Default"),
        ]
    };
    let mut x = 28.0;
    for (key, does) in prompts {
        let kw = match key {
            Key::Text(t) => (text::width(Face::Title, px(12.0), t, 0.0) / s + 12.0).max(26.0),
            Key::Arrows => 40.0,
            _ => 26.0,
        };
        let (k0, k1, t, b) = (px(x), px(x + kw), px(cy - 13.0), px(cy + 13.0));
        p.fill(k0, t, k1, t + line, EMBER, 1.0);
        p.fill(k0, b - line, k1, b, EMBER, 1.0);
        p.fill(k0, t, k0 + line, b, EMBER, 1.0);
        p.fill(k1 - line, t, k1, b, EMBER, 1.0);
        let kc = x + kw / 2.0;
        match key {
            Key::Text(t) => {
                let tw = text::width(Face::Title, px(12.0), t, 0.0);
                p.text(Face::Title, px(12.0), px(kc) - tw / 2.0, mid(Face::Title, 12.0, cy - 13.0, cy + 13.0), t, EMBER, 0.0);
            }
            Key::Arrows => {
                for (cx, d) in [(kc - 8.0, -1.0), (kc + 8.0, 1.0)] {
                    p.polygon(&[(px(cx - 4.0 * d), px(cy - 6.0)), (px(cx + 5.0 * d), px(cy)), (px(cx - 4.0 * d), px(cy + 6.0))], EMBER, 1.0);
                }
            }
            Key::Cross => {
                for d in [1.0f32, -1.0] {
                    let (a, w) = (6.0, 1.1);
                    p.polygon(
                        &[(px(kc - a - w), px(cy - a * d + w * d)), (px(kc - a + w), px(cy - a * d - w * d)), (px(kc + a + w), px(cy + a * d - w * d)), (px(kc + a - w), px(cy + a * d + w * d))],
                        EMBER,
                        1.0,
                    );
                }
            }
            Key::Circle => {
                let (cx, cyy) = (px(kc), px(cy));
                let (r0, r1) = (px(4.6), px(6.8));
                p.shape([cx - r1, cyy - r1, cx + r1, cyy + r1], EMBER, 1.0, |x, y| {
                    let d = ((x - cx).powi(2) + (y - cyy).powi(2)).sqrt();
                    d >= r0 && d <= r1
                });
            }
            Key::Triangle => {
                let outer = [(px(kc), px(cy - 7.0)), (px(kc + 7.5), px(cy + 5.5)), (px(kc - 7.5), px(cy + 5.5))];
                let inner = [(px(kc), px(cy - 3.2)), (px(kc + 4.3), px(cy + 3.6)), (px(kc - 4.3), px(cy + 3.6))];
                p.polygon(&outer, EMBER, 1.0);
                p.polygon(&inner, GRAPHITE, OPACITY);
            }
        }
        let end = p.text(Face::Body, px(13.0), px(x + kw + 8.0), mid(Face::Body, 13.0, cy - 13.0, cy + 13.0), does, SOFT, 0.0);
        x = end / s + 22.0;
    }
    let keys = "Keys: arrows \u{b7} Enter \u{b7} Esc \u{b7} PgUp/PgDn \u{b7} Del";
    let kw = text::width(Face::Body, px(12.0), keys, 0.0);
    if px(W - 28.0) - kw > px(x) {
        p.text(Face::Body, px(12.0), px(W - 28.0) - kw, mid(Face::Body, 12.0, cy - 13.0, cy + 13.0), keys, ASH, 0.0);
    }

    p.cut_corners(g.cut);
    Some(p)
}

/// What a prompt's key box holds.
#[derive(Clone, Copy)]
enum Key {
    Text(&'static str),
    Arrows,
    Cross,
    Circle,
    Triangle,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panel_scales_with_the_output_and_stays_in_the_middle() {
        let g = geometry(1920, 1080);
        assert_eq!((g.scale, g.x, g.y, g.width, g.height), (1.2, 336, 156, 1248, 768));
        let g = geometry(2560, 1440);
        assert_eq!((g.scale, g.x, g.y, g.width, g.height), (1.6, 448, 208, 1664, 1024));
        assert!((g.cut - 35.2).abs() < 1e-3);
        let g = geometry(3840, 2160);
        assert_eq!((g.scale, g.x, g.y, g.width, g.height), (2.4, 672, 312, 2496, 1536));
        // An ultrawide output: scaled by its height, centred across.
        let g = geometry(3440, 1440);
        assert_eq!((g.scale, g.width, g.height, g.x), (1.6, 1664, 1024, 888));
    }

    #[test]
    fn rows_tabs_and_description_fit_between_the_header_and_the_prompts() {
        assert!(tab_box(0)[1] >= HEADER && tab_box(7)[3] <= PROMPTS_TOP, "eight pages fit the rail");
        assert!(row_box(0)[1] > 118.0, "the first row is under the page's title");
        assert!(row_box(VISIBLE_ROWS - 1)[3] < DESC_TOP);
        // The description: a heading, ABOUT_LINES lines of 21 and the status line above the prompts.
        assert!(DESC_TOP + 30.0 + 21.0 * ABOUT_LINES as f32 + 8.0 < PROMPTS_TOP - 14.0 - 4.0);
        // At each output the row boxes land on the same pixels per unit.
        for (w, h) in [(1920, 1080), (2560, 1440), (3840, 2160)] {
            let g = geometry(w, h);
            let [_, t, _, b] = row_box(1);
            assert!(((b - t) * g.scale - 48.0 * g.scale).abs() < 1e-3);
            assert!(PROMPTS_TOP * g.scale < g.height as f32);
        }
    }

    #[test]
    fn the_menu_draws_at_1080p_1440p_and_4k_where_fonts_are() {
        if !text::ready() {
            return; // no fonts on this machine: nothing to draw with
        }
        let menu = Menu {
            version: "1.2.4".into(),
            pages: ["Display", "Upscaling", "Ray tracing", "Detail", "Frame generation", "Controller", "Performance overlay", "About"]
                .map(String::from)
                .to_vec(),
            page: 0,
            title: "Display".into(),
            hint: "Output and frame pacing".into(),
            rows: (0..9)
                .map(|i| MenuRow { label: format!("Row {i}"), tags: vec![Tag::Restart, Tag::Untested], value: "default (title)".into(), arrows: i != 3 })
                .collect(),
            selected: 2,
            top: 1,
            editing: true,
            about_title: "Frame-rate cap".into(),
            about: "The most frames a second the game is asked to make. ".repeat(12),
            status: "Takes effect at once.".into(),
            warn: false,
            pad: Pad::PlayStation,
        };
        for (w, h) in [(1920, 1080), (2560, 1440), (3840, 2160)] {
            let p = raster(&menu, w, h).expect("fonts are there");
            let g = geometry(w, h);
            assert_eq!((p.width, p.height), (g.width, g.height));
            // The cut corners are see-through, the middle is the 92% graphite or more.
            assert_eq!(p.pixels[(p.width - 1) as usize][3], 0);
            assert!(p.pixels[(p.width / 2 + p.height / 2 * p.width) as usize][3] >= 234);
            // Some ember (the mark, the bars) and some bone text were drawn.
            assert!(p.pixels.iter().any(|c| c[0] > 240 && c[1] < 110 && c[2] < 60));
            assert!(p.pixels.iter().any(|c| c[0] > 230 && c[1] > 225 && c[2] > 220));
        }
    }
}

/// Dev aid: `LARP_OVERLAY_PREVIEW=<folder> cargo test -p larp-gpu --lib -- --ignored preview` writes the menu at
/// 1080p, 1440p and 4K over a grey frame as BMP files there (with the package's fonts: `LARP_FONTS_DIR`).
#[cfg(test)]
mod preview {
    use super::*;

    fn bmp(path: &std::path::Path, p: &Picture, ground: [u8; 3]) {
        let (w, h) = (p.width as usize, p.height as usize);
        let row = (w * 3).next_multiple_of(4);
        let mut out = Vec::with_capacity(54 + row * h);
        out.extend(b"BM");
        out.extend(((54 + row * h) as u32).to_le_bytes());
        out.extend([0u8; 4]);
        out.extend(54u32.to_le_bytes());
        out.extend(40u32.to_le_bytes());
        out.extend((w as i32).to_le_bytes());
        out.extend((h as i32).to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(24u16.to_le_bytes());
        out.extend([0u8; 24]);
        for y in (0..h).rev() {
            for x in 0..w {
                let c = p.pixels[y * w + x];
                let keep = 255 - u32::from(c[3]);
                let v = |n: usize| (u32::from(c[n]) + u32::from(ground[n]) * keep / 255).min(255) as u8;
                out.extend([v(2), v(1), v(0)]);
            }
            out.resize(out.len() + row - w * 3, 0);
        }
        std::fs::write(path, out).unwrap();
    }

    #[test]
    #[ignore]
    fn preview() {
        let Some(dir) = std::env::var_os("LARP_OVERLAY_PREVIEW").map(std::path::PathBuf::from) else { return };
        let row = |label: &str, tags: Vec<Tag>, value: &str, arrows: bool| MenuRow { label: label.into(), tags, value: value.into(), arrows };
        let menu = Menu {
            version: "1.2.4".into(),
            pages: ["Display", "Upscaling", "Ray tracing", "Detail", "Frame generation", "Controller", "Performance overlay", "About"]
                .map(String::from)
                .to_vec(),
            page: 1,
            title: "Upscaling".into(),
            hint: "DLSS, Ray Reconstruction, FSR".into(),
            rows: vec![
                row("Upscaler", vec![], "dlss-rr", true),
                row("Upscaler mode", vec![], "quality", true),
                row("Upscaler sharpening", vec![], "default (off)", true),
                row("Render scale (title's)", vec![], "title (2/3)", true),
                row("Temporal anti-aliasing", vec![Tag::Env], "1", false),
                row("Sharpening strength (adv.)", vec![Tag::Restart, Tag::Untested], "title (0.5)", true),
                row("Texture detail", vec![], "full", true),
            ],
            selected: 1,
            top: 0,
            editing: true,
            about_title: "Upscaler mode".into(),
            about: "Render size while DLSS or FSR upscales, each side as a part of the output's: DLAA 1.0 (the output's size, anti-aliasing only), quality 0.667, balanced 0.58, performance 0.5, ultra performance 0.333, to the nearest multiple of 16 pixels.".into(),
            status: "Takes effect at once: the title makes its renderer's resources again. DLSS Super Resolution + RR, 1712x960.".into(),
            warn: false,
            pad: Pad::Xbox,
        };
        for (w, h) in [(1920, 1080), (2560, 1440), (3840, 2160)] {
            let p = raster(&menu, w, h).expect("fonts");
            bmp(&dir.join(format!("menu-{h}.bmp")), &p, [0x2A, 0x30, 0x38]);
        }
        let ps = Menu { pad: Pad::PlayStation, editing: false, page: 6, selected: 0, ..menu };
        bmp(&dir.join("menu-ps-1440.bmp"), &raster(&ps, 2560, 1440).unwrap(), [0x2A, 0x30, 0x38]);
        // The performance panel, full, see-through, at 1440p's standard scale.
        use super::super::{Band, Look, Panel, Row, Span, Tone, raster as small};
        let s = |column: u16, text: &str, tone: Tone| Span { column, text: text.into(), tone };
        let panel = Panel {
            columns: 30,
            rows: vec![
                Row { band: Band::Head, spans: vec![s(0, "34", Tone::Heading), s(5, "fps", Tone::Dim), s(23, "29.5 ms", Tone::Value)] },
                Row { band: Band::Bars((0..120).map(|i| ((60 + (i * 37) % 50) as u8, if i % 29 == 0 { Tone::Fixed } else { Tone::Rgb(super::super::EMBER) })).collect()), spans: vec![] },
                Row { band: Band::Plain, spans: vec![s(0, "1% low", Tone::Dim), s(14, " 23 fps  43.5 ms", Tone::Value)] },
                Row { band: Band::Plain, spans: vec![s(0, "VRAM", Tone::Dim), s(13, "9.3 / 12.0 / 15.1 GB", Tone::Value)] },
                Row { band: Band::Meter { parts: vec![(30000, [86, 156, 255]), (12000, [255, 146, 72])], mark: Some(52000), thick: 4 }, spans: vec![] },
            ],
        };
        bmp(&dir.join("perf-1440.bmp"), &small(&panel, Look::small(1.0, 0.72)).unwrap(), [0x6A, 0x80, 0x58]);
    }
}
