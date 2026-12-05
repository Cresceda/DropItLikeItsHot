//! The menu's letters: a 5 x 7 dot font compiled into the binary, and the
//! painting of lines of coloured text into a small RGBA picture, one pixel
//! a dot. The picture is scaled up on the card by a whole number
//! ([`scale_for`]), so the letters stay sharp at every output size.

/// A letter's dots, and the cell it sits in (the space beside and below).
pub(crate) const GLYPH: (u32, u32) = (5, 7);
pub(crate) const CELL: (u32, u32) = (6, 11);
/// Dots above a letter inside its cell.
const ABOVE: u32 = 2;
/// The rim around the text, in dots.
pub(crate) const RIM: u32 = 4;

/// A colour, alpha last (not premultiplied).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rgba(pub(crate) [u8; 4]);

pub(crate) const WHITE: Rgba = Rgba([0xF2, 0xF2, 0xF2, 0xFF]);
pub(crate) const DIM: Rgba = Rgba([0x9A, 0xA0, 0xA8, 0xFF]);
/// Headings, and a choice picked but not applied yet.
pub(crate) const ACCENT: Rgba = Rgba([0x6C, 0xC4, 0xFF, 0xFF]);
/// Only the stats' DROPPED figure (a rule of its own).
pub(crate) const AMBER: Rgba = Rgba([0xFF, 0xC8, 0x5A, 0xFF]);
/// Something is wrong, and only that: never a heading, a tag or a figure that is merely high.
pub(crate) const PROBLEM: Rgba = Rgba([0xFF, 0x8C, 0x50, 0xFF]);
/// The panel behind the text, and the bar behind the line picked.
pub(crate) const PANEL: Rgba = Rgba([0x08, 0x0C, 0x12, 0xC8]);
pub(crate) const BAR: Rgba = Rgba([0x1E, 0x4A, 0x78, 0xE6]);
pub(crate) const EDGE: Rgba = Rgba([0x6C, 0xC4, 0xFF, 0xB0]);

/// Seven rows of five dots, the leftmost dot the highest bit. Small letters
/// are drawn as capitals; a character without a picture as a hollow box.
#[rustfmt::skip]
pub(crate) const fn glyph(c: u8) -> [u8; 7] {
    match c.to_ascii_uppercase() {
        b'0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        b'1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        b'3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        b'4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        b'5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        b'6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        b'7' => [0b11111, 0b00001, 0b00010, 0b00010, 0b00100, 0b00100, 0b00100],
        b'8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        b'9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        b'A' => [0b00100, 0b01010, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001],
        b'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        b'C' => [0b01111, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b01111],
        b'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        b'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        b'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        b'G' => [0b01111, 0b10000, 0b10000, 0b10011, 0b10001, 0b10001, 0b01111],
        b'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        b'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100],
        b'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        b'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        b'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        b'N' => [0b10001, 0b11001, 0b11001, 0b10101, 0b10011, 0b10011, 0b10001],
        b'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        b'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        b'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        b'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        b'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        b'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        b'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        b'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        b'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        b'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        b'.' => [0, 0, 0, 0, 0, 0b01100, 0b01100],
        b',' => [0, 0, 0, 0, 0b00110, 0b00100, 0b01000],
        b':' => [0, 0b01100, 0b01100, 0, 0b01100, 0b01100, 0],
        b';' => [0, 0b01100, 0b01100, 0, 0b01100, 0b00100, 0b01000],
        b'/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        b'\\' => [0b10000, 0b01000, 0b01000, 0b00100, 0b00010, 0b00010, 0b00001],
        b'-' => [0, 0, 0, 0b11111, 0, 0, 0],
        b'+' => [0, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0],
        b'_' => [0, 0, 0, 0, 0, 0, 0b11111],
        b'=' => [0, 0, 0b11111, 0, 0b11111, 0, 0],
        b'%' => [0b11000, 0b11001, 0b00010, 0b00100, 0b01000, 0b10011, 0b00011],
        b'(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        b')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        b'[' => [0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110],
        b']' => [0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110],
        b'<' => [0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010],
        b'>' => [0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000],
        b'!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0, 0b00100],
        b'?' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0, 0b00100],
        b'\'' => [0b00100, 0b00100, 0b01000, 0, 0, 0, 0],
        b'"' => [0b01010, 0b01010, 0b01010, 0, 0, 0, 0],
        b'*' => [0, 0b00100, 0b10101, 0b01110, 0b10101, 0b00100, 0],
        b'#' => [0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010],
        b'&' => [0b01100, 0b10010, 0b10100, 0b01000, 0b10101, 0b10010, 0b01101],
        b'|' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        b'@' => [0b01110, 0b10001, 0b10111, 0b10101, 0b10111, 0b10000, 0b01110],
        b' ' => [0; 7],
        _ => [0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111],
    }
}

