//! The overlay's fonts, rasterised with fontdue at the size a panel is drawn
//! at: Chakra Petch (titles, tabs, values), Inter (descriptions) and
//! JetBrains Mono (the performance panel's numbers), all SIL OFL 1.1, read
//! from `fonts\` beside larp.exe (the package's `bin\fonts`, put there by
//! `scripts\get-runtime.ps1` and `scripts\package-testers.ps1`) or from
//! `LARP_FONTS_DIR`. A face that is not there is stood in for by Windows'
//! own (Segoe UI Semibold, Segoe UI, Consolas Bold); with none of them
//! the panels are not drawn.
//!
//! Glyphs are kept once rasterised (a panel is drawn again only when its
//! content changes, at the same few sizes).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

/// A face of the overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Face {
    /// Chakra Petch SemiBold: titles, tabs, values, prompts.
    Title = 0,
    /// Inter: labels and descriptions.
    Body = 1,
    /// JetBrains Mono Bold: the performance panel.
    Mono = 2,
}

/// Each face's file, and the Windows font that stands in for it.
const FILES: [(&str, &str); 3] =
    [("ChakraPetch-SemiBold.ttf", "segoeuisb.ttf"), ("InterVariable.ttf", "segoeui.ttf"), ("JetBrainsMono-Bold.ttf", "consolab.ttf")];

struct Fonts {
    faces: [fontdue::Font; 3],
}

/// The fonts, read the first time; `None` if a face has neither its file nor its stand-in.
fn fonts() -> Option<&'static Fonts> {
    static FONTS: OnceLock<Option<Fonts>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut dirs: Vec<PathBuf> = std::env::var_os("LARP_FONTS_DIR").map(PathBuf::from).into_iter().collect();
            if let Some(exe) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("fonts"))) {
                dirs.push(exe);
            }
            let windows = std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from).join("Fonts");
            let mut used = Vec::new();
            let mut faces = Vec::new();
            for (file, stand_in) in FILES {
                let found = dirs.iter().map(|d| d.join(file)).chain([windows.join(stand_in)]).find_map(|path| {
                    let bytes = std::fs::read(&path).ok()?;
                    let font = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()).ok()?;
                    Some((font, path))
                });
                let Some((font, path)) = found else {
                    tracing::warn!("overlay: no {file} (fonts\\ beside larp.exe or LARP_FONTS_DIR) and no {stand_in}: the menu and panels are not drawn");
                    return None;
                };
                used.push(path.display().to_string());
                faces.push(font);
            }
            println!("overlay        fonts: {}", used.join(", "));
            let faces: [fontdue::Font; 3] = faces.try_into().ok()?;
            Some(Fonts { faces })
        })
        .as_ref()
}

/// Whether the fonts are there (read now if not yet).
pub(crate) fn ready() -> bool {
    fonts().is_some()
}

/// A glyph rasterised: where its bitmap stands from the pen (x right, y up
/// from the baseline to the bitmap's bottom), its size, its coverage and
/// the pen's advance.
pub(crate) struct Glyph {
    pub(crate) left: i32,
    pub(crate) bottom: i32,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) advance: f32,
    pub(crate) coverage: Vec<u8>,
}

type Key = (Face, u32, char);
static GLYPHS: Mutex<Option<HashMap<Key, std::sync::Arc<Glyph>>>> = Mutex::new(None);
/// Glyphs kept at most; past it the cache starts again (an output of another size).
const KEPT: usize = 4096;

/// `c` of `face` at `px` pixels to the em.
pub(crate) fn glyph(face: Face, px: f32, c: char) -> Option<std::sync::Arc<Glyph>> {
    let fonts = fonts()?;
    let key = (face, px.to_bits(), c);
    let mut cache = GLYPHS.lock().unwrap_or_else(|e| e.into_inner());
    let cache = cache.get_or_insert_with(HashMap::new);
    if let Some(g) = cache.get(&key) {
        return Some(g.clone());
    }
    if cache.len() >= KEPT {
        cache.clear();
    }
    let (m, coverage) = fonts.faces[face as usize].rasterize(c, px);
    let g = std::sync::Arc::new(Glyph {
        left: m.xmin,
        bottom: m.ymin,
        width: m.width,
        height: m.height,
        advance: m.advance_width,
        coverage,
    });
    cache.insert(key, g.clone());
    Some(g)
}

