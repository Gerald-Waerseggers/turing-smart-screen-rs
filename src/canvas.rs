//! Small software renderer: anti-aliased shapes and cached glyphs on an RGB888 canvas.
//!
//! Everything is drawn at integer pixel positions with deterministic rasterisation, so an
//! unchanged widget produces bit-identical pixels and costs nothing on the wire.

use crate::frame::Frame;
use crate::protocol::rgb565;
use anyhow::{Result, anyhow};
use std::collections::HashMap;
use std::f32::consts::PI;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const BLACK: Rgb = Rgb(0, 0, 0);

    #[inline]
    pub fn lerp(self, o: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        let m = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t + 0.5) as u8;
        Rgb(m(self.0, o.0), m(self.1, o.1), m(self.2, o.2))
    }

    /// Parses `rrggbb` or `#rrggbb`.
    pub fn parse_hex(s: &str) -> Option<Rgb> {
        let s = s.trim_start_matches('#');
        if s.len() != 6 {
            return None;
        }
        let v = u32::from_str_radix(s, 16).ok()?;
        Some(Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
    }

    pub fn to_565(self) -> u16 {
        rgb565(self.0, self.1, self.2)
    }
}

pub struct Canvas {
    pub width: i32,
    pub height: i32,
    px: Vec<Rgb>,
}

impl Canvas {
    pub fn new(width: u16, height: u16, bg: Rgb) -> Self {
        Self { width: i32::from(width), height: i32::from(height), px: vec![bg; usize::from(width) * usize::from(height)] }
    }

    pub fn fill(&mut self, c: Rgb) {
        self.px.fill(c);
    }

    #[inline]
    pub fn blend(&mut self, x: i32, y: i32, c: Rgb, a: f32) {
        if a <= 0.0 || x < 0 || y < 0 || x >= self.width || y >= self.height {
            return;
        }
        let i = (y * self.width + x) as usize;
        self.px[i] = if a >= 1.0 { c } else { self.px[i].lerp(c, a) };
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgb) {
        let (x0, y0) = (x.max(0), y.max(0));
        let (x1, y1) = ((x + w).min(self.width), (y + h).min(self.height));
        for yy in y0..y1 {
            let row = (yy * self.width) as usize;
            self.px[row + x0 as usize..row + x1.max(x0) as usize].fill(c);
        }
    }

