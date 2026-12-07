//! Panels the layer draws over the frame it presents, in the DILIH look
//! (graphite, cut corners, the ember accent): the settings menu
//! (`larp_hle::settings`, [`menu`]) in the middle, the performance panel
//! ([`perf`]) where its settings put it (the top left corner unless moved),
//! and the pipelines' progress (`crate::pipeline`) in the middle of the top,
//! each shown and hidden on its own. Drawn on the host side, at the output
//! size, after the title's frame is in the swap chain's buffer.
//!
//! A panel is drawn into premultiplied RGBA pixels on the processor once per
//! change of its content, into an upload buffer of its own; each present
//! while it shows, a draw ([`blend`]) lays that buffer over the back buffer,
//! see-through where the panel is, on either path a picture reaches the
//! swap chain by (`Host::present`, and frame generation's own presents).
//! With none shown, the present reads one flag and nothing else is done;
//! nothing runs on the recording threads.

mod blend;
mod draw;
pub mod menu;
pub mod perf;
mod text;

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub(crate) use draw::EMBER;
use draw::{ASH, BONE, DIVIDER, GRAPHITE, PINK, Picture, SOFT};
pub use menu::{Menu, MenuRow, Pad, Tag, VISIBLE_ROWS};
use text::Face;

/// The colour of a span of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Heading,
    Text,
    Dim,
    /// A value as it stands.
    Value,
    /// A value to heed (fixed elsewhere, over a limit, a hitch).
    Fixed,
    /// "Takes effect at once".
    Now,
    /// "Takes effect at the next start".
    Later,
    /// A colour of its own (the performance panel's memory pools).
    Rgb([u8; 3]),
}

/// What a row is, which sets its height and its background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Band {
    Plain,
    /// The panel's title row.
    Title,
    /// The row the cursor is on.
    Selected,
    /// A thin row with a line across.
    Rule,
    /// A bar graph across the row, oldest bar first, the newest against
    /// the right margin: each bar's height (255 the row's) and colour.
    /// Its spans are not drawn.
    Bars(Vec<(u8, Tone)>),
    /// A row of two lines' height whose first span is drawn at twice the
    /// size (each of its characters takes two columns); the other spans
    /// stand on its baseline.
    Head,
    /// A thin bar across the row, `thick` pixels high before scaling, a
    /// pixel below the row's top: a dim track, the parts laid on it from
    /// the left (each's length in 65,535ths of the track, and its colour),
    /// and a light mark across the row's height at `mark` (the same
    /// scale). The row is three pixels higher than the bar. Its spans are
    /// not drawn.
    Meter { parts: Vec<(u16, [u8; 3])>, mark: Option<u16>, thick: u8 },
}

/// Text at a column of the panel's grid.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub column: u16,
    pub text: String,
    pub tone: Tone,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub band: Band,
    pub spans: Vec<Span>,
}

/// A small panel: rows of spans on a grid `columns` characters of the
/// monospaced face wide (what is past the edge is cut).
#[derive(Debug, Clone, PartialEq)]
pub struct Panel {
    pub columns: u16,
    pub rows: Vec<Row>,
}

/// A place a panel is drawn at, each with a panel of its own: the middle
/// of the output (the menu's, [`show_menu`]), the performance panel's
/// ([`show_in_corner`]) and the middle of its top ([`show_at_top`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Middle = 0,
    Corner = 1,
    Top = 2,
}

const PLACES: [Place; 3] = [Place::Middle, Place::Corner, Place::Top];

/// What a place shows.
#[derive(Debug, Clone, PartialEq)]
enum Content {
    Menu(Menu),
    Grid(Panel),
}

/// A place's panel: whether it shows, and the panel with its number (one
/// more at each show, over all places).
struct Slot {
    shown: AtomicBool,
    panel: Mutex<Option<(u64, Content)>>,
}

static SLOTS: [Slot; 3] = [const { Slot { shown: AtomicBool::new(false), panel: Mutex::new(None) } }; 3];
/// Whether any panel shows: the one thing the present reads while none does.
static SHOWN: AtomicBool = AtomicBool::new(false);
/// Held while a place's flag and [`SHOWN`] change together, so that one
/// place hiding does not clear [`SHOWN`] while the other is being shown.
static CHANGING: Mutex<()> = Mutex::new(());
static NUMBER: AtomicU64 = AtomicU64::new(0);

