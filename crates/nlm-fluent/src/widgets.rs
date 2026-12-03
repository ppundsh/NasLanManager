//! Reusable controls drawn into a [`Frame`]: navigation rail, cards, buttons. Layout and hit
//! testing are platform-neutral; coordinates are physical pixels in the UI area (y = 0 is the
//! first row under the title bar).

use crate::anim::Tween;
use crate::color::{lerp, Rgb};
use crate::frame::{Align, Font, Frame};
use crate::metrics::{self as m, scale};
use crate::theme::Theme;
use crate::Rect;
use std::time::Instant;

// ---------------------------------------------------------------------------------------------
// Navigation rail (doc §7)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct NavItem {
    pub glyph: char,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RailHit {
    Toggle,
    Item(usize),
}

pub struct NavRail {
    pub items: Vec<NavItem>,
    pub selected: usize,
    collapsed: bool,
    /// 0 = expanded, 1 = collapsed.
    width: Tween,
    /// Selected index as a float, animated.
    indicator: Tween,
}

pub const GLYPH_MENU: char = '\u{E700}';

impl NavRail {
    pub fn new(items: Vec<NavItem>) -> Self {
        Self {
            items,
            selected: 0,
            collapsed: false,
            width: Tween::settled(0.0),
            indicator: Tween::settled(0.0),
        }
    }

    pub fn is_collapsed(&self) -> bool {
        self.collapsed
    }

    pub fn width(&self, dpi: u32, now: Instant) -> i32 {
        let full = scale(m::RAIL_W, dpi) as f32;
        let narrow = scale(m::RAIL_COLLAPSED_W, dpi) as f32;
        (full + (narrow - full) * self.width.value(now)).round() as i32
    }

    pub fn animating(&self, now: Instant) -> bool {
        !self.width.done(now) || !self.indicator.done(now)
    }

    pub fn toggle(&mut self, now: Instant) {
        self.collapsed = !self.collapsed;
        self.width.retarget(if self.collapsed { 1.0 } else { 0.0 }, 200, now);
    }

    pub fn select(&mut self, i: usize, now: Instant) {
        if i < self.items.len() && i != self.selected {
            self.selected = i;
            self.indicator.retarget(i as f32, 220, now);
        }
    }

    fn toggle_rect(dpi: u32) -> Rect {
        let (x, y, w, h) = m::RAIL_TOGGLE;
        Rect::new(scale(x, dpi), scale(y, dpi), scale(w, dpi), scale(h, dpi))
    }

    pub fn item_rect(&self, i: usize, dpi: u32, now: Instant) -> Rect {
        let inset = scale(m::RAIL_ITEM_INSET, dpi);
        let y = scale(m::RAIL_FIRST_ITEM_Y + m::RAIL_ITEM_STEP * i as i32, dpi);
        Rect::new(
            inset,
            y,
            (self.width(dpi, now) - inset * 2).max(scale(m::RAIL_ICON_COL_W, dpi)),
            scale(m::RAIL_ITEM_H, dpi),
        )
    }

    pub fn hit(&self, x: i32, y: i32, dpi: u32, now: Instant) -> Option<RailHit> {
        if Self::toggle_rect(dpi).contains(x, y) {
            return Some(RailHit::Toggle);
        }
        (0..self.items.len())
            .find(|&i| self.item_rect(i, dpi, now).contains(x, y))
            .map(RailHit::Item)
    }

