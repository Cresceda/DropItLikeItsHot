//! What the overlay's panels are drawn with: a picture of premultiplied
//! RGBA pixels (display values, as the swap chain's 8- and 10-bit buffers
//! hold them) and the DILIH look's pieces: fills, the cut corners, shapes
//! (the drop mark, arrows, the PlayStation symbols) and text.

use super::text::{self, Face};

/// The DILIH look's colours ("DILIH Heat").
pub(crate) const GRAPHITE: [u8; 3] = [0x12, 0x10, 0x14];
pub(crate) const EMBER: [u8; 3] = [0xFF, 0x5B, 0x1F];
pub(crate) const PINK: [u8; 3] = [0xFF, 0x3D, 0x8B];
pub(crate) const BONE: [u8; 3] = [0xF4, 0xEF, 0xEA];
pub(crate) const ASH: [u8; 3] = [0xB9, 0xB0, 0xB7];
/// Descriptions and prompt labels: between bone and ash.
pub(crate) const SOFT: [u8; 3] = [0xD9, 0xD2, 0xD7];
pub(crate) const DIVIDER: [u8; 3] = [0x2E, 0x29, 0x30];

/// A panel drawn: `width` x `height` premultiplied RGBA pixels, rows top to bottom.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Picture {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<[u8; 4]>,
}

impl Picture {
    /// A picture with nothing in it (see-through).
    #[cfg(test)]
    pub(crate) fn new(width: u32, height: u32) -> Picture {
        Picture { width, height, pixels: vec![[0; 4]; (width * height) as usize] }
    }

    /// A picture all `colour` at `alpha` (a panel's ground), made at once.
    pub(crate) fn filled(width: u32, height: u32, colour: [u8; 3], alpha: f32) -> Picture {
        let c = colour.map(|v| (f32::from(v) * alpha).round() as u8);
        let pixel = [c[0], c[1], c[2], (255.0 * alpha).round() as u8];
        Picture { width, height, pixels: vec![pixel; (width * height) as usize] }
    }

    /// `colour` at `alpha` (0 to 1) laid over pixel `at`.
    fn over_at(&mut self, at: usize, colour: [u8; 3], alpha: f32) {
        let p = &mut self.pixels[at];
        let keep = 1.0 - alpha;
        for n in 0..3 {
            p[n] = (f32::from(colour[n]) * alpha + f32::from(p[n]) * keep).round().min(255.0) as u8;
        }
        p[3] = (255.0 * alpha + f32::from(p[3]) * keep).round().min(255.0) as u8;
    }

    /// `colour` at `alpha` over the pixels from (x0, y0) to (x1, y1), each rounded to a pixel.
    pub(crate) fn fill(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, colour: [u8; 3], alpha: f32) {
        let clamp = |v: f32, max: u32| (v.round().max(0.0) as u32).min(max);
        let (x0, x1) = (clamp(x0, self.width), clamp(x1, self.width));
        let (y0, y1) = (clamp(y0, self.height), clamp(y1, self.height));
        for y in y0..y1 {
            for x in x0..x1 {
                self.over_at((y * self.width + x) as usize, colour, alpha);
            }
        }
    }

    /// `colour` at `alpha` over what `inside` holds in the box from (x0, y0)
    /// to (x1, y1), each pixel by how many of its 4 x 4 samples are inside.
    pub(crate) fn shape(&mut self, [x0, y0, x1, y1]: [f32; 4], colour: [u8; 3], alpha: f32, inside: impl Fn(f32, f32) -> bool) {
        let clamp = |v: f32, max: u32| (v.max(0.0) as u32).min(max);
        for y in clamp(y0.floor(), self.height)..clamp(y1.ceil(), self.height) {
            for x in clamp(x0.floor(), self.width)..clamp(x1.ceil(), self.width) {
                let mut n = 0;
                for sy in 0..4 {
                    for sx in 0..4 {
                        n += u32::from(inside(x as f32 + (sx as f32 + 0.5) / 4.0, y as f32 + (sy as f32 + 0.5) / 4.0));
                    }
                }
                if n > 0 {
                    self.over_at((y * self.width + x) as usize, colour, alpha * n as f32 / 16.0);
                }
            }
        }
    }

