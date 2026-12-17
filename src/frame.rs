//! Full-screen images in the panel's native pixel format (RGB565).

use anyhow::{Context, Result};
use std::path::Path;

/// Axis-aligned rectangle in pixels (`w` and `h` are at least 1 when produced by this crate).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Rect {
    pub const fn new(x: u16, y: u16, w: u16, h: u16) -> Self {
        Self { x, y, w, h }
    }

    pub fn area(&self) -> u64 {
        u64::from(self.w) * u64::from(self.h)
    }

    /// Exclusive right edge.
    pub fn right(&self) -> u16 {
        self.x + self.w
    }

    /// Exclusive bottom edge.
    pub fn bottom(&self) -> u16 {
        self.y + self.h
    }

    pub fn union(&self, o: &Rect) -> Rect {
        let x0 = self.x.min(o.x);
        let y0 = self.y.min(o.y);
        let x1 = self.right().max(o.right());
        let y1 = self.bottom().max(o.bottom());
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }

    pub fn contains(&self, x: u16, y: u16) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
}

/// A full-screen image in RGB565, row-major.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Frame {
    pub width: u16,
    pub height: u16,
    pub pixels: Vec<u16>,
}

impl Frame {
    pub fn new(width: u16, height: u16, color: u16) -> Self {
        Self { width, height, pixels: vec![color; usize::from(width) * usize::from(height)] }
    }

    pub fn full_rect(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }

    #[inline]
    pub fn index(&self, x: u16, y: u16) -> usize {
        usize::from(y) * usize::from(self.width) + usize::from(x)
    }

    pub fn fill_rect(&mut self, r: Rect, color: u16) {
        for y in r.y..r.bottom() {
            let s = self.index(r.x, y);
            self.pixels[s..s + usize::from(r.w)].fill(color);
        }
    }

    /// Appends the rectangle as little-endian RGB565 bytes (the wire format).
    pub fn write_rect_le(&self, r: Rect, out: &mut Vec<u8>) {
        out.reserve(r.area() as usize * 2);
        for y in r.y..r.bottom() {
            let s = self.index(r.x, y);
            for &p in &self.pixels[s..s + usize::from(r.w)] {
                out.extend_from_slice(&p.to_le_bytes());
            }
        }
    }

    /// Copies `r` from `src` (same size) into `self`.
    pub fn copy_rect_from(&mut self, src: &Frame, r: Rect) {
        for y in r.y..r.bottom() {
            let s = self.index(r.x, y);
            let e = s + usize::from(r.w);
            self.pixels[s..e].copy_from_slice(&src.pixels[s..e]);
        }
    }

    /// Loads an image file and scales it to `width` x `height`, preserving aspect ratio.
    /// `fill` crops to cover the whole screen; otherwise it letterboxes on black.
    pub fn load_image(path: &Path, width: u16, height: u16, fill: bool) -> Result<Self> {
        let img = image::open(path).with_context(|| format!("reading {}", path.display()))?.to_rgb8();
        let (iw, ih) = (img.width() as f32, img.height() as f32);
        let (sw, sh) = (f32::from(width), f32::from(height));
        let scale = if fill { (sw / iw).max(sh / ih) } else { (sw / iw).min(sh / ih) };
        let nw = ((iw * scale).round() as u32).max(1);
        let nh = ((ih * scale).round() as u32).max(1);
        let scaled = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle);
        let mut frame = Frame::new(width, height, 0);
        let ox = (i64::from(width) - i64::from(nw)) / 2;
        let oy = (i64::from(height) - i64::from(nh)) / 2;
        for y in 0..i64::from(height) {
            for x in 0..i64::from(width) {
                let (sx, sy) = (x - ox, y - oy);
                if sx >= 0 && sy >= 0 && sx < i64::from(nw) && sy < i64::from(nh) {
                    let p = scaled.get_pixel(sx as u32, sy as u32).0;
                    let i = frame.index(x as u16, y as u16);
                    frame.pixels[i] = crate::protocol::rgb565(p[0], p[1], p[2]);
                }
            }
        }
        Ok(frame)
    }
}