    /// Draws the rail contents (its background is the window backdrop, drawn by the host).
    pub fn paint(
        &self,
        f: &mut Frame,
        t: &Theme,
        dpi: u32,
        now: Instant,
        hover: Option<RailHit>,
        pressed: Option<RailHit>,
    ) {
        let (a_hover, a_sel_hover) = t.rail_alphas();
        let rail_w = self.width(dpi, now);
        let progress = self.width.value(now);
        f.clip(Some(Rect::new(0, 0, rail_w, i32::MAX / 4)));

        // Toggle button.
        let tr = Self::toggle_rect(dpi);
        if hover == Some(RailHit::Toggle) || pressed == Some(RailHit::Toggle) {
            let a = if pressed == Some(RailHit::Toggle) {
                a_sel_hover
            } else {
                a_hover
            };
            f.round_rect(tr, scale(8, dpi) as f32, t.overlay, a, None);
        }
        f.glyph(tr, GLYPH_MENU, 16, t.text_primary);

        let icon_w = scale(m::RAIL_ICON_COL_W, dpi);
        for (i, item) in self.items.iter().enumerate() {
            let r = self.item_rect(i, dpi, now);
            let selected = i == self.selected;
            let is_hover = hover == Some(RailHit::Item(i));
            let is_pressed = pressed == Some(RailHit::Item(i));
            let alpha = match (selected, is_hover, is_pressed) {
                (_, _, true) => a_sel_hover,
                (true, true, _) => a_sel_hover,
                (true, false, _) | (false, true, _) => a_hover,
                _ => 0.0,
            };
            if alpha > 0.0 {
                f.round_rect(r, scale(8, dpi) as f32, t.overlay, alpha, None);
            }
            let text_color = if is_pressed {
                if t.dark {
                    0xA6A6A6
                } else {
                    0x666666
                }
            } else {
                t.text_primary
            };
            f.glyph(Rect::new(r.x, r.y, icon_w, r.h), item.glyph, 16, text_color);
            if progress < 0.5 {
                let lx = r.x + icon_w + scale(m::RAIL_LABEL_GAP, dpi);
                f.text(
                    Rect::new(lx, r.y, (r.right() - lx).max(0), r.h),
                    &item.label,
                    Font::Body,
                    text_color,
                    Align::Left,
                );
            }
        }

        // Selection indicator: 3 × 20 accent pill that slides and squeezes (doc §7).
        let pos = self.indicator.value(now);
        let p = self.indicator.progress(now);
        let squeeze = 1.0 - 0.45 * (std::f32::consts::PI * p).sin();
        let first = self.item_rect(0, dpi, now);
        let step = scale(m::RAIL_ITEM_STEP, dpi) as f32;
        let cy = first.y as f32 + first.h as f32 / 2.0 + pos * step;
        let h = scale(20, dpi) as f32 * squeeze;
        let w = scale(3, dpi).max(2);
        let ind = Rect::new(
            first.x + scale(3, dpi),
            (cy - h / 2.0).round() as i32,
            w,
            h.round() as i32,
        );
        f.pill(ind, t.accent.base, 1.0);
        f.clip(None);
    }
}

// ---------------------------------------------------------------------------------------------
// Cards and buttons (doc §6, §8.1)
// ---------------------------------------------------------------------------------------------

pub fn card(f: &mut Frame, rect: Rect, t: &Theme, dpi: u32) {
    f.round_rect(rect, scale(6, dpi) as f32, t.card_bg, 1.0, Some((t.card_border, 1.0)));
}

