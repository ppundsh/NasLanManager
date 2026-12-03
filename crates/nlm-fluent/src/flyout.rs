//! Pop-up menu (doc §9 "彈出式選單"): fixed list of options, ComboBox-style placement (the
//! selected item lies exactly over the trigger button, moved into the window if needed),
//! grows from the selected row over 105 ms (quartic ease-out), in-app acrylic backdrop,
//! items act on release, a press outside closes it. Trigger buttons are command-bar buttons
//! (§9.1, [`trigger`]).

use crate::anim::{ease_out_cubic, ease_out_quart};
use crate::frame::{Align, Font, Frame, Measure};
use crate::metrics::scale;
use crate::theme::Theme;
use crate::widgets::Interaction;
use crate::Rect;
use std::time::{Duration, Instant};

const OPEN_MS: u64 = 105;
const PRESS_MS: u64 = 120;
/// Filter menus: item height 28, padding 4.
const ITEM_H: i32 = 28;
const PAD: i32 = 4;

#[derive(Debug, Clone)]
pub struct Flyout {
    pub items: Vec<String>,
    pub selected: usize,
    /// Final rectangle (window coordinates of the page).
    rect: Rect,
    opened: Instant,
    pub hover: Option<usize>,
    pressed: Option<(usize, Instant)>,
}

impl Flyout {
    /// Opens under `anchor` (the trigger button) inside `bounds` (the window area).
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        anchor: Rect,
        items: Vec<String>,
        selected: usize,
        bounds: Rect,
        dpi: u32,
        measure: &dyn Measure,
        now: Instant,
    ) -> Self {
        let s = |v| scale(v, dpi);
        let text_w = items
            .iter()
            .map(|t| measure.text_width(t, Font::Body))
            .max()
            .unwrap_or(0);
        let w = (text_w + s(2 * PAD + 32)).max(anchor.w);
        let h = items.len() as i32 * s(ITEM_H) + 2 * s(PAD);
        // The selected row sits over the anchor.
        let sel_top = s(PAD) + selected as i32 * s(ITEM_H);
        let mut y = anchor.y + (anchor.h - s(ITEM_H)) / 2 - sel_top;
        let margin = s(8);
        y = y.clamp(bounds.y + margin, (bounds.bottom() - margin - h).max(bounds.y + margin));
        let mut x = anchor.x;
        if x + w > bounds.right() - margin {
            x = (bounds.right() - margin - w).max(bounds.x + margin);
        }
        Self {
            items,
            selected,
            rect: Rect::new(x, y, w, h),
            opened: now,
            hover: None,
            pressed: None,
        }
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    fn item_rect(&self, i: usize, dpi: u32) -> Rect {
        let s = |v| scale(v, dpi);
        Rect::new(
            self.rect.x + s(PAD),
            self.rect.y + s(PAD) + i as i32 * s(ITEM_H),
            self.rect.w - 2 * s(PAD),
            s(ITEM_H),
        )
    }

    pub fn item_at(&self, x: i32, y: i32, dpi: u32) -> Option<usize> {
        (0..self.items.len()).find(|i| self.item_rect(*i, dpi).contains(x, y))
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.rect.contains(x, y)
    }

    pub fn press(&mut self, i: usize, now: Instant) {
        self.pressed = Some((i, now));
    }

    pub fn release(&mut self) {
        self.pressed = None;
    }

    pub fn animating(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.opened) < Duration::from_millis(OPEN_MS)
            || self
                .pressed
                .is_some_and(|(_, at)| now.saturating_duration_since(at) < Duration::from_millis(PRESS_MS))
    }

    /// The visible part while it grows from the selected row.
    fn visible(&self, now: Instant, dpi: u32) -> Rect {
        let p = (now.saturating_duration_since(self.opened).as_secs_f32() * 1000.0 / OPEN_MS as f32).clamp(0.0, 1.0);
        let e = ease_out_quart(p);
        let sel = self.item_rect(self.selected.min(self.items.len().saturating_sub(1)), dpi);
        let top = sel.y as f32 + (self.rect.y - sel.y) as f32 * e;
        let bottom = sel.bottom() as f32 + (self.rect.bottom() - sel.bottom()) as f32 * e;
        Rect::new(self.rect.x, top as i32, self.rect.w, (bottom - top).max(1.0) as i32)
    }

    pub fn paint(&self, f: &mut Frame, t: &Theme, dpi: u32, now: Instant) {
        let s = |v| scale(v, dpi);
        let vis = self.visible(now, dpi);
        // In-app acrylic: blur what is below, then the tint and border.
        f.clip(Some(vis));
        f.blur(self.rect, s(4));
        let tint = if t.dark { 0x2C2C2C } else { 0xF9F9F9 };
        f.round_rect(
            self.rect,
            s(8) as f32,
            tint,
            0xD8 as f32 / 255.0,
            Some((t.btn_border, 1.0)),
        );
        let (hover_a, press_a) = if t.dark {
            (16.0 / 255.0, 9.0 / 255.0)
        } else {
            (11.0 / 255.0, 6.0 / 255.0)
        };
        let pill = if t.dark { 0xFFFFFF } else { 0x000000 };
        for (i, text) in self.items.iter().enumerate() {
            let r = self.item_rect(i, dpi);
            let pressed = self.pressed.is_some_and(|(p, _)| p == i);
            let hovered = self.hover == Some(i);
            let sel = i == self.selected;
            if pressed {
                f.round_rect(r, s(4) as f32, pill, press_a, None);
            } else if hovered || sel {
                f.round_rect(r, s(4) as f32, pill, hover_a, None);
            }
            if sel {
                // 3 × 16 accent indicator; shrinks 40 % while pressed (120 ms cubic).
                let k = match self.pressed {
                    Some((p, at)) if p == i => {
                        let q = now.saturating_duration_since(at).as_secs_f32() * 1000.0 / PRESS_MS as f32;
                        1.0 - 0.4 * ease_out_cubic(q)
                    }
                    _ => 1.0,
                };
                let ih = (s(16) as f32 * k) as i32;
                f.pill(
                    Rect::new(r.x + s(2), r.y + (r.h - ih) / 2, s(3).max(2), ih),
                    t.accent.base,
                    1.0,
                );
            }
            f.text(
                Rect::new(r.x + s(14), r.y, r.w - s(18), r.h),
                text.as_str(),
                Font::Body,
                if pressed { t.text_secondary } else { t.text_primary },
                Align::Left,
            );
        }
        f.clip(None);
    }
}