    /// A filled polygon (even-odd), points in pixels.
    pub(crate) fn polygon(&mut self, points: &[(f32, f32)], colour: [u8; 3], alpha: f32) {
        if points.len() < 3 {
            return;
        }
        let (mut b0, mut b1) = ((f32::MAX, f32::MAX), (f32::MIN, f32::MIN));
        for &(x, y) in points {
            b0 = (b0.0.min(x), b0.1.min(y));
            b1 = (b1.0.max(x), b1.1.max(y));
        }
        self.shape([b0.0, b0.1, b1.0, b1.1], colour, alpha, |x, y| inside(points, x, y));
    }

    /// The top-right and bottom-left corners cut off at 45 degrees, `cut`
    /// pixels along each side: what is past the line is taken away (its
    /// edge smoothed over a pixel).
    pub(crate) fn cut_corners(&mut self, cut: f32) {
        let (w, h) = (self.width as f32, self.height as f32);
        let (wi, hi, c) = (i64::from(self.width), i64::from(self.height), cut.ceil() as i64 + 2);
        for y in 0..self.height {
            let yi = i64::from(y);
            // Only the pixels near the two cut lines can lose any of themselves.
            let right = (yi + wi - c).clamp(0, wi)..wi;
            let left = 0..(yi + c - hi).clamp(0, right.start);
            for x in right.chain(left).map(|x| x as u32) {
                let k = corner_cover(w, h, cut, x as f32 + 0.5, y as f32 + 0.5);
                if k < 1.0 {
                    let p = &mut self.pixels[(y * self.width + x) as usize];
                    *p = p.map(|v| (f32::from(v) * k).round() as u8);
                }
            }
        }
    }

    /// `text` of `face` at `px` pixels to the em, its baseline at `baseline`,
    /// starting at `x`, `spacing` ems between characters; returns where it ends.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn text(&mut self, face: Face, px: f32, x: f32, baseline: f32, text: &str, colour: [u8; 3], spacing: f32) -> f32 {
        let mut pen = x;
        let mut last: Option<char> = None;
        for c in text.chars() {
            if let Some(p) = last {
                pen += text::kern(face, px, p, c) + spacing * px;
            }
            last = Some(c);
            let Some(g) = text::glyph(face, px, c) else { continue };
            let left = pen.round() as i32 + g.left;
            let top = baseline.round() as i32 - g.bottom - g.height as i32;
            for gy in 0..g.height {
                let y = top + gy as i32;
                if y < 0 || y >= self.height as i32 {
                    continue;
                }
                for gx in 0..g.width {
                    let xx = left + gx as i32;
                    let cover = g.coverage[gy * g.width + gx];
                    if cover == 0 || xx < 0 || xx >= self.width as i32 {
                        continue;
                    }
                    self.over_at((y as u32 * self.width + xx as u32) as usize, colour, f32::from(cover) / 255.0);
                }
            }
            pen += g.advance;
        }
        pen
    }
}

/// How much of the point (x, y) a panel `w` x `h` with its top-right and
/// bottom-left corners cut `cut` along each side keeps: 1 inside, 0 cut away,
/// between over the pixel at the cut's line.
pub(crate) fn corner_cover(w: f32, h: f32, cut: f32, x: f32, y: f32) -> f32 {
    // Past the line x - y = w - cut (top right), or y - x = h - cut (bottom left), by its distance.
    let over = ((x - y) - (w - cut)).max((y - x) - (h - cut)) / std::f32::consts::SQRT_2;
    (0.5 - over).clamp(0.0, 1.0)
}

/// Whether (x, y) is inside the polygon (even-odd).
fn inside(points: &[(f32, f32)], x: f32, y: f32) -> bool {
    let mut odd = false;
    let mut j = points.len() - 1;
    for i in 0..points.len() {
        let ((xi, yi), (xj, yj)) = (points[i], points[j]);
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            odd = !odd;
        }
        j = i;
    }
    odd
}