    /// Anti-aliased filled rounded rectangle.
    pub fn rounded_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgb) {
        let (hw, hh) = (w / 2.0, h / 2.0);
        let (cx, cy) = (x + hw, y + hh);
        let r = r.min(hw).min(hh);
        for py in (y.floor() as i32)..((y + h).ceil() as i32) {
            for px in (x.floor() as i32)..((x + w).ceil() as i32) {
                let qx = (px as f32 + 0.5 - cx).abs() - (hw - r);
                let qy = (py as f32 + 0.5 - cy).abs() - (hh - r);
                let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
                let d = outside + qx.max(qy).min(0.0) - r;
                self.blend(px, py, c, 0.5 - d);
            }
        }
    }

    /// Anti-aliased ring segment. Angles are in degrees, clockwise from 12 o'clock;
    /// the segment starts at `start` and spans `sweep` degrees.
    #[allow(clippy::too_many_arguments)]
    pub fn arc(&mut self, cx: f32, cy: f32, r_outer: f32, thickness: f32, start: f32, sweep: f32, c: Rgb, round_caps: bool) {
        if sweep <= 0.0 {
            return;
        }
        let sweep = sweep.min(360.0);
        let r_inner = r_outer - thickness;
        let r_mid = r_outer - thickness / 2.0;
        let half = thickness / 2.0;
        let cap = |deg: f32| {
            let a = deg.to_radians();
            (cx + r_mid * a.sin(), cy - r_mid * a.cos())
        };
        let (c0, c1) = (cap(start), cap(start + sweep));
        let x0 = (cx - r_outer - 1.0).floor() as i32;
        let x1 = (cx + r_outer + 1.0).ceil() as i32;
        let y0 = (cy - r_outer - 1.0).floor() as i32;
        let y1 = (cy + r_outer + 1.0).ceil() as i32;
        for py in y0..y1 {
            for px in x0..x1 {
                let (fx, fy) = (px as f32 + 0.5, py as f32 + 0.5);
                let (dx, dy) = (fx - cx, fy - cy);
                let d = (dx * dx + dy * dy).sqrt();
                let radial = ((d - r_inner).min(r_outer - d) + 0.5).clamp(0.0, 1.0);
                let mut cov = 0.0f32;
                if radial > 0.0 {
                    let theta = dx.atan2(-dy).to_degrees().rem_euclid(360.0);
                    let rel = (theta - start).rem_euclid(360.0);
                    let angular = if sweep >= 360.0 {
                        1.0
                    } else if rel <= sweep {
                        ((rel.min(sweep - rel)) * PI / 180.0 * d + 0.5).clamp(0.0, 1.0)
                    } else {
                        let out = (rel - sweep).min(360.0 - rel) * PI / 180.0 * d;
                        (0.5 - out).clamp(0.0, 1.0)
                    };
                    cov = radial * angular;
                }
                if round_caps && sweep < 360.0 {
                    for (ex, ey) in [c0, c1] {
                        let dc = ((fx - ex).powi(2) + (fy - ey).powi(2)).sqrt();
                        cov = cov.max((half - dc + 0.5).clamp(0.0, 1.0));
                    }
                }
                self.blend(px, py, c, cov);
            }
        }
    }

    pub fn to_frame(&self) -> Frame {
        Frame {
            width: self.width as u16,
            height: self.height as u16,
            pixels: self.px.iter().map(|p| p.to_565()).collect(),
        }
    }

    /// RGB888 copy of the canvas *after* RGB565 quantisation, i.e. what the panel shows.
    pub fn to_image(&self) -> image::RgbImage {
        let mut out = Vec::with_capacity(self.px.len() * 3);
        for p in &self.px {
            let v = p.to_565();
            let r = ((v >> 11) & 31) as u8;
            let g = ((v >> 5) & 63) as u8;
            let b = (v & 31) as u8;
            out.extend_from_slice(&[(r << 3) | (r >> 2), (g << 2) | (g >> 4), (b << 3) | (b >> 2)]);
        }
        image::RgbImage::from_raw(self.width as u32, self.height as u32, out).expect("canvas size")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

struct Glyph {
    metrics: fontdue::Metrics,
    bitmap: Vec<u8>,
}

/// Font faces with a glyph cache. Face indices follow the order given to [`Fonts::load`].
pub struct Fonts {
    faces: Vec<fontdue::Font>,
    cache: HashMap<(usize, char, u16), Glyph>,
    digit_width: HashMap<(usize, u16), f32>,
}

impl Fonts {
    pub fn load(paths: &[&Path]) -> Result<Self> {
        let mut faces = Vec::new();
        for p in paths {
            let bytes = std::fs::read(p).map_err(|e| anyhow!("reading font {}: {e}", p.display()))?;
            let font = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default())
                .map_err(|e| anyhow!("parsing font {}: {e}", p.display()))?;
            faces.push(font);
        }
        Ok(Self { faces, cache: HashMap::new(), digit_width: HashMap::new() })
    }

    /// The dashboard faces: Bahnschrift (labels), Segoe UI Semibold (values), Segoe UI.
    pub fn system() -> Result<Self> {
        let dir = std::env::var_os("WINDIR").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Windows".into());
        let fonts = dir.join("Fonts");
        let pick = |names: &[&str]| -> Result<std::path::PathBuf> {
            names
                .iter()
                .map(|n| fonts.join(n))
                .find(|p| p.exists())
                .ok_or_else(|| anyhow!("none of {names:?} found in {}", fonts.display()))
        };
        let ui = pick(&["bahnschrift.ttf", "segoeui.ttf", "arial.ttf"])?;
        let bold = pick(&["seguisb.ttf", "segoeuib.ttf", "arialbd.ttf"])?;
        let regular = pick(&["segoeui.ttf", "arial.ttf"])?;
        Self::load(&[&ui, &bold, &regular])
    }

    fn glyph(&mut self, face: usize, ch: char, px: u16) -> &Glyph {
        let font = &self.faces[face];
        self.cache.entry((face, ch, px)).or_insert_with(|| {
            let (metrics, bitmap) = font.rasterize(ch, f32::from(px));
            Glyph { metrics, bitmap }
        })
    }

    fn digit_cell(&mut self, face: usize, px: u16) -> f32 {
        if let Some(w) = self.digit_width.get(&(face, px)) {
            return *w;
        }
        let w = ('0'..='9')
            .map(|d| self.faces[face].metrics(d, f32::from(px)).advance_width)
            .fold(0.0, f32::max);
        self.digit_width.insert((face, px), w);
        w
    }

    fn advance(&mut self, face: usize, ch: char, px: u16, tabular: bool) -> f32 {
        if tabular && ch.is_ascii_digit() {
            self.digit_cell(face, px)
        } else {
            self.faces[face].metrics(ch, f32::from(px)).advance_width
        }
    }

    /// Width of `text` in pixels.
    pub fn width(&mut self, face: usize, px: u16, text: &str, tabular: bool) -> f32 {
        text.chars().map(|c| self.advance(face, c, px, tabular)).sum()
    }

    /// Draws `text` with its baseline at `baseline`. `tabular` gives all digits the same cell
    /// width so numbers do not jitter and only changed digits produce new pixels.
    /// Returns the drawn width.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        cv: &mut Canvas,
        face: usize,
        px: u16,
        x: f32,
        baseline: f32,
        text: &str,
        color: Rgb,
        align: Align,
        tabular: bool,
    ) -> f32 {
        let width = self.width(face, px, text, tabular);
        let mut pen = match align {
            Align::Left => x,
            Align::Center => x - width / 2.0,
            Align::Right => x - width,
        }
        .round();
        let base = baseline.round() as i32;
        for ch in text.chars() {
            let adv = self.advance(face, ch, px, tabular);
            let natural = self.faces[face].metrics(ch, f32::from(px)).advance_width;
            let offset = if tabular && ch.is_ascii_digit() { ((adv - natural) / 2.0).round() } else { 0.0 };
            let origin = (pen + offset) as i32;
            let g = self.glyph(face, ch, px);
            let (gw, gh) = (g.metrics.width as i32, g.metrics.height as i32);
            let gx = origin + g.metrics.xmin;
            let gy = base - g.metrics.ymin - gh;
            // Copy out so the canvas can be borrowed mutably.
            let bitmap = g.bitmap.clone();
            for yy in 0..gh {
                for xx in 0..gw {
                    let a = bitmap[(yy * gw + xx) as usize];
                    if a > 0 {
                        cv.blend(gx + xx, gy + yy, color, f32::from(a) / 255.0);
                    }
                }
            }
            pen += adv;
        }
        width
    }
}