/// Whether `c` has a picture of its own (not the hollow box).
#[cfg(test)]
pub(crate) fn drawable(c: char) -> bool {
    c == ' ' || (c.is_ascii() && glyph(c as u8) != glyph(0))
}

/// A line of the picture: runs of text, each in its colour, and a bar
/// behind the whole line (the line picked).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Line {
    pub(crate) spans: Vec<(String, Rgba)>,
    pub(crate) bar: Option<Rgba>,
}

impl Line {
    pub(crate) fn text(text: impl Into<String>, colour: Rgba) -> Line {
        Line { spans: vec![(text.into(), colour)], bar: None }
    }

    pub(crate) fn blank() -> Line {
        Line::default()
    }

    /// Adds `text` starting at column `at` (spaces fill the gap; text
    /// already past `at` is left as it is and the new text follows it).
    pub(crate) fn at(mut self, at: usize, text: impl Into<String>, colour: Rgba) -> Line {
        let used: usize = self.spans.iter().map(|(t, _)| t.chars().count()).sum();
        if used < at {
            self.spans.push((" ".repeat(at - used), colour));
        }
        self.spans.push((text.into(), colour));
        self
    }

    pub(crate) fn with_bar(mut self, bar: Rgba) -> Line {
        self.bar = Some(bar);
        self
    }

    /// The characters of the line, each with its colour.
    fn cells(&self) -> impl Iterator<Item = (char, Rgba)> + '_ {
        self.spans.iter().flat_map(|(t, c)| t.chars().map(move |ch| (ch, *c)))
    }
}

/// An RGBA picture, a byte per channel, rows without padding.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Picture {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<u8>,
}

impl Picture {
    /// The size of the picture of `lines` lines of `columns` characters.
    pub(crate) const fn size(columns: u32, lines: u32) -> (u32, u32) {
        (columns * CELL.0 + 2 * RIM, lines * CELL.1 + 2 * RIM)
    }

    #[cfg(test)]
    pub(crate) fn at(&self, x: u32, y: u32) -> Rgba {
        let i = ((y * self.width + x) * 4) as usize;
        Rgba(self.pixels[i..i + 4].try_into().unwrap())
    }
}

/// `lines` painted on the panel colour, `columns` characters wide (longer
/// lines are cut), with a one-dot edge when `edge` is given.
pub(crate) fn paint(lines: &[Line], columns: u32, edge: Option<Rgba>) -> Picture {
    let (width, height) = Picture::size(columns, lines.len() as u32);
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..width * height {
        pixels.extend_from_slice(&PANEL.0);
    }
    let mut put = |x: u32, y: u32, c: Rgba| {
        let i = ((y * width + x) * 4) as usize;
        pixels[i..i + 4].copy_from_slice(&c.0);
    };
    for (row, line) in lines.iter().enumerate() {
        let top = RIM + row as u32 * CELL.1;
        if let Some(bar) = line.bar {
            for y in top..top + CELL.1 {
                for x in 1..width - 1 {
                    put(x, y, bar);
                }
            }
        }
        for (col, (ch, colour)) in line.cells().take(columns as usize).enumerate() {
            if ch == ' ' {
                continue;
            }
            let rows = glyph(if ch.is_ascii() { ch as u8 } else { 0 });
            let left = RIM + col as u32 * CELL.0;
            for (dy, bits) in rows.iter().enumerate() {
                for dx in 0..GLYPH.0 {
                    if (bits >> (GLYPH.0 - 1 - dx)) & 1 != 0 {
                        put(left + dx, top + ABOVE + dy as u32, colour);
                    }
                }
            }
        }
    }
    if let Some(edge) = edge {
        for x in 0..width {
            put(x, 0, edge);
            put(x, height - 1, edge);
        }
        for y in 0..height {
            put(0, y, edge);
            put(width - 1, y, edge);
        }
    }
    Picture { width, height, pixels }
}

/// Screen pixels a dot for an output `height` lines high: 1 at 720, 2 at
/// 1080, 3 at 1440, 4 at 2160.
pub(crate) fn scale_for(height: u32) -> u32 {
    (height / 480).max(1)
}