/// The drop mark (the mockup's SVG, a 26 x 32 box): a drop, and the flame-shaped
/// hollow in it, as polygons in that box's units.
pub(crate) fn mark() -> (Vec<(f32, f32)>, Vec<(f32, f32)>) {
    // M13 1 C13 1 2 13 2 20 a11 11 0 0 0 22 0 C24 13 13 1 13 1 Z (and the hollow: centre 13,22, radius 5).
    fn drop(top: f32, side: f32, ctrl_y: f32, cy: f32, r: f32) -> Vec<(f32, f32)> {
        let cubic = |p: [(f32, f32); 4], t: f32| {
            let u = 1.0 - t;
            let k = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
            (k.iter().zip(p).map(|(k, p)| k * p.0).sum::<f32>(), k.iter().zip(p).map(|(k, p)| k * p.1).sum::<f32>())
        };
        let mut pts = Vec::new();
        let (l, rr) = (13.0 - r, 13.0 + r);
        for i in 0..=12 {
            pts.push(cubic([(13.0, top), (13.0, top), (side, ctrl_y), (l, cy)], i as f32 / 12.0));
        }
        // The lower half circle from the left side to the right, through the bottom.
        for i in 1..16 {
            let a = std::f32::consts::PI * i as f32 / 16.0;
            pts.push((13.0 - r * a.cos(), cy + r * a.sin()));
        }
        for i in 0..=12 {
            pts.push(cubic([(rr, cy), (26.0 - side, ctrl_y), (13.0, top), (13.0, top)], i as f32 / 12.0));
        }
        pts
    }
    (drop(1.0, 2.0, 13.0, 20.0, 11.0), drop(13.0, 8.0, 19.0, 22.0, 5.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_are_cut_at_45_degrees_top_right_and_bottom_left() {
        let (w, h, c) = (200.0, 100.0, 22.0);
        // The kept corners and the middle are whole.
        assert_eq!(corner_cover(w, h, c, 0.5, 0.5), 1.0);
        assert_eq!(corner_cover(w, h, c, w - 0.5, h - 0.5), 1.0);
        assert_eq!(corner_cover(w, h, c, 100.0, 50.0), 1.0);
        // The cut corners' pixels are gone.
        assert_eq!(corner_cover(w, h, c, w - 0.5, 0.5), 0.0);
        assert_eq!(corner_cover(w, h, c, 0.5, h - 0.5), 0.0);
        // On the line, half; a pixel in from it along the top edge, whole.
        assert!((corner_cover(w, h, c, w - c + 0.0, 0.0) - 0.5).abs() < 1e-4);
        assert_eq!(corner_cover(w, h, c, w - c - 1.0, 0.5), 1.0);
        assert_eq!(corner_cover(w, h, c, 0.5, h - c - 1.0), 1.0);
    }

    #[test]
    fn a_cut_picture_is_see_through_where_cut() {
        let mut p = Picture::new(64, 32);
        p.fill(0.0, 0.0, 64.0, 32.0, GRAPHITE, 0.92);
        p.cut_corners(10.0);
        assert_eq!(p.pixels[63][3], 0);
        assert_eq!(p.pixels[(31 * 64) as usize][3], 0);
        assert_eq!(p.pixels[0][3], (0.92f32 * 255.0).round() as u8);
        // Premultiplied: no channel above alpha.
        assert!(p.pixels.iter().all(|px| px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]));
    }

    #[test]
    fn the_mark_is_a_drop_with_a_hollow_inside_it() {
        let (outer, hollow) = mark();
        assert!(inside(&outer, 13.0, 25.0) && inside(&outer, 13.0, 4.0) && !inside(&outer, 1.0, 1.0));
        assert!(inside(&hollow, 13.0, 23.0) && !inside(&hollow, 13.0, 10.0));
        assert!(hollow.iter().all(|&(x, y)| inside(&outer, x, y)));
    }
}