/// The kerning between `a` and `b`, pixels.
pub(crate) fn kern(face: Face, px: f32, a: char, b: char) -> f32 {
    fonts().and_then(|f| f.faces[face as usize].horizontal_kern(a, b, px)).unwrap_or(0.0)
}

/// The height of a capital (of `H`) at `px`, for setting text in the middle of a box.
pub(crate) fn cap(face: Face, px: f32) -> f32 {
    glyph(face, px, 'H').map_or(px * 0.7, |g| (g.height as i32 + g.bottom) as f32)
}

/// How wide `text` is set at `px`, with `spacing` ems after each character but the last.
pub(crate) fn width(face: Face, px: f32, text: &str, spacing: f32) -> f32 {
    let mut w = 0.0;
    let mut last: Option<char> = None;
    for c in text.chars() {
        if let Some(p) = last {
            w += kern(face, px, p, c) + spacing * px;
        }
        w += glyph(face, px, c).map_or(0.0, |g| g.advance);
        last = Some(c);
    }
    w
}

/// `text` cut to `max` pixels wide, with an ellipsis where it was cut.
pub(crate) fn fit(face: Face, px: f32, text: &str, spacing: f32, max: f32) -> String {
    if width(face, px, text, spacing) <= max {
        return text.to_owned();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let cut: String = chars.iter().collect::<String>().trim_end().to_owned() + "\u{2026}";
        if width(face, px, &cut, spacing) <= max {
            return cut;
        }
    }
    String::new()
}

/// The words of `text` in lines no wider than `max` pixels; at most `lines`
/// of them, the last ending in an ellipsis if text was left out.
pub(crate) fn wrap(face: Face, px: f32, text: &str, max: f32, lines: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if lines == 0 {
        return out;
    }
    for word in text.split_whitespace() {
        let fits = out.last().is_some_and(|l| width(face, px, &format!("{l} {word}"), 0.0) <= max);
        if fits {
            let l = out.last_mut().expect("fits only with a line");
            l.push(' ');
            l.push_str(word);
        } else if out.len() == lines {
            // Full: the last line ends in an ellipsis where the text goes on.
            let last = out.last_mut().expect("lines > 0");
            let cut = fit(face, px, &format!("{last} {word}"), 0.0, max);
            *last = if cut.ends_with('\u{2026}') { cut } else { fit(face, px, &format!("{last}\u{2026}"), 0.0, max) };
            return out;
        } else {
            out.push(fit(face, px, word, 0.0, max));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapped_lines_stay_inside_and_the_last_ends_in_an_ellipsis() {
        if !ready() {
            return; // no fonts on this machine
        }
        let lines = wrap(Face::Body, 20.0, &"word ".repeat(200), 300.0, 3);
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().all(|l| width(Face::Body, 20.0, l, 0.0) <= 300.0));
        assert!(lines[2].ends_with('\u{2026}'));
        assert_eq!(wrap(Face::Body, 20.0, "two words", 300.0, 3), vec!["two words".to_owned()]);
        assert_eq!(fit(Face::Title, 16.0, "short", 0.0, 500.0), "short");
        assert!(width(Face::Title, 16.0, &fit(Face::Title, 16.0, &"long ".repeat(50), 0.0, 120.0), 0.0) <= 120.0);
    }

    #[test]
    fn glyphs_are_rasterised_at_the_output_s_size() {
        if !ready() {
            return;
        }
        // 16 units at 1080p (x1.2) and at 4K (x2.4): twice the pixels, not a scaled bitmap.
        let (a, b) = (glyph(Face::Title, 16.0 * 1.2, 'H').unwrap(), glyph(Face::Title, 16.0 * 2.4, 'H').unwrap());
        assert!(b.height + 2 >= 2 * a.height && b.height <= 2 * a.height + 2);
        assert!(b.coverage.iter().any(|&c| c == 255));
    }
}