/// Width of a trigger button for `label` (text, gap, chevron).
pub fn trigger_width(label: &str, dpi: u32, measure: &dyn Measure) -> i32 {
    measure.text_width(label, Font::Body) + scale(12 + 8 + 12 + 10, dpi)
}

/// Command-bar trigger (§9.1): no border; hover or open fills `btn_hover_bg`, pressed a
/// darker mix; label and a chevron.
pub fn trigger(f: &mut Frame, rect: Rect, label: &str, state: Interaction, open: bool, t: &Theme, dpi: u32) {
    let s = |v| scale(v, dpi);
    let state = if open && state == Interaction::Normal {
        Interaction::Hover
    } else {
        state
    };
    let bg = match state {
        Interaction::Hover => Some(t.btn_hover_bg),
        Interaction::Pressed => Some(crate::color::lerp(t.card_bg, t.btn_hover_bg, 0.55)),
        _ => None,
    };
    if let Some(bg) = bg {
        f.round_rect(
            Rect::new(rect.x, rect.y - s(2), rect.w, rect.h + s(4)),
            s(8) as f32,
            bg,
            1.0,
            None,
        );
    }
    let fg = match state {
        Interaction::Hover => t.text_bright,
        Interaction::Pressed => t.text_secondary,
        Interaction::Disabled => t.text_disabled,
        Interaction::Normal => t.text_primary,
    };
    let chevron = Rect::new(rect.right() - s(10) - s(12), rect.y, s(12), rect.h);
    f.text(
        Rect::new(rect.x + s(12), rect.y, chevron.x - rect.x - s(12), rect.h),
        label,
        Font::Body,
        fg,
        Align::Left,
    );
    // Segoe Fluent Icons ChevronDown.
    f.glyph(chevron, '\u{E70E}', 10, fg);
}

