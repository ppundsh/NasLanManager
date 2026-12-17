//! Premultiplied 32-bit software canvas with anti-aliased (signed-distance) shapes.
//!
//! Pixels are `0xAARRGGBB` with premultiplied color, which is the layout of a top-down 32-bit
//! DIB on little-endian Windows (bytes B, G, R, A).

use crate::color::{b, g, r, Rgb};
use crate::Rect;

pub struct Canvas<'a> {
    pub w: i32,
    pub h: i32,
    pub px: &'a mut [u32],
    clip: Rect,
}

#[inline]
fn premul(c: Rgb, a: f32) -> u32 {
    let a = a.clamp(0.0, 1.0);
    let pa = (a * 255.0 + 0.5) as u32;
    let pr = (r(c) as f32 * a + 0.5) as u32;
    let pg = (g(c) as f32 * a + 0.5) as u32;
    let pb = (b(c) as f32 * a + 0.5) as u32;
    (pa << 24) | (pr << 16) | (pg << 8) | pb
}

#[inline]
fn over(dst: u32, src: u32) -> u32 {
    let sa = src >> 24;
    if sa == 255 {
        return src;
    }
    if sa == 0 {
        return dst;
    }
    let inv = 255 - sa;
    let ch = |shift: u32| {
        let s = (src >> shift) & 0xFF;
        let d = (dst >> shift) & 0xFF;
        (s + (d * inv + 127) / 255).min(255) << shift
    };
    ch(24) | ch(16) | ch(8) | ch(0)
}

/// Signed distance from (px, py) to a rounded rectangle; negative inside.
fn sd_round_rect(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32, radii: [f32; 4]) -> f32 {
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let hw = (x1 - x0) * 0.5;
    let hh = (y1 - y0) * 0.5;
    // radii: top-left, top-right, bottom-right, bottom-left.
    let rad = match (px >= cx, py >= cy) {
        (false, false) => radii[0],
        (true, false) => radii[1],
        (true, true) => radii[2],
        (false, true) => radii[3],
    }
    .min(hw)
    .min(hh)
    .max(0.0);
    let qx = (px - cx).abs() - hw + rad;
    let qy = (py - cy).abs() - hh + rad;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - rad
}

fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (vx, vy) = (bx - ax, by - ay);
    let (wx, wy) = (px - ax, py - ay);
    let len2 = vx * vx + vy * vy;
    let t = if len2 > 0.0 {
        ((wx * vx + wy * vy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (dx, dy) = (wx - vx * t, wy - vy * t);
    (dx * dx + dy * dy).sqrt()
}

impl<'a> Canvas<'a> {
    pub fn new(w: i32, h: i32, px: &'a mut [u32]) -> Self {
        assert!(px.len() >= (w.max(0) * h.max(0)) as usize);
        Self {
            w,
            h,
            px,
            clip: Rect::new(0, 0, w, h),
        }
    }

    pub fn set_clip(&mut self, clip: Option<Rect>) {
        let full = Rect::new(0, 0, self.w, self.h);
        self.clip = clip.and_then(|c| c.intersect(&full)).unwrap_or(match clip {
            Some(_) => Rect::new(0, 0, 0, 0),
            None => full,
        });
    }

    pub fn get(&self, x: i32, y: i32) -> u32 {
        self.px[(y * self.w + x) as usize]
    }

    #[inline]
    fn blend(&mut self, x: i32, y: i32, src: u32) {
        let i = (y * self.w + x) as usize;
        self.px[i] = over(self.px[i], src);
    }

    pub fn clear(&mut self, color: Rgb, alpha: f32) {
        let v = premul(color, alpha);
        let c = self.clip;
        for y in c.y..c.bottom() {
            let row = (y * self.w) as usize;
            self.px[row + c.x as usize..row + c.right() as usize].fill(v);
        }
    }

    pub fn fill_rect(&mut self, rc: Rect, color: Rgb, alpha: f32) {
        let Some(c) = rc.intersect(&self.clip) else { return };
        let v = premul(color, alpha);
        for y in c.y..c.bottom() {
            self.span(y, c.x, c.right(), v);
        }
    }

    /// One premultiplied color over a row segment [x0, x1) (already clipped): opaque is a
    /// plain fill, otherwise the blend with the alpha worked out once.
    #[inline]
    fn span(&mut self, y: i32, x0: i32, x1: i32, v: u32) {
        if x1 <= x0 {
            return;
        }
        let row = (y * self.w) as usize;
        let s = &mut self.px[row + x0 as usize..row + x1 as usize];
        let sa = v >> 24;
        if sa == 255 {
            s.fill(v);
            return;
        }
        if sa == 0 {
            return;
        }
        let inv = 255 - sa;
        let (vb, vg, vr, va) = (v & 0xFF, (v >> 8) & 0xFF, (v >> 16) & 0xFF, v >> 24);
        for p in s {
            let d = *p;
            let ch = |s: u32, d: u32| (s + (d * inv + 127) / 255).min(255);
            *p = (ch(va, d >> 24) << 24)
                | (ch(vr, (d >> 16) & 0xFF) << 16)
                | (ch(vg, (d >> 8) & 0xFF) << 8)
                | ch(vb, d & 0xFF);
        }
    }

    /// A soft drop shadow around `rc` (radius `radius`), `spread` wide, moved down `dy`:
    /// computed once per pixel, and not under the box itself (it covers that).
    pub fn shadow(&mut self, rc: Rect, radius: f32, spread: i32, dy: i32, alpha: f32) {
        let s = Rect::new(rc.x, rc.y + dy, rc.w, rc.h);
        let Some(c) = s.inflate(spread).intersect(&self.clip) else {
            return;
        };
        let (x0, y0, x1, y1) = (s.x as f32, s.y as f32, s.right() as f32, s.bottom() as f32);
        // Fully under the box: skipped (rows and columns well inside it).
        let inner = rc.inflate(-(radius.ceil() as i32 + 1));
        let sp = spread.max(1) as f32;
        for y in c.y..c.bottom() {
            let (mut x, end) = (c.x, c.right());
            while x < end {
                if inner.contains(x, y) {
                    x = inner.right();
                    continue;
                }
                let d = sd_round_rect(x as f32 + 0.5, y as f32 + 0.5, x0, y0, x1, y1, [radius; 4]);
                if d < sp {
                    let k = (1.0 - d.max(0.0) / sp).clamp(0.0, 1.0);
                    let a = alpha * k * k * k;
                    if a > 0.002 {
                        self.blend(x, y, premul(0x000000, a));
                    }
                }
                x += 1;
            }
        }
    }

    /// Anti-aliased rounded rectangle with per-corner radii (tl, tr, br, bl) and an optional
    /// inner border `(color, alpha, width)`.
    pub fn round_rect(
        &mut self,
        rc: Rect,
        radii: [f32; 4],
        fill: Rgb,
        fill_alpha: f32,
        border: Option<(Rgb, f32, f32)>,
    ) {
        let Some(c) = rc.inflate(1).intersect(&self.clip) else {
            return;
        };
        let (x0, y0, x1, y1) = (rc.x as f32, rc.y as f32, rc.right() as f32, rc.bottom() as f32);
        // Away from the edges and corners every pixel is plain fill: one span per row there,
        // the distance only near the outline (most of a card's area is its inside).
        let bw = border.map_or(0.0, |b| b.2);
        let band = (radii.iter().cloned().fold(0.0f32, f32::max) + bw + 2.0).ceil() as i32;
        let inner = rc.inflate(-band);
        let fill_v = premul(fill, fill_alpha);
        for y in c.y..c.bottom() {
            let mut x = c.x;
            while x < c.right() {
                if inner.w > 0 && inner.h > 0 && y >= inner.y && y < inner.bottom() && x >= inner.x && x < inner.right()
                {
                    let to = inner.right().min(c.right());
                    self.span(y, x, to, fill_v);
                    x = to;
                    continue;
                }
                let d = sd_round_rect(x as f32 + 0.5, y as f32 + 0.5, x0, y0, x1, y1, radii);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    x += 1;
                    continue;
                }
                let (col, a) = match border {
                    Some((bc, ba, bw)) if bw > 0.0 => {
                        // 0 inside the fill, 1 within the border band, smoothed over ~1 px.
                        let t = (d + bw + 0.5).clamp(0.0, 1.0);
                        if t >= 1.0 {
                            (bc, ba)
                        } else if t <= 0.0 {
                            (fill, fill_alpha)
                        } else {
                            (crate::color::lerp(fill, bc, t), fill_alpha + (ba - fill_alpha) * t)
                        }
                    }
                    _ => (fill, fill_alpha),
                };
                self.blend(x, y, premul(col, a * cov));
                x += 1;
            }
        }
    }

    pub fn pill(&mut self, rc: Rect, fill: Rgb, alpha: f32) {
        let r = rc.w.min(rc.h) as f32 / 2.0;
        self.round_rect(rc, [r; 4], fill, alpha, None);
    }

    pub fn circle(&mut self, cx: f32, cy: f32, radius: f32, fill: Rgb, alpha: f32) {
        let rc = Rect::new((cx - radius).floor() as i32, (cy - radius).floor() as i32, 0, 0);
        let size = (radius * 2.0).ceil() as i32 + 1;
        let rc = Rect { w: size, h: size, ..rc };
        let Some(c) = rc.inflate(1).intersect(&self.clip) else {
            return;
        };
        for y in c.y..c.bottom() {
            for x in c.x..c.right() {
                let dx = x as f32 + 0.5 - cx;
                let dy = y as f32 + 0.5 - cy;
                let cov = (0.5 - ((dx * dx + dy * dy).sqrt() - radius)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, premul(fill, alpha * cov));
                }
            }
        }
    }

    /// Anti-aliased polyline of the given stroke width (used for check marks).
    pub fn stroke(&mut self, points: &[(f32, f32)], width: f32, color: Rgb, alpha: f32) {
        if points.len() < 2 {
            return;
        }
        let half = width / 2.0;
        let minx = points.iter().map(|p| p.0).fold(f32::MAX, f32::min) - half - 1.0;
        let maxx = points.iter().map(|p| p.0).fold(f32::MIN, f32::max) + half + 1.0;
        let miny = points.iter().map(|p| p.1).fold(f32::MAX, f32::min) - half - 1.0;
        let maxy = points.iter().map(|p| p.1).fold(f32::MIN, f32::max) + half + 1.0;
        let rc = Rect::new(
            minx as i32,
            miny as i32,
            (maxx - minx) as i32 + 1,
            (maxy - miny) as i32 + 1,
        );
        let Some(c) = rc.intersect(&self.clip) else { return };
        // Each pixel takes the coverage of its nearest segment and is blended once (joints
        // are not darkened). Each segment is measured only inside its own box, so a chart
        // line with thousands of segments costs about its length, not segments × box
        // (2026-12-17: a 30-day UPS chart took seconds a frame).
        let mut cov = vec![0f32; (c.w * c.h) as usize];
        for s in points.windows(2) {
            let (ax, ay, bx, by) = (s[0].0, s[0].1, s[1].0, s[1].1);
            let sx0 = ((ax.min(bx) - half - 1.0) as i32).max(c.x);
            let sx1 = ((ax.max(bx) + half + 1.0) as i32 + 1).min(c.right());
            let sy0 = ((ay.min(by) - half - 1.0) as i32).max(c.y);
            let sy1 = ((ay.max(by) + half + 1.0) as i32 + 1).min(c.bottom());
            for y in sy0..sy1 {
                let row = ((y - c.y) * c.w) as usize;
                for x in sx0..sx1 {
                    let d = sd_segment(x as f32 + 0.5, y as f32 + 0.5, ax, ay, bx, by);
                    let v = (half + 0.5 - d).clamp(0.0, 1.0);
                    let slot = &mut cov[row + (x - c.x) as usize];
                    if v > *slot {
                        *slot = v;
                    }
                }
            }
        }
        for y in c.y..c.bottom() {
            let row = ((y - c.y) * c.w) as usize;
            for x in c.x..c.right() {
                let v = cov[row + (x - c.x) as usize];
                if v > 0.0 {
                    self.blend(x, y, premul(color, alpha * v));
                }
            }
        }
    }

    /// Filled polygon (even-odd), anti-aliased by 4 × 4 supersampling; for small icons.
    pub fn fill_polygon(&mut self, points: &[(f32, f32)], color: Rgb, alpha: f32) {
        if points.len() < 3 {
            return;
        }
        let minx = points.iter().map(|p| p.0).fold(f32::MAX, f32::min).floor();
        let maxx = points.iter().map(|p| p.0).fold(f32::MIN, f32::max).ceil();
        let miny = points.iter().map(|p| p.1).fold(f32::MAX, f32::min).floor();
        let maxy = points.iter().map(|p| p.1).fold(f32::MIN, f32::max).ceil();
        let rc = Rect::new(
            minx as i32,
            miny as i32,
            (maxx - minx) as i32 + 1,
            (maxy - miny) as i32 + 1,
        );
        let Some(c) = rc.intersect(&self.clip) else { return };
        let inside = |px: f32, py: f32| {
            let mut odd = false;
            let mut j = points.len() - 1;
            for i in 0..points.len() {
                let (xi, yi) = points[i];
                let (xj, yj) = points[j];
                if (yi > py) != (yj > py) && px < (xj - xi) * (py - yi) / (yj - yi) + xi {
                    odd = !odd;
                }
                j = i;
            }
            odd
        };
        for y in c.y..c.bottom() {
            for x in c.x..c.right() {
                let mut n = 0;
                for sy in 0..4 {
                    for sx in 0..4 {
                        if inside(x as f32 + (sx as f32 + 0.5) / 4.0, y as f32 + (sy as f32 + 0.5) / 4.0) {
                            n += 1;
                        }
                    }
                }
                if n > 0 {
                    self.blend(x, y, premul(color, alpha * n as f32 / 16.0));
                }
            }
        }
    }

    /// Composites every pixel onto an opaque base color (used when no Mica backdrop is
    /// active, so the window never turns into clear glass — doc §4).
    /// Three box-blur passes (≈ Gaussian) over `rc`, horizontally then vertically, on the
    /// premultiplied pixels (doc §9: the flyout's in-app acrylic).
    pub fn blur(&mut self, rc: Rect, radius: i32) {
        let Some(c) = rc.intersect(&self.clip) else { return };
        let r = radius.max(1);
        let (w, h) = (c.w as usize, c.h as usize);
        let mut buf: Vec<[u32; 4]> = Vec::with_capacity(w * h);
        for y in c.y..c.bottom() {
            for x in c.x..c.right() {
                let p = self.px[(y * self.w + x) as usize];
                buf.push([p >> 24, (p >> 16) & 255, (p >> 8) & 255, p & 255]);
            }
        }
        let pass = |buf: &mut Vec<[u32; 4]>, horizontal: bool| {
            let (n, lines) = if horizontal { (w, h) } else { (h, w) };
            let idx = |line: usize, i: usize| if horizontal { line * w + i } else { i * w + line };
            let mut tmp = vec![[0u32; 4]; n];
            for line in 0..lines {
                for (i, t) in tmp.iter_mut().enumerate() {
                    let mut acc = [0u32; 4];
                    let lo = i as i32 - r;
                    let hi = i as i32 + r;
                    for k in lo..=hi {
                        let k = k.clamp(0, n as i32 - 1) as usize;
                        let v = buf[idx(line, k)];
                        for ch in 0..4 {
                            acc[ch] += v[ch];
                        }
                    }
                    let d = (2 * r + 1) as u32;
                    *t = [acc[0] / d, acc[1] / d, acc[2] / d, acc[3] / d];
                }
                for (i, t) in tmp.iter().enumerate() {
                    buf[idx(line, i)] = *t;
                }
            }
        };
        for _ in 0..3 {
            pass(&mut buf, true);
            pass(&mut buf, false);
        }
        let mut i = 0;
        for y in c.y..c.bottom() {
            for x in c.x..c.right() {
                let [a, r_, g_, b_] = buf[i];
                self.px[(y * self.w + x) as usize] = (a << 24) | (r_ << 16) | (g_ << 8) | b_;
                i += 1;
            }
        }
    }

    pub fn flatten_onto(&mut self, base: Rgb) {
        let base = premul(base, 1.0);
        for p in self.px.iter_mut() {
            let src = *p;
            *p = over(base, src);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The old stroke: every pixel of the whole line's box against every segment.
    fn stroke_reference(c: &mut Canvas, points: &[(f32, f32)], width: f32, color: Rgb, alpha: f32) {
        let half = width / 2.0;
        let minx = points.iter().map(|p| p.0).fold(f32::MAX, f32::min) - half - 1.0;
        let maxx = points.iter().map(|p| p.0).fold(f32::MIN, f32::max) + half + 1.0;
        let miny = points.iter().map(|p| p.1).fold(f32::MAX, f32::min) - half - 1.0;
        let maxy = points.iter().map(|p| p.1).fold(f32::MIN, f32::max) + half + 1.0;
        let rc = Rect::new(
            minx as i32,
            miny as i32,
            (maxx - minx) as i32 + 1,
            (maxy - miny) as i32 + 1,
        );
        let Some(r) = rc.intersect(&c.clip) else { return };
        for y in r.y..r.bottom() {
            for x in r.x..r.right() {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let d = points
                    .windows(2)
                    .map(|s| sd_segment(px, py, s[0].0, s[0].1, s[1].0, s[1].1))
                    .fold(f32::MAX, f32::min);
                let cov = (half + 0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    c.blend(x, y, premul(color, alpha * cov));
                }
            }
        }
    }

    fn zigzag(n: usize, w: f32, h: f32) -> Vec<(f32, f32)> {
        let mut x: u32 = 0x1234_5678;
        (0..n)
            .map(|i| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (
                    5.0 + i as f32 * (w - 10.0) / n as f32,
                    5.0 + (x % 1000) as f32 / 1000.0 * (h - 10.0),
                )
            })
            .collect()
    }

    /// A long chart line (30 days, thousands of segments) draws exactly as before: each
    /// pixel takes the coverage of its nearest segment, blended once.
    #[test]
    fn stroke_matches_the_reference() {
        for (n, width) in [(2, 2.0), (5, 1.5), (300, 2.0), (1200, 1.0)] {
            let pts = zigzag(n, 300.0, 80.0);
            let (mut a, mut b) = (vec![0u32; 300 * 80], vec![0u32; 300 * 80]);
            Canvas::new(300, 80, &mut a).stroke(&pts, width, 0x3366cc, 0.9);
            stroke_reference(&mut Canvas::new(300, 80, &mut b), &pts, width, 0x3366cc, 0.9);
            let diff = a.iter().zip(&b).filter(|(x, y)| x != y).count();
            assert_eq!(diff, 0, "{n} points");
        }
    }

    /// Cost grows with the line's length, not with segments × box: 2400 segments across a
    /// 1000 × 200 chart stay fast (the old way took seconds in a debug build).
    #[test]
    fn long_strokes_are_fast() {
        let pts = zigzag(2400, 1000.0, 200.0);
        let mut buf = vec![0u32; 1000 * 200];
        let t = std::time::Instant::now();
        Canvas::new(1000, 200, &mut buf).stroke(&pts, 2.0, 0x3366cc, 1.0);
        assert!(t.elapsed() < std::time::Duration::from_millis(400), "{:?}", t.elapsed());
    }

    fn alpha(p: u32) -> u32 {
        p >> 24
    }

    #[test]
    fn premultiplied_blend() {
        let mut buf = vec![0u32; 4];
        let mut c = Canvas::new(2, 2, &mut buf);
        c.clear(0x000000, 1.0);
        c.fill_rect(Rect::new(0, 0, 1, 1), 0xFFFFFF, 0.5);
        assert_eq!(c.get(0, 0), 0xFF808080);
        assert_eq!(c.get(1, 1), 0xFF000000);
    }

    /// The span fast path draws exactly what the per-pixel distance does.
    #[test]
    fn round_rect_fast_path_matches_reference() {
        for (rc, radii, alpha, border) in [
            (Rect::new(3, 4, 90, 60), [8.0; 4], 1.0, Some((0x445566, 1.0, 1.0))),
            (Rect::new(0, 0, 70, 40), [4.0, 0.0, 6.0, 2.0], 0.6, None),
            (Rect::new(10, 10, 12, 12), [6.0; 4], 0.8, Some((0x112233, 0.5, 2.0))),
        ] {
            let (w, h) = (110, 80);
            let mut a = vec![0xFF20_2020u32; (w * h) as usize];
            Canvas::new(w, h, &mut a).round_rect(rc, radii, 0x8040C0, alpha, border);
            let mut b = vec![0xFF20_2020u32; (w * h) as usize];
            {
                let c = Canvas::new(w, h, &mut b);
                let (x0, y0, x1, y1) = (rc.x as f32, rc.y as f32, rc.right() as f32, rc.bottom() as f32);
                let mut c = c;
                for y in 0..h {
                    for x in 0..w {
                        let d = sd_round_rect(x as f32 + 0.5, y as f32 + 0.5, x0, y0, x1, y1, radii);
                        let cov = (0.5 - d).clamp(0.0, 1.0);
                        if cov <= 0.0 {
                            continue;
                        }
                        let (col, al) = match border {
                            Some((bc, ba, bw)) if bw > 0.0 => {
                                let t = (d + bw + 0.5).clamp(0.0, 1.0);
                                if t >= 1.0 {
                                    (bc, ba)
                                } else if t <= 0.0 {
                                    (0x8040C0, alpha)
                                } else {
                                    (crate::color::lerp(0x8040C0, bc, t), alpha + (ba - alpha) * t)
                                }
                            }
                            _ => (0x8040C0, alpha),
                        };
                        c.blend(x, y, premul(col, al * cov));
                    }
                }
            }
            assert!(a == b, "{rc:?}");
        }
    }

    #[test]
    fn rounded_rect_is_antialiased() {
        let mut buf = vec![0u32; 40 * 40];
        let mut c = Canvas::new(40, 40, &mut buf);
        c.round_rect(Rect::new(5, 5, 30, 30), [10.0; 4], 0xFFFFFF, 1.0, None);
        assert_eq!(alpha(c.get(20, 20)), 255);
        assert_eq!(alpha(c.get(5, 5)), 0, "corner is cut");
        assert_eq!(alpha(c.get(0, 20)), 0);
        let edge = alpha(c.get(7, 8));
        assert!(edge > 0 && edge < 255, "corner arc pixel is partial: {edge}");
    }

    #[test]
    fn blur_spreads_and_keeps_total() {
        let mut px = vec![0u32; 20 * 20];
        let mut c = Canvas::new(20, 20, &mut px);
        c.fill_rect(Rect::new(9, 9, 2, 2), 0xffffff, 1.0);
        c.blur(Rect::new(0, 0, 20, 20), 2);
        assert!(alpha(c.get(10, 10)) < 255 && alpha(c.get(10, 10)) > 0);
        assert!(alpha(c.get(6, 10)) > 0, "spread");
        assert_eq!(alpha(c.get(0, 0)), 0);
    }

    #[test]
    fn border_and_clip() {
        let mut buf = vec![0u32; 20 * 20];
        let mut c = Canvas::new(20, 20, &mut buf);
        c.set_clip(Some(Rect::new(0, 0, 10, 20)));
        c.round_rect(
            Rect::new(2, 2, 16, 16),
            [0.0; 4],
            0x000000,
            1.0,
            Some((0xFF0000, 1.0, 1.0)),
        );
        assert_eq!(c.get(2, 10) & 0xFFFFFF, 0xFF0000, "border pixel");
        assert_eq!(c.get(8, 10) & 0xFFFFFF, 0x000000, "fill pixel");
        assert_eq!(alpha(c.get(12, 10)), 0, "clipped");
    }

    #[test]
    fn flatten_makes_opaque() {
        let mut buf = vec![0u32; 1];
        let mut c = Canvas::new(1, 1, &mut buf);
        c.flatten_onto(0x102030);
        assert_eq!(c.get(0, 0), 0xFF102030);
    }
}
