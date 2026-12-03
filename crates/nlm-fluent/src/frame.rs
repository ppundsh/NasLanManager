//! Display list: what to draw for one frame, in order. Shapes go to the software canvas, text
//! to the platform text renderer (GDI on Windows).

use crate::canvas::Canvas;
use crate::color::Rgb;
use crate::Rect;
use std::sync::atomic::{AtomicBool, Ordering};

static CJK_UI: AtomicBool = AtomicBool::new(false);

/// Use the Traditional Chinese UI face (Microsoft JhengHei UI) for text. Segoe UI Variable has
/// no CJK glyphs, and GDI's fallback for it spaces CJK characters too widely.
pub fn set_cjk_ui(on: bool) {
    CJK_UI.store(on, Ordering::Relaxed);
}

/// Text styles (doc §2 "字體").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Font {
    /// Page title, 18 pt semibold.
    Hero,
    /// Section title, 14 pt semibold.
    Section,
    /// Window title, 14 pt semibold.
    WindowTitle,
    /// Card title, 11 pt semibold.
    CardTitle,
    /// Body, buttons, menus: 10 pt.
    Body,
    /// Body semibold, 10 pt.
    BodyStrong,
    /// Descriptions and status: 9 pt.
    Caption,
    /// Segoe Fluent Icons at the given design-pixel size.
    Icon(u8),
}