/// Whether panels are drawn at all: `LARP_OVERLAY=0` (or `off`) draws none
/// (no menu, no F9 panel, no pipelines' progress), a way out should a
/// panel's draw fail on a card. Read once.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_OVERLAY").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off"));
        if !on {
            println!("overlay        off (LARP_OVERLAY=0): no settings menu, performance panel or pipelines' progress is drawn");
        }
        on
    })
}

fn put(place: Place, content: Content) -> u64 {
    if !enabled() {
        return 0;
    }
    let slot = &SLOTS[place as usize];
    let number = NUMBER.fetch_add(1, Ordering::Relaxed) + 1;
    *slot.panel.lock().unwrap_or_else(|e| e.into_inner()) = Some((number, content));
    let _changing = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    slot.shown.store(true, Ordering::Release);
    SHOWN.store(true, Ordering::Release);
    number
}

fn take_away(place: Place) {
    let _changing = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    SLOTS[place as usize].shown.store(false, Ordering::Release);
    SHOWN.store(SLOTS.iter().any(|s| s.shown.load(Ordering::Acquire)), Ordering::Release);
}

/// Shows the settings menu `menu` in the middle from the next present on,
/// in place of what is shown there.
pub fn show_menu(menu: Menu) {
    put(Place::Middle, Content::Menu(menu));
}

/// Shows no panel in the middle from the next present on.
pub fn hide() {
    take_away(Place::Middle);
}

/// Shows `panel` as the performance panel from the next present on, in
/// place of the one shown there.
pub(crate) fn show_in_corner(panel: Panel) {
    put(Place::Corner, Content::Grid(panel));
}

/// Shows no performance panel from the next present on.
pub(crate) fn hide_corner() {
    take_away(Place::Corner);
}

/// Shows `panel` in the middle of the top from the next present on, in
/// place of the one shown there; its number, for [`hide_top_if`].
pub(crate) fn show_at_top(panel: Panel) -> u64 {
    put(Place::Top, Content::Grid(panel))
}

/// Shows no panel at the top if the one there is still the one
/// [`show_at_top`] numbered `number` (the memory watch's notice,
/// `crate::memwatch`, leaves the pipelines' progress alone).
pub(crate) fn hide_top_if(number: u64) {
    let slot = &SLOTS[Place::Top as usize];
    if slot.panel.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|p| p.0 == number) {
        take_away(Place::Top);
    }
}

/// Shows no panel at the top from the next present on.
pub(crate) fn hide_top() {
    take_away(Place::Top);
}

/// Whether a panel is to be drawn.
pub(crate) fn shown() -> bool {
    SHOWN.load(Ordering::Acquire)
}

/// A cell of the grid before scaling (the monospaced face's advance).
const CELL_W: u32 = 12;
/// Rows' heights before scaling.
const TITLE_H: u32 = 34;
const RULE_H: u32 = 12;
/// The heat line on a small panel's top, and its cut corners, before scaling.
const HEAT: f32 = 2.0;
const CUT: f32 = 20.0;

/// How a small panel is drawn: the scale of its pixels, its spacing before
/// scaling and how opaque its graphite is.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Look {
    /// Pixels of the picture for one before scaling; need not be whole.
    scale: f32,
    /// Around the rows, and between the panel's sides and its text.
    margin: u32,
    /// A plain row's height.
    row: u32,
    /// The graphite's opacity: 0.72 see-through, 1 solid.
    opacity: f32,
}

impl Look {
    fn small(scale: f32, opacity: f32) -> Look {
        Look { scale, margin: 12, row: 22, opacity }
    }

    /// A length before scaling, in the picture's pixels.
    fn px(&self, v: u32) -> u32 {
        (v as f32 * self.scale).round() as u32
    }
}

const TITLE_BAND: [u8; 3] = [0x1E, 0x1A, 0x20];

fn tone(tone: Tone) -> [u8; 3] {
    match tone {
        Tone::Heading | Tone::Value | Tone::Now => BONE,
        Tone::Text => SOFT,
        Tone::Dim => ASH,
        Tone::Fixed => PINK,
        Tone::Later => EMBER,
        Tone::Rgb(colour) => colour,
    }
}

fn row_height(band: &Band, look: &Look) -> u32 {
    match band {
        Band::Title => TITLE_H,
        Band::Rule => RULE_H,
        Band::Bars(_) | Band::Head => 2 * look.row,
        Band::Meter { thick, .. } => u32::from(*thick) + 3,
        Band::Plain | Band::Selected => look.row,
    }
}

