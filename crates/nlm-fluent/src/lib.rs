//! Fluent UI toolkit for NasLanManager, following `cbxshell-rs/doc/ui-design.zh-TW.md`.
//!
//! The platform-neutral part (colors, theme tokens, metrics, animation, the premultiplied
//! software canvas and the display list) is tested on any OS. A frame is described as a
//! [`frame::Frame`] — an ordered list of shape and text operations — which the Windows host
//! (`win`) replays onto a 32-bit DIB: shapes through [`canvas::Canvas`], text through GDI
//! (`DrawThemeTextEx`, composited so alpha stays correct over the Mica backdrop).

pub mod anim;
pub mod canvas;
pub mod color;
pub mod flyout;
pub mod frame;
pub mod metrics;
pub mod textinput;
pub mod theme;
pub mod widgets;

#[cfg(windows)]
pub mod win;

/// Rectangle in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && py >= self.y && px < self.right() && py < self.bottom()
    }

    /// Grows (positive) or shrinks (negative) on every side.
    pub fn inflate(&self, d: i32) -> Self {
        Self {
            x: self.x - d,
            y: self.y - d,
            w: self.w + 2 * d,
            h: self.h + 2 * d,
        }
    }

    pub fn offset(&self, dx: i32, dy: i32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            ..*self
        }
    }

    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = self.right().min(o.right());
        let y1 = self.bottom().min(o.bottom());
        (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
    }
}