impl Font {
    /// (point size, weight, face)
    pub fn spec(self) -> (f32, u32, &'static str) {
        let ui: &'static str = if CJK_UI.load(Ordering::Relaxed) {
            "Microsoft JhengHei UI"
        } else {
            "Segoe UI Variable Text"
        };
        match self {
            Font::Hero => (18.0, 600, ui),
            Font::Section | Font::WindowTitle => (14.0, 600, ui),
            Font::CardTitle => (11.0, 600, ui),
            Font::Body => (10.0, 400, ui),
            Font::BodyStrong => (10.0, 600, ui),
            Font::Caption => (9.0, 400, ui),
            // Icon sizes are pixels; 0.75 converts px to pt at 96 DPI.
            Font::Icon(px) => (px as f32 * 0.75, 400, "Segoe Fluent Icons"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextOp {
    pub rect: Rect,
    pub text: String,
    pub font: Font,
    pub color: Rgb,
    pub align: Align,
    /// Single line, vertically centred, with an ellipsis when too long. Otherwise wraps.
    pub single_line: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Clear {
        color: Rgb,
        alpha: f32,
    },
    Rect {
        rect: Rect,
        color: Rgb,
        alpha: f32,
    },
    RoundRect {
        rect: Rect,
        radii: [f32; 4],
        fill: Rgb,
        alpha: f32,
        border: Option<(Rgb, f32, f32)>,
    },
    Circle {
        cx: f32,
        cy: f32,
        radius: f32,
        color: Rgb,
        alpha: f32,
    },
    Stroke {
        points: Vec<(f32, f32)>,
        width: f32,
        color: Rgb,
        alpha: f32,
    },
    /// A soft drop shadow around a rounded box (dialogs).
    Shadow {
        rect: Rect,
        radius: f32,
        spread: i32,
        dy: i32,
        alpha: f32,
    },
    /// A filled polygon (icons).
    Polygon {
        points: Vec<(f32, f32)>,
        color: Rgb,
        alpha: f32,
    },
    Text(TextOp),
    /// Blurs what is already drawn in `rect` (flyout backdrop).
    Blur {
        rect: Rect,
        radius: i32,
    },
    /// Restricts later operations to a rectangle (`None` = whole surface).
    Clip(Option<Rect>),
}

#[derive(Debug, Default, Clone)]
pub struct Frame {
    pub ops: Vec<Op>,
}

impl Frame {
    pub fn clear(&mut self, color: Rgb, alpha: f32) {
        self.ops.push(Op::Clear { color, alpha });
    }

    pub fn rect(&mut self, rect: Rect, color: Rgb, alpha: f32) {
        self.ops.push(Op::Rect { rect, color, alpha });
    }

    pub fn round_rect(&mut self, rect: Rect, radius: f32, fill: Rgb, alpha: f32, border: Option<(Rgb, f32)>) {
        self.ops.push(Op::RoundRect {
            rect,
            radii: [radius; 4],
            fill,
            alpha,
            border: border.map(|(c, a)| (c, a, 1.0)),
        });
    }

    pub fn round_rect_ex(
        &mut self,
        rect: Rect,
        radii: [f32; 4],
        fill: Rgb,
        alpha: f32,
        border: Option<(Rgb, f32, f32)>,
    ) {
        self.ops.push(Op::RoundRect {
            rect,
            radii,
            fill,
            alpha,
            border,
        });
    }

    pub fn pill(&mut self, rect: Rect, color: Rgb, alpha: f32) {
        let r = rect.w.min(rect.h) as f32 / 2.0;
        self.ops.push(Op::RoundRect {
            rect,
            radii: [r; 4],
            fill: color,
            alpha,
            border: None,
        });
    }

    pub fn circle(&mut self, cx: f32, cy: f32, radius: f32, color: Rgb, alpha: f32) {
        self.ops.push(Op::Circle {
            cx,
            cy,
            radius,
            color,
            alpha,
        });
    }

    pub fn shadow(&mut self, rect: Rect, radius: f32, spread: i32, dy: i32, alpha: f32) {
        self.ops.push(Op::Shadow {
            rect,
            radius,
            spread,
            dy,
            alpha,
        });
    }

    pub fn polygon(&mut self, points: Vec<(f32, f32)>, color: Rgb, alpha: f32) {
        self.ops.push(Op::Polygon { points, color, alpha });
    }

    /// The Windows administrator ("UAC") shield in `rect` (square works best): the outline
    /// split in four, blue top-left and bottom-right, yellow the other two.
    pub fn uac_shield(&mut self, rect: Rect) {
        let (x, y, w, h) = (rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32);
        let side = w.min(h);
        let (x, y) = (x + (w - side) / 2.0, y + (h - side) / 2.0);
        let p = |u: f32, v: f32| (x + u * side, y + v * side);
        // Flat top, straight sides, then curving to a point (as the system icon).
        let mut outline = vec![p(0.10, 0.06), p(0.90, 0.06), p(0.90, 0.48)];
        // Quadratic curves down to the point: (0.90,0.48) → ctrl (0.90,0.82) → (0.50,0.97).
        let q = |t: f32, a: (f32, f32), c: (f32, f32), b: (f32, f32)| {
            let u = 1.0 - t;
            (
                u * u * a.0 + 2.0 * u * t * c.0 + t * t * b.0,
                u * u * a.1 + 2.0 * u * t * c.1 + t * t * b.1,
            )
        };
        for i in 1..=10 {
            let (u, v) = q(i as f32 / 10.0, (0.90, 0.48), (0.90, 0.82), (0.50, 0.97));
            outline.push(p(u, v));
        }
        for i in 1..=10 {
            let (u, v) = q(i as f32 / 10.0, (0.50, 0.97), (0.10, 0.82), (0.10, 0.48));
            outline.push(p(u, v));
        }
        let (cx, cy) = p(0.50, 0.44);
        let (blue, yellow) = (0x2F6BD8, 0xF2C230);
        let quads = [
            (
                Rect::new(
                    x.floor() as i32 - 1,
                    y.floor() as i32 - 1,
                    (cx - x + 1.0).ceil() as i32,
                    (cy - y + 1.0).ceil() as i32,
                ),
                blue,
            ),
            (
                Rect::new(
                    cx.floor() as i32,
                    y.floor() as i32 - 1,
                    side.ceil() as i32 + 2,
                    (cy - y + 1.0).ceil() as i32,
                ),
                yellow,
            ),
            (
                Rect::new(
                    x.floor() as i32 - 1,
                    cy.floor() as i32,
                    (cx - x + 1.0).ceil() as i32,
                    side.ceil() as i32 + 2,
                ),
                yellow,
            ),
            (
                Rect::new(
                    cx.floor() as i32,
                    cy.floor() as i32,
                    side.ceil() as i32 + 2,
                    side.ceil() as i32 + 2,
                ),
                blue,
            ),
        ];
        for (clip, color) in quads {
            self.ops.push(Op::Clip(Some(clip)));
            self.polygon(outline.clone(), color, 1.0);
        }
        self.ops.push(Op::Clip(None));
    }

    pub fn stroke(&mut self, points: Vec<(f32, f32)>, width: f32, color: Rgb, alpha: f32) {
        self.ops.push(Op::Stroke {
            points,
            width,
            color,
            alpha,
        });
    }

    pub fn text(&mut self, rect: Rect, text: impl Into<String>, font: Font, color: Rgb, align: Align) {
        let text = text.into();
        // Nothing to draw; GDI is also given no zero-length strings.
        if text.is_empty() {
            return;
        }
        self.ops.push(Op::Text(TextOp {
            rect,
            text,
            font,
            color,
            align,
            single_line: true,
        }));
    }

    pub fn paragraph(&mut self, rect: Rect, text: impl Into<String>, font: Font, color: Rgb) {
        let text = text.into();
        if text.is_empty() {
            return;
        }
        self.ops.push(Op::Text(TextOp {
            rect,
            text,
            font,
            color,
            align: Align::Left,
            single_line: false,
        }));
    }

    /// One Segoe Fluent Icons glyph centred in `rect`; `px` is in design pixels (scaled by the
    /// renderer like every font).
    pub fn glyph(&mut self, rect: Rect, code: char, px: u8, color: Rgb) {
        self.text(rect, code.to_string(), Font::Icon(px), color, Align::Center);
    }

    pub fn blur(&mut self, rect: Rect, radius: i32) {
        self.ops.push(Op::Blur { rect, radius });
    }

    pub fn clip(&mut self, rect: Option<Rect>) {
        self.ops.push(Op::Clip(rect));
    }

    /// Moves every operation by (dx, dy).
    pub fn translate(&mut self, dx: i32, dy: i32) {
        let (fx, fy) = (dx as f32, dy as f32);
        for op in &mut self.ops {
            match op {
                Op::Rect { rect, .. }
                | Op::RoundRect { rect, .. }
                | Op::Blur { rect, .. }
                | Op::Shadow { rect, .. } => *rect = rect.offset(dx, dy),
                Op::Text(t) => t.rect = t.rect.offset(dx, dy),
                Op::Circle { cx, cy, .. } => {
                    *cx += fx;
                    *cy += fy;
                }
                Op::Stroke { points, .. } | Op::Polygon { points, .. } => {
                    for p in points {
                        p.0 += fx;
                        p.1 += fy;
                    }
                }
                Op::Clip(Some(r)) => *r = r.offset(dx, dy),
                Op::Clip(None) | Op::Clear { .. } => {}
            }
        }
    }

    /// Appends `other` restricted to `clip`; clips inside `other` are intersected with it.
    pub fn append_clipped(&mut self, other: Frame, clip: Rect) {
        self.ops.push(Op::Clip(Some(clip)));
        for op in other.ops {
            match op {
                Op::Clip(Some(r)) => {
                    let r = r.intersect(&clip).unwrap_or(Rect::new(clip.x, clip.y, 0, 0));
                    self.ops.push(Op::Clip(Some(r)));
                }
                Op::Clip(None) => self.ops.push(Op::Clip(Some(clip))),
                other => self.ops.push(other),
            }
        }
        self.ops.push(Op::Clip(None));
    }

    pub fn append(&mut self, other: Frame) {
        self.ops.extend(other.ops);
    }
}

/// Executes one shape operation on the canvas. Text operations are ignored here.
pub fn draw_shape(canvas: &mut Canvas<'_>, op: &Op) {
    match op {
        Op::Clear { color, alpha } => canvas.clear(*color, *alpha),
        Op::Rect { rect, color, alpha } => canvas.fill_rect(*rect, *color, *alpha),
        Op::RoundRect {
            rect,
            radii,
            fill,
            alpha,
            border,
        } => canvas.round_rect(*rect, *radii, *fill, *alpha, *border),
        Op::Circle {
            cx,
            cy,
            radius,
            color,
            alpha,
        } => canvas.circle(*cx, *cy, *radius, *color, *alpha),
        Op::Stroke {
            points,
            width,
            color,
            alpha,
        } => canvas.stroke(points, *width, *color, *alpha),
        Op::Polygon { points, color, alpha } => canvas.fill_polygon(points, *color, *alpha),
        Op::Shadow {
            rect,
            radius,
            spread,
            dy,
            alpha,
        } => canvas.shadow(*rect, *radius, *spread, *dy, *alpha),
        Op::Clip(r) => canvas.set_clip(*r),
        Op::Blur { rect, radius } => canvas.blur(*rect, *radius),
        Op::Text(_) => {}
    }
}

/// Text measurement, provided by the platform.
pub trait Measure {
    fn text_width(&self, text: &str, font: Font) -> i32;
}

/// Rough measurement for tests: average glyph width from the point size.
pub struct ApproxMeasure {
    pub dpi: u32,
}

impl Measure for ApproxMeasure {
    fn text_width(&self, text: &str, font: Font) -> i32 {
        let (pt, _, _) = font.spec();
        let px = pt * self.dpi as f32 / 72.0;
        text.chars()
            .map(|c| if c.is_ascii() { px * 0.55 } else { px })
            .sum::<f32>()
            .round() as i32
    }
}