/// Where the first row starts before scaling: a title row against the
/// top, any other a margin below it.
fn top(panel: &Panel, look: &Look) -> u32 {
    if panel.rows.first().is_some_and(|r| r.band == Band::Title) { 2 } else { look.margin }
}

/// The panel's size in pixels before scaling.
fn size(panel: &Panel, look: &Look) -> (u32, u32) {
    let width = 2 * look.margin + u32::from(panel.columns) * CELL_W;
    let height = top(panel, look) + look.margin + panel.rows.iter().map(|r| row_height(&r.band, look)).sum::<u32>();
    (width, height)
}

/// Draws `panel` as `look` has it; `None` without fonts. An edge is its
/// place before scaling times the look's scale, rounded to a pixel; the
/// text is rasterised at the scaled size.
fn raster(panel: &Panel, look: Look) -> Option<Picture> {
    if !text::ready() {
        return None;
    }
    let (w, h) = size(panel, &look);
    let px = |v: u32| look.px(v) as f32;
    let (width, height) = (look.px(w).max(1), look.px(h).max(1));
    let one = look.scale.round().max(1.0);
    let mut p = Picture::filled(width, height, GRAPHITE, look.opacity);
    let fw = width as f32;
    // The monospaced face at the size whose advance is a cell.
    let em = {
        let at = 100.0;
        let advance = text::glyph(Face::Mono, at, '0').map_or(0.6 * at, |g| g.advance);
        CELL_W as f32 * look.scale * at / advance.max(1.0)
    };
    let mut y = top(panel, &look);
    for row in &panel.rows {
        let rh = row_height(&row.band, &look);
        let (y0, y1) = (px(y), px(y + rh));
        match &row.band {
            Band::Title => p.fill(0.0, y0, fw, y1, TITLE_BAND, 1.0),
            Band::Selected => {
                p.fill(0.0, y0, fw, y1, EMBER, 0.10);
                p.fill(0.0, y0, px(3), y1, EMBER, 1.0);
            }
            Band::Rule => {
                let line = px(y + rh / 2);
                p.fill(px(look.margin), line, fw - px(look.margin), line + one, DIVIDER, 1.0);
            }
            Band::Bars(bars) => {
                // A baseline, and the bars standing on it in slots of three
                // (two of bar, one of gap) before scaling.
                let (left, right) = (look.margin, w - look.margin);
                let base = y + rh - 1;
                p.fill(px(left), px(base), px(right), y1, DIVIDER, 1.0);
                let shown = bars.len().min(((right - left) / 3) as usize);
                let mut x = right - shown as u32 * 3;
                for &(tall, tone_of) in &bars[bars.len() - shown..] {
                    let bar = (u32::from(tall) * (rh - 2) / 255).max(u32::from(tall > 0));
                    p.fill(px(x), px(base - bar), px(x + 2), px(base), tone(tone_of), 1.0);
                    x += 3;
                }
                y += rh;
                continue;
            }
            Band::Meter { parts, mark, thick } => {
                let (left, right) = (px(look.margin), px(w - look.margin));
                let (top, bottom) = (px(y + 1), px(y + 1 + u32::from(*thick)).max(px(y + 1) + 1.0));
                p.fill(left, top, right, bottom, DIVIDER, 1.0);
                let along = |at: u64| left + (at as f32 * (right - left) / f32::from(u16::MAX)).round();
                let mut at = 0u64;
                for &(len, colour) in parts {
                    let next = (at + u64::from(len)).min(u64::from(u16::MAX));
                    p.fill(along(at), top, along(next), bottom, colour, 1.0);
                    at = next;
                }
                if let Some(mark) = mark {
                    let x = along(u64::from(*mark)).min(right - one);
                    p.fill(x, y0, x + one, y1, BONE, 1.0);
                }
                y += rh;
                continue;
            }
            Band::Plain | Band::Head => {}
        }
        // Glyphs stand on a baseline in the middle of their row; in a head
        // row the first span's are twice the size and the others stand on
        // its baseline.
        let head = row.band == Band::Head;
        let big = if head { 2.0 * em } else { em };
        let baseline = (y0 + y1) / 2.0 + text::cap(Face::Mono, big) / 2.0;
        for (n, span) in row.spans.iter().enumerate() {
            let k = if head && n == 0 { 2 } else { 1 };
            let glyph_em = if k == 2 { 2.0 * em } else { em };
            for (i, c) in span.text.chars().enumerate() {
                let column = u32::from(span.column) + i as u32 * k;
                if column + k > u32::from(panel.columns) {
                    break;
                }
                if c != ' ' {
                    let x = px(look.margin) + (column * CELL_W) as f32 * look.scale;
                    p.text(Face::Mono, glyph_em, x, baseline, &c.to_string(), tone(span.tone), 0.0);
                }
            }
        }
        y += rh;
    }
    // The heat line on top, then the cut corners.
    p.fill(0.0, 0.0, fw, (HEAT * look.scale).round().max(1.0), EMBER, 1.0);
    p.cut_corners(CUT * look.scale);
    Some(p)
}

