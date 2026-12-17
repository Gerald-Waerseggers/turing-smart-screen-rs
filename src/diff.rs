//! Dirty-rectangle engine: finds the cheapest set of rectangles that covers every pixel that
//! differs between what the panel shows and the next frame.
//!
//! The panel accepts only ~128 KB/s, so bytes are the currency. Each blit costs its pixels
//! (2 bytes each) plus a fixed per-command cost; rectangles are merged whenever the union is
//! cheaper than sending them separately.
//!
//! Rectangles are snapped to a grid (4 px by default) and are at least 64 pixels, two full
//! 64-byte USB packets of pixel data, so tiny bitmaps the official app never sends are avoided.

use crate::frame::{Frame, Rect};

#[derive(Clone, Copy, Debug)]
pub struct DiffConfig {
    /// Edge of the square tiles used to localise changes.
    pub tile: u16,
    /// Fixed cost of one extra blit, in bytes of pixel data (on top of its 6-byte header). A
    /// blit is at least two paced USB writes (header, then pixels): ~0.5 ms each plus a 1 ms
    /// gap after each, ~3 ms, which is ~380 bytes of link time at the panel's 128 KB/s.
    pub command_cost: u32,
    /// Rectangles are expanded so that their edges fall on multiples of this many pixels.
    pub align: u16,
    /// Smaller rectangles are widened to at least this many pixels.
    pub min_pixels: u32,
}

impl Default for DiffConfig {
    fn default() -> Self {
        Self { tile: 8, command_cost: 384, align: 4, min_pixels: 64 }
    }
}

/// Widens (then heightens) `r` to at least `cfg.min_pixels`, staying on the grid and inside
/// `w` x `h`. Drawing the extra pixels from the new frame is harmless.
fn widen(mut r: Rect, cfg: &DiffConfig, w: u16, h: u16) -> Rect {
    let min = u64::from(cfg.min_pixels);
    let align = cfg.align.max(1);
    if r.area() >= min {
        return r;
    }
    let need_w = u16::try_from(min.div_ceil(u64::from(r.h))).unwrap_or(w);
    let new_w = need_w.div_ceil(align).saturating_mul(align).clamp(r.w, w);
    r.x = r.x.min(w - new_w);
    r.w = new_w;
    if r.area() < min {
        let need_h = u16::try_from(min.div_ceil(u64::from(r.w))).unwrap_or(h);
        let new_h = need_h.div_ceil(align).saturating_mul(align).clamp(r.h, h);
        r.y = r.y.min(h - new_h);
        r.h = new_h;
    }
    r
}