pub fn sub_card(f: &mut Frame, rect: Rect, t: &Theme, dpi: u32) {
    f.round_rect(
        rect,
        scale(3, dpi) as f32,
        t.sub_card_bg,
        1.0,
        Some((t.sub_card_border, 1.0)),
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Interaction {
    #[default]
    Normal,
    Hover,
    Pressed,
    Disabled,
}

/// Standard bordered button; `primary` uses the accent.
pub fn button(f: &mut Frame, rect: Rect, label: &str, primary: bool, state: Interaction, t: &Theme, dpi: u32) {
    let radius = scale(5, dpi) as f32 / 2.0 + 0.5;
    let (bg, border, fg): (Rgb, Rgb, Rgb) = match (primary, state) {
        (_, Interaction::Disabled) => (lerp(t.btn_bg, t.card_bg, 0.5), t.btn_border, t.text_disabled),
        (true, Interaction::Normal) => (t.accent.base, t.accent.base, t.accent.on_accent()),
        (true, Interaction::Hover) => (t.accent.hover(), t.accent.hover(), t.accent.on_accent()),
        (true, Interaction::Pressed) => (t.accent.pressed(), t.accent.pressed(), t.accent.on_accent()),
        (false, Interaction::Normal) => (t.btn_bg, t.btn_border, t.text_primary),
        (false, Interaction::Hover) => (t.btn_hover_bg, t.btn_hover_border, t.text_bright),
        (false, Interaction::Pressed) => (t.sub_card_bg, t.btn_border, t.text_secondary),
    };
    f.round_rect(rect, radius, bg, 1.0, Some((border, 1.0)));
    f.text(rect, label, Font::Body, fg, Align::Center);
}

/// Borderless command-bar button (doc §9.1).
/// Toggle switch (doc §8.3) in a 40 × 20 (design px) `rect`; `on` is the animation value
/// 0..=1 (see [`crate::anim::Approach`]).
pub fn toggle(f: &mut Frame, rect: Rect, on: f32, hover: bool, disabled: bool, t: &Theme, dpi: u32) {
    let v = on.clamp(0.0, 1.0);
    let (off_fill, off_alpha, off_border, off_knob) = if t.dark {
        (0x262222, 0.5, 0x9E9A9A, 0xCECECE)
    } else {
        (0xF5F5F5, 1.0, 0x606060, 0x606060)
    };
    let on_knob = if t.dark { 0x262222 } else { t.accent.on_accent() };
    let fill = lerp(off_fill, t.accent.base, v);
    let alpha = off_alpha + (1.0 - off_alpha) * v;
    let border = lerp(off_border, t.accent.base, v);
    let mut knob = lerp(off_knob, on_knob, v);
    let (fill, border) = if disabled {
        knob = lerp(knob, t.text_disabled, 0.6);
        (lerp(fill, t.card_bg, 0.5), lerp(border, t.card_bg, 0.5))
    } else {
        (fill, border)
    };
    let r = rect.h as f32 / 2.0;
    f.round_rect(rect, r, fill, alpha, Some((border, 1.0)));
    let k = dpi as f32 / 96.0;
    let mut radius = (5.0 + 1.5 * v) * k;
    if hover && !disabled {
        radius += 0.8 * k;
    }
    let cx = rect.x as f32 + (10.0 + 20.0 * v) * rect.w as f32 / 40.0;
    let cy = rect.y as f32 + rect.h as f32 / 2.0;
    f.circle(cx, cy, radius, knob, 1.0);
}

pub fn subtle_button(f: &mut Frame, rect: Rect, label: &str, state: Interaction, t: &Theme, dpi: u32) {
    let fg = match state {
        Interaction::Hover => t.text_bright,
        Interaction::Pressed => t.text_secondary,
        Interaction::Disabled => t.text_disabled,
        Interaction::Normal => t.text_primary,
    };
    let bg = match state {
        Interaction::Hover => Some(t.btn_hover_bg),
        Interaction::Pressed => Some(lerp(t.card_bg, t.btn_hover_bg, 0.55)),
        _ => None,
    };
    if let Some(bg) = bg {
        f.round_rect(rect.inflate(scale(2, dpi)), scale(8, dpi) as f32, bg, 1.0, None);
    }
    f.text(rect, label, Font::Body, fg, Align::Center);
}

/// Subtle icon button (doc §9.1 command bar): a Segoe Fluent Icons glyph, no border or
/// fill until pointed at.
pub fn icon_button(f: &mut Frame, rect: Rect, glyph: char, state: Interaction, t: &Theme, dpi: u32) {
    let (bg, fg) = match state {
        Interaction::Hover => (Some((t.btn_hover_bg, 1.0)), t.text_bright),
        Interaction::Pressed => (Some((t.btn_hover_bg, 0.55)), t.text_secondary),
        Interaction::Disabled => (None, t.text_disabled),
        Interaction::Normal => (None, t.text_primary),
    };
    if let Some((bg, a)) = bg {
        f.round_rect(rect, scale(4, dpi) as f32, bg, a, None);
    }
    f.glyph(rect, glyph, 14, fg);
}

/// Standard (neutral) button whose action needs administrator rights: the UAC shield, then
/// the label.
pub fn admin_button(
    f: &mut Frame,
    rect: Rect,
    label: &str,
    state: Interaction,
    t: &Theme,
    dpi: u32,
    m: &dyn crate::frame::Measure,
) {
    button(f, rect, "", false, state, t, dpi);
    let icon = scale(16, dpi);
    let gap = scale(8, dpi);
    let tw = m.text_width(label, Font::Body);
    let x = rect.x + (rect.w - icon - gap - tw).max(0) / 2;
    f.uac_shield(Rect::new(x, rect.y + (rect.h - icon) / 2, icon, icon));
    let fg = if state == Interaction::Disabled {
        t.text_disabled
    } else {
        t.text_primary
    };
    f.text(
        Rect::new(x + icon + gap, rect.y, tw + scale(4, dpi), rect.h),
        label,
        Font::Body,
        fg,
        Align::Left,
    );
}

/// Width of an [`admin_button`] for `label`.
pub fn admin_button_width(label: &str, dpi: u32, m: &dyn crate::frame::Measure) -> i32 {
    m.text_width(label, Font::Body) + scale(16 + 8 + 28, dpi)
}

/// The darkening under a dialog (doc §10): the page behind stays visible but clearly
/// set back.
pub fn scrim(f: &mut Frame, r: Rect, t: &Theme) {
    f.rect(r, 0x000000, scrim_alpha(t));
}

/// The scrim's opacity: the page stays readable behind it.
pub fn scrim_alpha(t: &Theme) -> f32 {
    if t.dark {
        0.5
    } else {
        0.3
    }
}

/// A dialog's box (doc §10) above the darkened page: a soft shadow all round (a little
/// lower than the box), then the card.
pub fn dialog_box(f: &mut Frame, r: Rect, t: &Theme, dpi: u32) {
    let radius = scale(8, dpi) as f32;
    // One pass (it used to be 28 stacked boxes): about 30 px wide, a little lower than the box.
    f.shadow(r, radius, scale(30, dpi), scale(8, dpi), 0.6);
    f.round_rect(r, radius, t.card_bg, 1.0, Some((t.card_border, 1.0)));
}

/// Tooltip (doc: a short name for an icon button) under `anchor`, its right edge on the
/// anchor's right edge.
pub fn tooltip(f: &mut Frame, anchor: Rect, text: &str, t: &Theme, dpi: u32, m: &dyn crate::frame::Measure) {
    let w = m.text_width(text, Font::Caption) + scale(18, dpi);
    let h = scale(28, dpi);
    let r = Rect::new((anchor.right() - w).max(0), anchor.bottom() + scale(6, dpi), w, h);
    f.round_rect(r, scale(4, dpi) as f32, t.sub_card_bg, 1.0, Some((t.card_border, 1.0)));
    f.text(r, text, Font::Caption, t.text_primary, Align::Center);
}

/// A vertical scrollbar: `track` on screen, `content` and `view` heights of what scrolls.
/// Clicking the track jumps there; the thumb can be dragged ([`ScrollBar::offset_at`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollBar {
    pub track: Rect,
    pub content: i32,
    pub view: i32,
}

impl ScrollBar {
    pub fn max(&self) -> i32 {
        (self.content - self.view).max(0)
    }

    pub fn needed(&self) -> bool {
        self.max() > 0 && self.track.h > 0
    }

    fn thumb_h(&self, dpi: u32) -> i32 {
        let h = (self.track.h as f32 * self.view as f32 / self.content.max(1) as f32) as i32;
        h.max(scale(30, dpi)).min(self.track.h)
    }

    pub fn thumb(&self, offset: i32, dpi: u32) -> Option<Rect> {
        if !self.needed() {
            return None;
        }
        let th = self.thumb_h(dpi);
        let y =
            self.track.y + ((self.track.h - th) as f32 * offset.clamp(0, self.max()) as f32 / self.max() as f32) as i32;
        Some(Rect::new(self.track.x, y, self.track.w, th))
    }

    /// The offset that puts the thumb's top at `thumb_y`.
    pub fn offset_at(&self, thumb_y: i32, dpi: u32) -> i32 {
        let room = (self.track.h - self.thumb_h(dpi)).max(1);
        let v = (thumb_y - self.track.y) as f32 * self.max() as f32 / room as f32;
        (v.round() as i32).clamp(0, self.max())
    }

    /// A press at `y`: on the thumb keeps the grab point, on the track jumps so the thumb is
    /// centered there. Returns (new offset, grab = y − thumb top).
    pub fn press(&self, y: i32, offset: i32, dpi: u32) -> (i32, i32) {
        match self.thumb(offset, dpi) {
            Some(th) if th.contains(th.x, y) && y >= th.y && y < th.bottom() => (offset, y - th.y),
            Some(th) => {
                let grab = th.h / 2;
                (self.offset_at(y - grab, dpi), grab)
            }
            None => (0, 0),
        }
    }

    /// Wider area that reacts to the pointer (the track is thin).
    pub fn hit_area(&self, dpi: u32) -> Rect {
        Rect::new(
            self.track.x - scale(4, dpi),
            self.track.y,
            self.track.w + scale(8, dpi),
            self.track.h,
        )
    }

    pub fn paint(&self, f: &mut Frame, offset: i32, active: bool, t: &Theme, dpi: u32) {
        let Some(thumb) = self.thumb(offset, dpi) else { return };
        let r = scale(3, dpi) as f32;
        f.round_rect(self.track, r, t.scrollbar_track, 1.0, Some((t.divider, 1.0)));
        f.round_rect(
            thumb.inflate(-1),
            r,
            if active { t.text_muted } else { t.scrollbar_thumb },
            1.0,
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Accent;
    use std::time::Duration;

    fn rail() -> NavRail {
        NavRail::new(
            ["a", "b", "c"]
                .iter()
                .map(|l| NavItem {
                    glyph: '\u{E80F}',
                    label: l.to_string(),
                })
                .collect(),
        )
    }

    #[test]
    fn rail_hit_testing_and_animation() {
        let t0 = Instant::now();
        let mut r = rail();
        assert_eq!(r.width(96, t0), 195);
        assert_eq!(r.hit(20, 10, 96, t0), Some(RailHit::Toggle));
        assert_eq!(r.hit(50, 48 + 44 + 5, 96, t0), Some(RailHit::Item(1)));
        assert_eq!(r.hit(50, 300, 96, t0), None);
        r.toggle(t0);
        assert!(r.animating(t0 + Duration::from_millis(50)));
        assert_eq!(r.width(96, t0 + Duration::from_millis(300)), 60);
        r.select(2, t0);
        assert_eq!(r.selected, 2);
    }

    #[test]
    fn rail_paints_labels_only_when_expanded() {
        let t0 = Instant::now();
        let mut r = rail();
        let theme = Theme::new(true, Accent::default());
        let mut f = Frame::default();
        r.paint(&mut f, &theme, 96, t0, None, None);
        let texts = |f: &Frame| {
            f.ops
                .iter()
                .filter(|o| matches!(o, crate::frame::Op::Text(t) if t.font == Font::Body))
                .count()
        };
        assert_eq!(texts(&f), 3);
        r.toggle(t0);
        let mut f2 = Frame::default();
        r.paint(&mut f2, &theme, 96, t0 + Duration::from_millis(400), None, None);
        assert_eq!(texts(&f2), 0);
    }

    #[test]
    fn scrollbar_geometry_and_drag() {
        let sb = ScrollBar {
            track: Rect::new(0, 100, 8, 400),
            content: 1600,
            view: 400,
        };
        assert_eq!(sb.max(), 1200);
        let th = sb.thumb(0, 96).unwrap();
        assert_eq!((th.y, th.h), (100, 100));
        assert_eq!(sb.thumb(1200, 96).unwrap().bottom(), 500);
        // Dragging the thumb to the middle of its room.
        assert_eq!(sb.offset_at(100 + 150, 96), 600);
        // Press on the thumb keeps the grab point; on the track jumps.
        assert_eq!(sb.press(130, 0, 96), (0, 30));
        let (off, grab) = sb.press(450, 0, 96);
        assert_eq!(grab, 50);
        assert_eq!(off, sb.offset_at(400, 96));
        // Fits: no scrollbar.
        let small = ScrollBar { content: 300, ..sb };
        assert!(small.thumb(0, 96).is_none());
    }
}