/// `picture` made `fx` as wide and `fy` as high, each pixel the mean of what it covers:
/// the window stretches the swap chain's buffer to another shape (a monitor wider than
/// 16:9), and the title's picture is drawn narrower to make up for it
/// (`planes::aspect_viewport`); so is a panel, or the window would stretch it.
fn squeeze(picture: Picture, fx: f32, fy: f32) -> Picture {
    let (w, h) = (picture.width as usize, picture.height as usize);
    let nw = ((w as f32 * fx).round() as usize).clamp(1, w.max(1));
    let nh = ((h as f32 * fy).round() as usize).clamp(1, h.max(1));
    if nw == w && nh == h {
        return picture;
    }
    // Each of `to` taking the mean of the `from` it covers, along one axis.
    fn weights(from: usize, to: usize) -> Vec<Vec<(usize, f32)>> {
        let step = from as f32 / to as f32;
        (0..to)
            .map(|i| {
                let (a, b) = (i as f32 * step, (i + 1) as f32 * step);
                (a.floor() as usize..(b.ceil() as usize).min(from))
                    .map(|j| (j, ((j + 1) as f32).min(b) - (j as f32).max(a)))
                    .filter(|&(_, wt)| wt > 0.0)
                    .map(|(j, wt)| (j, wt / step))
                    .collect()
            })
            .collect()
    }
    let (wx, wy) = (weights(w, nw), weights(h, nh));
    let mut across = vec![[0f32; 4]; nw * h];
    for y in 0..h {
        for (x, taps) in wx.iter().enumerate() {
            let mut sum = [0f32; 4];
            for &(j, wt) in taps {
                let p = picture.pixels[y * w + j];
                for n in 0..4 {
                    sum[n] += f32::from(p[n]) * wt;
                }
            }
            across[y * nw + x] = sum;
        }
    }
    let mut pixels = vec![[0u8; 4]; nw * nh];
    for (y, taps) in wy.iter().enumerate() {
        for x in 0..nw {
            let mut sum = [0f32; 4];
            for &(j, wt) in taps {
                let p = across[j * nw + x];
                for n in 0..4 {
                    sum[n] += p[n] * wt;
                }
            }
            pixels[y * nw + x] = sum.map(|v| v.round().clamp(0.0, 255.0) as u8);
        }
    }
    Picture { width: nw as u32, height: nh as u32, pixels }
}

/// How much narrower (or lower) a panel is drawn on an output `width` x `height`, so that
/// the window's stretch gives it back its shape, in 4096ths: `(4096, 4096)` when the
/// window has the buffer's shape.
fn squeeze_of(width: u32, height: u32) -> (u32, u32) {
    match crate::planes::aspect_viewport([width, height]) {
        Some(vp) if width > 0 && height > 0 => (
            ((vp.Width / width as f32) * 4096.0).round().clamp(256.0, 4096.0) as u32,
            ((vp.Height / height as f32) * 4096.0).round().clamp(256.0, 4096.0) as u32,
        ),
        _ => (4096, 4096),
    }
}

/// Where a picture `size` goes on an output `out` at `position` (0 top left,
/// 1 top centre, 2 top right, 3 bottom left, 4 bottom centre, 5 bottom
/// right), `inset` pixels in from the edges it is against; `None` if it does
/// not fit with that inset all round.
fn corner_place(position: u32, out: (u32, u32), size: (u32, u32), inset: u32) -> Option<(u32, u32)> {
    if size.0 + 2 * inset > out.0 || size.1 + 2 * inset > out.1 {
        return None;
    }
    let x = match position % 3 {
        0 => inset,
        1 => (out.0 - size.0) / 2,
        _ => out.0 - size.0 - inset,
    };
    let y = if position % 6 < 3 { inset } else { out.1 - size.1 - inset };
    Some((x, y))
}

pub(crate) use draw_on::record;

/// The panels laid over the back buffer (D3D12).
mod draw_on {
    use std::sync::Mutex;

    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    use super::{Content, Look, PLACES, Picture, Place, SLOTS, blend, corner_place, menu, perf, raster, size, squeeze, squeeze_of};