/// Form ComboBox (WinUI ComboBox): a filled control background with a border like a
/// standard button, the value on the left and a chevron on the right; used for a choice
/// inside a form (the borderless [`trigger`] is for command bars).
pub fn combo(f: &mut Frame, rect: Rect, label: &str, state: Interaction, open: bool, t: &Theme, dpi: u32) {
    let s = |v| scale(v, dpi);
    let state = if open && state == Interaction::Normal {
        Interaction::Hover
    } else {
        state
    };
    let (bg, border, fg) = match state {
        Interaction::Hover => (t.btn_hover_bg, t.btn_hover_border, t.text_bright),
        Interaction::Pressed => (t.sub_card_bg, t.btn_border, t.text_secondary),
        Interaction::Disabled => (
            crate::color::lerp(t.btn_bg, t.card_bg, 0.5),
            t.btn_border,
            t.text_disabled,
        ),
        Interaction::Normal => (t.btn_bg, t.btn_border, t.text_primary),
    };
    f.round_rect(rect, s(4) as f32, bg, 1.0, Some((border, 1.0)));
    let chevron = Rect::new(rect.right() - s(10) - s(12), rect.y, s(12), rect.h);
    f.text(
        Rect::new(rect.x + s(11), rect.y, chevron.x - rect.x - s(11), rect.h),
        label,
        Font::Body,
        fg,
        Align::Left,
    );
    f.glyph(chevron, '\u{E70E}', 10, t.text_secondary);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::ApproxMeasure;

    fn items() -> Vec<String> {
        ["全部", "郵件", "Syslog", "SNMP", "系統"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn selected_row_over_the_anchor_and_inside_the_window() {
        let m = ApproxMeasure { dpi: 96 };
        let now = Instant::now();
        let bounds = Rect::new(0, 0, 1000, 800);
        let anchor = Rect::new(500, 300, 100, 32);
        let f = Flyout::open(anchor, items(), 2, bounds, 96, &m, now);
        let sel = f.item_rect(2, 96);
        assert_eq!(
            sel.y + sel.h / 2,
            anchor.y + anchor.h / 2,
            "selected item over the button"
        );
        assert_eq!(f.item_at(sel.x + 5, sel.y + 5, 96), Some(2));
        // Near the top: moved down, not shortened.
        let top = Flyout::open(Rect::new(500, 4, 100, 32), items(), 4, bounds, 96, &m, now);
        assert!(top.rect().y >= 8);
        assert_eq!(top.rect().h, 5 * 28 + 8);
        // Near the right edge: moved left.
        let right = Flyout::open(Rect::new(960, 300, 100, 32), items(), 0, bounds, 96, &m, now);
        assert!(right.rect().right() <= 992);
    }

    #[test]
    fn grows_from_the_selected_row() {
        let m = ApproxMeasure { dpi: 96 };
        let now = Instant::now();
        let f = Flyout::open(
            Rect::new(100, 300, 100, 32),
            items(),
            2,
            Rect::new(0, 0, 800, 800),
            96,
            &m,
            now,
        );
        let start = f.visible(now, 96);
        assert_eq!(start.h, 28);
        assert!(f.animating(now));
        let later = now + Duration::from_millis(200);
        assert_eq!(f.visible(later, 96), f.rect());
        assert!(!f.animating(later));
        let mut frame = Frame::default();
        let t = Theme::new(true, crate::theme::Accent::default());
        f.paint(&mut frame, &t, 96, later);
        assert!(frame.ops.iter().any(|o| matches!(o, crate::frame::Op::Blur { .. })));
    }
}