/// Expands `r` outward to the `align` grid, clamped to `w` x `h`.
fn snap(r: Rect, align: u16, w: u16, h: u16) -> Rect {
    if align <= 1 {
        return r;
    }
    let x0 = r.x / align * align;
    let y0 = r.y / align * align;
    let x1 = (r.right().div_ceil(align) * align).min(w);
    let y1 = (r.bottom().div_ceil(align) * align).min(h);
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

#[inline]
fn cost(r: &Rect, cfg: &DiffConfig) -> u64 {
    u64::from(cfg.command_cost) + 6 + r.area() * 2
}

/// Rectangles covering every pixel where `prev` and `next` differ. Empty when equal.
pub fn changed_rects(prev: &Frame, next: &Frame, cfg: &DiffConfig) -> Vec<Rect> {
    assert_eq!((prev.width, prev.height), (next.width, next.height), "frame size mismatch");
    let w = usize::from(next.width);
    let h = usize::from(next.height);
    let t = usize::from(cfg.tile.max(1));
    let tiles_x = w.div_ceil(t);
    let tiles_y = h.div_ceil(t);
    let mut tiles: Vec<Option<Rect>> = vec![None; tiles_x * tiles_y];
    let mut any = false;

    // Tight bounding box of the changed pixels inside each tile.
    for y in 0..h {
        let a = &prev.pixels[y * w..(y + 1) * w];
        let b = &next.pixels[y * w..(y + 1) * w];
        if a == b {
            continue;
        }
        any = true;
        let ty = y / t;
        for tx in 0..tiles_x {
            let x0 = tx * t;
            let x1 = (x0 + t).min(w);
            let (sa, sb) = (&a[x0..x1], &b[x0..x1]);
            if sa == sb {
                continue;
            }
            let first = sa.iter().zip(sb).position(|(p, q)| p != q).unwrap_or(0);
            let last = sa.iter().zip(sb).rposition(|(p, q)| p != q).unwrap_or(0);
            let span = Rect::new((x0 + first) as u16, y as u16, (last - first + 1) as u16, 1);
            let slot = &mut tiles[ty * tiles_x + tx];
            *slot = Some(match slot.take() {
                Some(r) => r.union(&span),
                None => span,
            });
        }
    }
    if !any {
        return Vec::new();
    }
    for r in tiles.iter_mut().flatten() {
        *r = snap(*r, cfg.align, next.width, next.height);
    }

    // Pass 1: merge dirty tiles along each tile row when the union is cheaper.
    let mut rows: Vec<Vec<Rect>> = Vec::with_capacity(tiles_y);
    for ty in 0..tiles_y {
        let mut segs: Vec<Rect> = Vec::new();
        for r in tiles[ty * tiles_x..(ty + 1) * tiles_x].iter().flatten() {
            if let Some(last) = segs.last_mut() {
                let u = last.union(r);
                if cost(&u, cfg) <= cost(last, cfg) + cost(r, cfg) {
                    *last = u;
                    continue;
                }
            }
            segs.push(*r);
        }
        rows.push(segs);
    }

    // Pass 2: grow rectangles downwards through consecutive tile rows.
    let mut done: Vec<Rect> = Vec::new();
    let mut open: Vec<Rect> = Vec::new();
    for segs in rows {
        let mut used = vec![false; open.len()];
        let mut next_open: Vec<Rect> = Vec::with_capacity(segs.len());
        for s in segs {
            let mut best: Option<(usize, u64)> = None;
            for (i, o) in open.iter().enumerate() {
                if used[i] {
                    continue;
                }
                let separate = cost(o, cfg) + cost(&s, cfg);
                let merged = cost(&o.union(&s), cfg);
                if merged <= separate && best.is_none_or(|(_, b)| separate - merged > b) {
                    best = Some((i, separate - merged));
                }
            }
            match best {
                Some((i, _)) => {
                    used[i] = true;
                    next_open.push(open[i].union(&s));
                }
                None => next_open.push(s),
            }
        }
        for (i, o) in open.into_iter().enumerate() {
            if !used[i] {
                done.push(o);
            }
        }
        open = next_open;
    }
    done.extend(open);

    // Pass 3: global greedy merge while it saves bytes (also removes overlaps).
    merge_greedy(&mut done, cfg);
    for r in done.iter_mut() {
        *r = widen(*r, cfg, next.width, next.height);
    }
    done
}

fn merge_greedy(rects: &mut Vec<Rect>, cfg: &DiffConfig) {
    if rects.len() > 256 {
        // Pathological frame (noise): one bounding box is close to optimal anyway.
        let all = rects.iter().skip(1).fold(rects[0], |a, r| a.union(r));
        rects.clear();
        rects.push(all);
        return;
    }
    loop {
        let mut best: Option<(usize, usize, u64)> = None;
        for i in 0..rects.len() {
            for j in i + 1..rects.len() {
                let separate = cost(&rects[i], cfg) + cost(&rects[j], cfg);
                let merged = cost(&rects[i].union(&rects[j]), cfg);
                if merged <= separate && best.is_none_or(|(_, _, b)| separate - merged > b) {
                    best = Some((i, j, separate - merged));
                }
            }
        }
        match best {
            Some((i, j, _)) => {
                rects[i] = rects[i].union(&rects[j]);
                rects.swap_remove(j);
            }
            None => break,
        }
    }
}

/// Bytes on the wire for a set of rectangles (headers + pixels).
pub fn wire_bytes(rects: &[Rect]) -> u64 {
    rects.iter().map(|r| 6 + r.area() * 2).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(seed: &mut u64) -> u64 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *seed >> 33
    }

    fn apply(prev: &Frame, next: &Frame, rects: &[Rect]) -> Frame {
        let mut out = prev.clone();
        for r in rects {
            out.copy_rect_from(next, *r);
        }
        out
    }

    #[test]
    fn identical_frames_need_nothing() {
        let a = Frame::new(320, 480, 7);
        assert!(changed_rects(&a, &a.clone(), &DiffConfig::default()).is_empty());
    }

    #[test]
    fn single_pixel_is_a_single_small_blit() {
        let a = Frame::new(320, 480, 0);
        let mut b = a.clone();
        let i = b.index(100, 200);
        b.pixels[i] = 0xFFFF;
        let exact = DiffConfig { align: 1, min_pixels: 1, ..DiffConfig::default() };
        assert_eq!(changed_rects(&a, &b, &exact), vec![Rect::new(100, 200, 1, 1)]);
        // Default: snapped to the 4 px grid.
        assert_eq!(changed_rects(&a, &b, &DiffConfig::default()), vec![Rect::new(100, 200, 16, 4)]);
    }

    #[test]
    fn distant_changes_stay_separate() {
        let a = Frame::new(320, 480, 0);
        let mut b = a.clone();
        b.fill_rect(Rect::new(10, 10, 20, 20), 1);
        b.fill_rect(Rect::new(280, 440, 20, 20), 2);
        let rects = changed_rects(&a, &b, &DiffConfig { align: 1, min_pixels: 1, ..DiffConfig::default() });
        assert_eq!(rects.len(), 2);
        assert_eq!(wire_bytes(&rects), 2 * (6 + 400 * 2));
    }

    #[test]
    fn nearby_changes_merge() {
        let a = Frame::new(320, 480, 0);
        let mut b = a.clone();
        b.fill_rect(Rect::new(10, 10, 4, 4), 1);
        b.fill_rect(Rect::new(15, 10, 4, 4), 1);
        let exact = DiffConfig { align: 1, min_pixels: 1, ..DiffConfig::default() };
        assert_eq!(changed_rects(&a, &b, &exact), vec![Rect::new(10, 10, 9, 4)]);
    }

    #[test]
    fn random_changes_are_always_fully_covered() {
        let mut seed = 42;
        for round in 0..60 {
            let mut a = Frame::new(320, 480, 0);
            for p in a.pixels.iter_mut() {
                *p = (lcg(&mut seed) & 3) as u16;
            }
            let mut b = a.clone();
            let blobs = 1 + round % 12;
            for _ in 0..blobs {
                let x = (lcg(&mut seed) % 300) as u16;
                let y = (lcg(&mut seed) % 460) as u16;
                let w = 1 + (lcg(&mut seed) % 20) as u16;
                let h = 1 + (lcg(&mut seed) % 20) as u16;
                b.fill_rect(Rect::new(x, y, w, h), 100 + round as u16);
            }
            for _ in 0..(round % 7) * 10 {
                let i = (lcg(&mut seed) % (320 * 480)) as usize;
                b.pixels[i] ^= 0x5555;
            }
            let cfg = DiffConfig {
                tile: [4, 8, 16][round % 3],
                command_cost: [0, 112, 400][round % 3],
                align: [1, 4, 8, 2][round % 4],
                min_pixels: [1, 32, 64, 32, 100][round % 5],
            };
            let rects = changed_rects(&a, &b, &cfg);
            for r in &rects {
                assert!(r.w > 0 && r.h > 0 && r.right() <= 320 && r.bottom() <= 480, "{r:?}");
                let al = cfg.align;
                assert!(r.x % al == 0 && r.y % al == 0 && r.w % al == 0 && r.h % al == 0, "{r:?} not on {al} px grid");
                assert!(r.area() >= u64::from(cfg.min_pixels), "{r:?} below {} px", cfg.min_pixels);
            }
            assert!(apply(&a, &b, &rects) == b, "round {round} not covered");
            assert!(wire_bytes(&rects) <= 6 + 320 * 480 * 2 + 64 * 1024, "round {round} too costly");
        }
    }
}