    /// A place's drawn panel: its upload buffer (packed RGBA8 rows) and
    /// size, for one output, the number of the panel in it, and how far it
    /// stands in from the edges. A changed panel is drawn into a new buffer;
    /// the one before lives on with the lists that read it.
    struct Drawn {
        output: (u32, u32, (u32, u32), u32),
        buffer: Option<(ID3D12Resource, u32, u32)>,
        number: u64,
        inset: u32,
    }

    /// Between a small panel and the output's edges, before scaling.
    const CORNER_INSET: u32 = 16;
    /// The pipelines' progress panel's graphite (the menu's opacity).
    const TOP_OPACITY: f32 = 0.92;

    /// The scale a small panel is drawn at: the monitor's scale for text
    /// (its DPI over 96) times how much the picture is stretched into the
    /// window, so that the panel is as large on the screen as the system's
    /// setting asks of text. At 96 DPI it is 3/4. In eighths, so that the
    /// panel's edges fall the same from one drawing to the next.
    fn corner_scale(back_height: u32, size: f32) -> f32 {
        const AT_96_DPI: f32 = 0.75;
        let (dpi, client_height) = crate::host::shown_dpi().unwrap_or((96, back_height));
        let stretch = if client_height > 0 { back_height as f32 / client_height as f32 } else { 1.0 };
        ((dpi as f32 / 96.0 * AT_96_DPI * stretch * size * 8.0).round() / 8.0).clamp(0.375, 8.0)
    }

    static DRAWN: [Mutex<Option<Drawn>>; 3] = [const { Mutex::new(None) }; 3];

    /// Records into `list` the draws of the panels shown over `back` (in the
    /// render-target state, `width` x `height` of `format`), drawing a panel
    /// first if it changed. Returns the buffers read, which the caller keeps
    /// until the list has run; `None` if nothing was recorded.
    pub(crate) fn record(
        host: &crate::host::Host,
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        format: DXGI_FORMAT,
        width: u32,
        height: u32,
    ) -> Option<Vec<ID3D12Resource>> {
        blend::flags(format)?;
        let buffers: Vec<ID3D12Resource> = PLACES
            .iter()
            .filter(|&&place| SLOTS[place as usize].shown.load(std::sync::atomic::Ordering::Acquire))
            .filter_map(|&place| record_one(host, list, back, format, width, height, place))
            .collect();
        (!buffers.is_empty()).then_some(buffers)
    }

    /// [`record`] for the panel at `place`.
    fn record_one(
        host: &crate::host::Host,
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        format: DXGI_FORMAT,
        width: u32,
        height: u32,
        place: Place,
    ) -> Option<ID3D12Resource> {
        let mut drawn = DRAWN[place as usize].lock().unwrap_or_else(|e| e.into_inner());
        let sq = squeeze_of(width, height);
        let style = if place == Place::Corner { perf::style() } else { perf::Style::default() };
        let output = (width, height, sq, style.word());
        if drawn.as_ref().is_some_and(|d| d.output != output) {
            *drawn = None;
        }
        let d = drawn.get_or_insert_with(|| Drawn { output, buffer: None, number: 0, inset: 0 });
        let (fx, fy) = (sq.0 as f32 / 4096.0, sq.1 as f32 / 4096.0);
        let draw = |content: &Content| {
            let (picture, inset) = match (place, content) {
                (Place::Middle, Content::Menu(m)) => (menu::raster(m, width, height)?, 0),
                (Place::Corner | Place::Top, Content::Grid(panel)) => {
                    let (scale, opacity) = match place {
                        Place::Corner => (corner_scale(height, style.size()), style.opacity()),
                        _ => (corner_scale(height, 1.0), TOP_OPACITY),
                    };
                    let look = Look::small(scale, opacity);
                    let (w, h) = size(panel, &look);
                    (look.px(w + 2 * CORNER_INSET) <= width && look.px(h + 2 * CORNER_INSET) <= height).then_some(())?;
                    (raster(panel, look)?, look.px(CORNER_INSET))
                }
                _ => return None,
            };
            Some((squeeze(picture, fx, fy), inset))
        };
        if let Some((number, picture, inset)) = picture(place, d.number, draw) {
            let bytes = u64::from(picture.width) * u64::from(picture.height) * 4;
            let (resource, data) = host.upload_buffer(crate::hostmem::Pool::Upload, bytes)?;
            // SAFETY: the new buffer, mapped, holds `bytes`; nothing reads it yet.
            unsafe { std::ptr::copy_nonoverlapping(picture.pixels.as_ptr().cast::<u8>(), data, bytes as usize) };
            d.buffer = Some((resource, picture.width, picture.height));
            d.number = number;
            d.inset = inset;
        }
        let (buffer, w, h) = d.buffer.as_ref()?;
        let (x, y) = match place {
            Place::Middle => (width.checked_sub(*w)? / 2, height.checked_sub(*h)? / 2),
            Place::Corner => corner_place(style.position(), (width, height), (*w, *h), d.inset)?,
            Place::Top => (width.checked_sub(*w)? / 2, d.inset),
        };
        blend::record(host, list, back, format, buffer, [x, y, *w, *h]).then(|| buffer.clone())
    }