/// `text` cut to `columns` characters, the last of a cut one a dot.
pub(crate) fn fit(text: &str, columns: usize) -> String {
    if text.chars().count() <= columns {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(columns.saturating_sub(1)).collect();
    if columns > 0 {
        out.push('.');
    }
    out
}

/// `text` broken into lines of at most `columns` characters at spaces
/// (a word longer than a line is cut into pieces).
pub(crate) fn wrap(text: &str, columns: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        while word.len() > columns.max(1) {
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            let rest = word.split_off(columns.max(1));
            lines.push(word.into_iter().collect());
            word = rest;
        }
        let len = line.chars().count();
        if len > 0 && len + 1 + word.len() > columns {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.extend(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_character_has_its_own_picture() {
        let used: Vec<u8> = (b'0'..=b'9').chain(b'A'..=b'Z').chain(*b".,:;/\\-+_=%()[]<>!?'\"*#&|@").collect();
        for (i, a) in used.iter().enumerate() {
            assert!(drawable(*a as char), "{} has a picture", *a as char);
            assert!(glyph(*a).iter().all(|row| row >> GLYPH.0 == 0), "{} fits five dots", *a as char);
            for b in &used[i + 1..] {
                assert_ne!(glyph(*a), glyph(*b), "{} and {} look alike", *a as char, *b as char);
            }
        }
        assert_eq!(glyph(b'q'), glyph(b'Q'));
        assert!(!drawable('~') && !drawable('\u{e9}'));
    }

    #[test]
    fn lines_are_painted_where_they_belong() {
        let lines = vec![Line::text("I", WHITE), Line::blank().at(1, "I", AMBER).with_bar(BAR)];
        let p = paint(&lines, 3, Some(EDGE));
        assert_eq!((p.width, p.height), Picture::size(3, 2));
        assert_eq!(p.pixels.len(), (p.width * p.height * 4) as usize);
        // the edge, then the panel inside it
        assert_eq!(p.at(0, 0), EDGE);
        assert_eq!(p.at(1, 1), PANEL);
        // the I's top bar: dots 1 to 3 of its first row
        assert_eq!(p.at(RIM + 2, RIM + ABOVE), WHITE);
        assert_eq!(p.at(RIM, RIM + ABOVE), PANEL);
        // the second line: its bar, and its I one cell on
        let top = RIM + CELL.1;
        assert_eq!(p.at(RIM, top), BAR);
        assert_eq!(p.at(RIM + CELL.0 + 2, top + ABOVE), AMBER);
        assert_eq!(p.at(RIM + 2, top + ABOVE), BAR);
    }

    #[test]
    fn long_lines_are_cut_at_the_columns() {
        let p = paint(&[Line::text("IIII", WHITE)], 2, None);
        // nothing is drawn into the rim on the right
        for x in RIM + 2 * CELL.0..p.width {
            for y in 0..p.height {
                assert_eq!(p.at(x, y), PANEL, "{x},{y}");
            }
        }
    }

    #[test]
    fn spans_start_at_their_columns() {
        let line = Line::text("AB", WHITE).at(5, "C", AMBER).at(1, "D", ACCENT);
        let text: String = line.cells().map(|(c, _)| c).collect();
        assert_eq!(text, "AB   CD");
        assert_eq!(line.cells().nth(5).unwrap().1, AMBER);
    }

    #[test]
    fn the_scale_follows_the_output_height() {
        assert_eq!([480, 720, 1080, 1440, 2160, 100].map(scale_for), [1, 1, 2, 3, 4, 1]);
        // the menu fits every one of those outputs
        let (w, h) = Picture::size(super::super::view::COLUMNS as u32, super::super::view::LINES as u32);
        for (width, height) in [(1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)] {
            assert!(w * scale_for(height) <= width && h * scale_for(height) <= height, "{width}x{height}");
        }
    }

    #[test]
    fn text_is_fitted_and_wrapped() {
        assert_eq!(fit("ABCDE", 5), "ABCDE");
        assert_eq!(fit("ABCDEF", 5), "ABCD.");
        assert_eq!(wrap("ONE TWO THREE", 7), ["ONE TWO", "THREE"]);
        assert_eq!(wrap("  A  B ", 10), ["A B"]);
        assert_eq!(wrap("ABCDEFGHIJ", 4), ["ABCD", "EFGH", "IJ"]);
        assert!(wrap("", 4).is_empty());
        for line in wrap("THE QUICK BROWN FOX JUMPS OVER THE LAZY DOG", 9) {
            assert!(line.chars().count() <= 9, "{line}");
        }
    }
}