    /// The panel to draw at `place`: its number, its picture and its inset
    /// (`draw` gives them, or none if the panel does not fit), unless it is
    /// the one numbered `drawn`. Drawn outside the place's lock, which the
    /// shows take.
    fn picture(place: Place, drawn: u64, draw: impl FnOnce(&Content) -> Option<(Picture, u32)>) -> Option<(u64, Picture, u32)> {
        let (number, content) = {
            let panel = SLOTS[place as usize].panel.lock().unwrap_or_else(|e| e.into_inner());
            let (number, content) = panel.as_ref()?;
            if *number == drawn {
                return None;
            }
            (*number, content.clone())
        };
        let (picture, inset) = draw(&content)?;
        Some((number, picture, inset))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_performance_panel_goes_where_each_position_puts_it() {
        let out = (2560, 1440);
        let size = (300, 200);
        let inset = 12;
        let want = [(12, 12), (1130, 12), (2248, 12), (12, 1228), (1130, 1228), (2248, 1228)];
        for (position, want) in want.into_iter().enumerate() {
            assert_eq!(corner_place(position as u32, out, size, inset), Some(want), "position {position}");
        }
        // At 1080p and 4K the right and bottom edges keep the inset.
        for out in [(1920, 1080), (3840, 2160)] {
            let (x, y) = corner_place(5, out, size, inset).unwrap();
            assert_eq!((x + size.0 + inset, y + size.1 + inset), out);
        }
        // Too large for the output with its inset: not placed.
        assert_eq!(corner_place(0, (320, 240), (300, 200), 12), None);
    }

    #[test]
    fn a_small_panel_is_sized_from_its_grid_and_scale() {
        let panel = Panel {
            columns: 30,
            rows: vec![Row { band: Band::Head, spans: Vec::new() }, Row { band: Band::Plain, spans: Vec::new() }],
        };
        let look = Look::small(1.0, 0.72);
        assert_eq!(size(&panel, &look), (2 * 12 + 30 * 12, 12 + 12 + 44 + 22));
        // 200% doubles every edge.
        let big = Look::small(2.0, 0.72);
        let (w, h) = size(&panel, &big);
        assert_eq!((big.px(w), big.px(h)), (2 * look.px(w), 2 * look.px(h)));
    }

    #[test]
    fn squeezing_keeps_premultiplied_alpha() {
        let mut p = Picture::new(8, 2);
        p.fill(0.0, 0.0, 4.0, 2.0, EMBER, 1.0);
        let q = squeeze(p, 0.5, 1.0);
        assert_eq!((q.width, q.height), (4, 2));
        assert_eq!(q.pixels[0], [255, 91, 31, 255]);
        assert_eq!(q.pixels[3], [0, 0, 0, 0]);
    }

    #[test]
    fn small_panels_draw_see_through_with_a_heat_line_where_fonts_are() {
        if !text::ready() {
            return;
        }
        let panel = Panel {
            columns: 20,
            rows: vec![Row {
                band: Band::Head,
                spans: vec![Span { column: 0, text: "34".into(), tone: Tone::Heading }, Span { column: 5, text: "fps".into(), tone: Tone::Dim }],
            }],
        };
        for opacity in [0.72, 1.0] {
            let p = raster(&panel, Look::small(1.5, opacity)).unwrap();
            assert_eq!(p.pixels[0], [255, 91, 31, 255], "heat line at the top left");
            let mid = p.pixels[(p.width - 4 + (p.height - 4) * p.width) as usize];
            assert_eq!(mid[3], (opacity * 255.0).round() as u8);
            assert_eq!(p.pixels[(p.width - 1) as usize][3], 0, "top right corner cut");
        }
    }
}
