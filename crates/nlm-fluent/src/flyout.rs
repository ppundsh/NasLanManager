//! Pop-up menu (doc §9 "彈出式選單"): fixed list of options, ComboBox-style placement (the
//! selected item lies exactly over the trigger button, moved into the window if needed),
//! grows from the selected row over 160 ms (cubic ease-in-out), opaque card backdrop,
//! items act on release, a press outside closes it. Trigger buttons are command-bar buttons
//! (§9.1, [`trigger`]).

use crate::anim::{ease_in_out_cubic, ease_out_cubic};
use crate::frame::{Align, Font, Frame, Measure};
use crate::metrics::scale;
use crate::theme::Theme;
use crate::widgets::Interaction;
use crate::Rect;
use std::time::{Duration, Instant};

/// Dropdown lists open over 0.14 s (Tor ui-design §6.3).
const OPEN_MS: u64 = 140;
const PRESS_MS: u64 = 120;
/// Filter menus: item height 28, padding 4.
const ITEM_H: i32 = 28;
const PAD: i32 = 4;
/// Popup menus open over 0.16 s, the content sliding at most 22 px (Tor ui-design §6.4).
const POPUP_MS: u64 = 160;
const POPUP_SLIDE: i32 = 22;
/// Popup menus: at least 140 wide, 4 px from their button, 8 px inside the window.
const POPUP_MIN_W: i32 = 140;
const POPUP_GAP: i32 = 4;
/// A separator's band: 4 above, the 1 px line, 4 below.
const SEP_H: i32 = 9;

/// A drop-down (choose a value: the selected row over the button) or a popup menu (actions:
/// below its button, or above it when there is no room).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dropdown,
    Popup { up: bool },
}

#[derive(Debug, Clone)]
pub struct Flyout {
    pub items: Vec<String>,
    pub selected: usize,
    /// Final rectangle (window coordinates of the page).
    rect: Rect,
    opened: Instant,
    pub hover: Option<usize>,
    pressed: Option<(usize, Instant)>,
    kind: Kind,
    /// Popup menus: each item's icon (Segoe Fluent Icons), if any.
    icons: Vec<Option<char>>,
    /// Popup menus: a separator goes before each of these item indices.
    separators: Vec<usize>,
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
        // Longest item + 34 (Tor ui-design §6.3).
        let w = (text_w + s(34)).max(anchor.w);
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
            kind: Kind::Dropdown,
            icons: Vec::new(),
            separators: Vec::new(),
        }
    }

    /// A popup menu of actions (Tor ui-design §6.4) for the menu button `anchor`: 4 px below
    /// it and left-aligned, above it when there is no room below, kept 8 px inside `bounds`;
    /// at least 140 wide. Items are (icon, text); a separator goes before each index in
    /// `separators`. Nothing is selected.
    pub fn popup(
        anchor: Rect,
        items: Vec<(Option<char>, String)>,
        separators: Vec<usize>,
        bounds: Rect,
        dpi: u32,
        measure: &dyn Measure,
        now: Instant,
    ) -> Self {
        let s = |v| scale(v, dpi);
        let icons: Vec<Option<char>> = items.iter().map(|i| i.0).collect();
        let lead = if icons.iter().any(Option::is_some) {
            s(32)
        } else {
            s(10)
        };
        let text_w = items
            .iter()
            .map(|(_, t)| measure.text_width(t, Font::Body))
            .max()
            .unwrap_or(0);
        let w = (lead + text_w + s(16) + 2 * s(PAD)).max(s(POPUP_MIN_W));
        let seps = separators.iter().filter(|&&i| i > 0 && i < items.len()).count() as i32;
        let h = items.len() as i32 * s(ITEM_H) + seps * s(SEP_H) + 2 * s(PAD);
        let margin = s(8);
        let below = anchor.bottom() + s(POPUP_GAP);
        let above = anchor.y - s(POPUP_GAP) - h;
        let up = below + h > bounds.bottom() - margin && above >= bounds.y + margin;
        let y = if up { above } else { below };
        let y = y.clamp(bounds.y + margin, (bounds.bottom() - margin - h).max(bounds.y + margin));
        let x = anchor
            .x
            .clamp(bounds.x + margin, (bounds.right() - margin - w).max(bounds.x + margin));
        Self {
            items: items.into_iter().map(|i| i.1).collect(),
            selected: usize::MAX,
            rect: Rect::new(x, y, w, h),
            opened: now,
            hover: None,
            pressed: None,
            kind: Kind::Popup { up },
            icons,
            separators,
        }
    }

    /// It opened above its button (a popup menu without room below).
    pub fn opens_up(&self) -> bool {
        matches!(self.kind, Kind::Popup { up: true })
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    pub fn item_rect(&self, i: usize, dpi: u32) -> Rect {
        let s = |v| scale(v, dpi);
        let seps = self.separators.iter().filter(|&&k| k > 0 && k <= i).count() as i32;
        Rect::new(
            self.rect.x + s(PAD),
            self.rect.y + s(PAD) + i as i32 * s(ITEM_H) + seps * s(SEP_H),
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

    fn open_ms(&self) -> u64 {
        match self.kind {
            Kind::Dropdown => OPEN_MS,
            Kind::Popup { .. } => POPUP_MS,
        }
    }

    pub fn animating(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.opened) < Duration::from_millis(self.open_ms())
            || self
                .pressed
                .is_some_and(|(_, at)| now.saturating_duration_since(at) < Duration::from_millis(PRESS_MS))
    }

    /// The visible part while it grows from the selected row.
    fn visible(&self, now: Instant, dpi: u32) -> Rect {
        let p = (now.saturating_duration_since(self.opened).as_secs_f32() * 1000.0 / OPEN_MS as f32).clamp(0.0, 1.0);
        let e = ease_in_out_cubic(p);
        let sel = self.item_rect(self.selected.min(self.items.len().saturating_sub(1)), dpi);
        let top = sel.y as f32 + (self.rect.y - sel.y) as f32 * e;
        let bottom = sel.bottom() as f32 + (self.rect.bottom() - sel.bottom()) as f32 * e;
        Rect::new(self.rect.x, top as i32, self.rect.w, (bottom - top).max(1.0) as i32)
    }

    /// A popup menu's visible part and how far its content is moved: the height grows from
    /// the button's side over 0.16 s while the content slides in from at most 22 px; no fade
    /// (Tor ui-design §6.4).
    pub fn popup_frame(&self, now: Instant, dpi: u32) -> (Rect, i32) {
        let p = (now.saturating_duration_since(self.opened).as_secs_f32() * 1000.0 / POPUP_MS as f32).clamp(0.0, 1.0);
        let e = ease_out_cubic(p);
        let h = ((self.rect.h as f32 * e).round() as i32).clamp(1, self.rect.h);
        let slide = ((1.0 - e) * scale(POPUP_SLIDE, dpi).min(self.rect.h) as f32).round() as i32;
        if self.opens_up() {
            (Rect::new(self.rect.x, self.rect.bottom() - h, self.rect.w, h), slide)
        } else {
            (Rect::new(self.rect.x, self.rect.y, self.rect.w, h), -slide)
        }
    }

    fn paint_popup(&self, f: &mut Frame, t: &Theme, dpi: u32, now: Instant) {
        let s = |v| scale(v, dpi);
        let (vis, dy) = self.popup_frame(now, dpi);
        let radius = s(crate::metrics::RADIUS_CARD) as f32;
        // bg_card, radius 8, a 1 px border and a [0, 6] / 18 shadow (Tor ui-design §6.4).
        f.shadow(vis, radius, s(18), s(6), 0.35);
        f.clip(Some(vis));
        let body = Rect::new(self.rect.x, self.rect.y + dy, self.rect.w, self.rect.h);
        f.round_rect(body, radius, t.card_bg, 1.0, Some((t.btn_border, 1.0)));
        let lead = if self.icons.iter().any(Option::is_some) {
            s(32)
        } else {
            s(10)
        };
        for &k in &self.separators {
            if k == 0 || k >= self.items.len() {
                continue;
            }
            let r = self.item_rect(k, dpi);
            f.rect(
                Rect::new(body.x + s(PAD), r.y + dy - s(SEP_H) + s(4), body.w - 2 * s(PAD), 1),
                t.divider,
                1.0,
            );
        }
        for (i, text) in self.items.iter().enumerate() {
            let mut r = self.item_rect(i, dpi);
            r.y += dy;
            let pressed = self.pressed.is_some_and(|(p, _)| p == i);
            if pressed || self.hover == Some(i) {
                f.round_rect(r, s(crate::metrics::RADIUS_BUTTON) as f32, t.btn_hover_bg, 1.0, None);
            }
            if let Some(Some(g)) = self.icons.get(i) {
                // Icon centre 17 in, text at 32 (Tor ui-design §6.4).
                f.glyph(Rect::new(r.x + s(17) - s(8), r.y, s(16), r.h), *g, 16, t.text_primary);
            }
            f.text(
                Rect::new(r.x + lead, r.y, (r.w - lead - s(8)).max(0), r.h),
                text.as_str(),
                Font::Body,
                t.text_primary,
                Align::Left,
            );
            if pressed {
                crate::widgets::press_overlay(f, r, t, dpi);
            }
        }
        f.clip(None);
    }

    pub fn paint(&self, f: &mut Frame, t: &Theme, dpi: u32, now: Instant) {
        if matches!(self.kind, Kind::Popup { .. }) {
            return self.paint_popup(f, t, dpi, now);
        }
        let s = |v| scale(v, dpi);
        let vis = self.visible(now, dpi);
        // Opaque card background with a 1 px border (§6.4); no backdrop blur.
        f.clip(Some(vis));
        f.round_rect(
            self.rect,
            s(crate::metrics::RADIUS_CARD) as f32,
            t.card_bg,
            1.0,
            Some((t.btn_border, 1.0)),
        );
        for (i, text) in self.items.iter().enumerate() {
            let r = self.item_rect(i, dpi);
            let pressed = self.pressed.is_some_and(|(p, _)| p == i);
            let hovered = self.hover == Some(i);
            let sel = i == self.selected;
            // Selected: accent α45; hovered (pressed looks the same): the control hover
            // colour (Tor ui-design §5.3). The global press mask follows the content.
            let radius = s(crate::metrics::RADIUS_BUTTON) as f32;
            if sel {
                f.round_rect(r, radius, t.accent.base, 45.0 / 255.0, None);
            }
            if pressed || hovered {
                f.round_rect(r, radius, t.btn_hover_bg, 1.0, None);
            }
            if sel {
                // A 3 px accent bar inside the 12 px text inset (left + 2, 5 in from top and
                // bottom); it shrinks 40 % while pressed (120 ms cubic).
                let k = match self.pressed {
                    Some((p, at)) if p == i => {
                        let q = now.saturating_duration_since(at).as_secs_f32() * 1000.0 / PRESS_MS as f32;
                        1.0 - 0.4 * ease_out_cubic(q)
                    }
                    _ => 1.0,
                };
                let ih = ((r.h - 2 * s(5)) as f32 * k) as i32;
                f.pill(
                    Rect::new(r.x + s(2), r.y + (r.h - ih) / 2, s(3).max(2), ih),
                    t.accent.base,
                    1.0,
                );
            }
            // Every item's text starts 12 in, selected or not (no room kept for a mark).
            f.text(
                Rect::new(r.x + s(12), r.y, r.w - s(16), r.h),
                text.as_str(),
                Font::Body,
                t.text_primary,
                Align::Left,
            );
            if pressed {
                crate::widgets::press_overlay(f, r, t, dpi);
            }
        }
        f.clip(None);
    }
}

/// Width of a trigger button for `label`: text + 40 (16 in, the chevron 14 from the right).
pub fn trigger_width(label: &str, dpi: u32, measure: &dyn Measure) -> i32 {
    measure.text_width(label, Font::Body) + scale(40, dpi)
}

/// Command-bar trigger (§9.1): no border; hover or open fills `btn_hover_bg`, pressed a
/// darker mix; label and a chevron.
/// `chevron` is the morphing chevron's progress (0 v … 1 ^, Tor ui-design §5.4).
#[allow(clippy::too_many_arguments)]
pub fn trigger(
    f: &mut Frame,
    rect: Rect,
    label: &str,
    state: Interaction,
    open: bool,
    chevron: f32,
    t: &Theme,
    dpi: u32,
) {
    let hover = if open { 1.0 } else { crate::widgets::hover_of(state) };
    trigger_with(f, rect, label, state, open, hover, chevron, t, dpi);
}

/// [`trigger`] with the hover as an amount 0..=1 (Tor ui-design §5.2): the fill fades in.
#[allow(clippy::too_many_arguments)]
pub fn trigger_with(
    f: &mut Frame,
    rect: Rect,
    label: &str,
    state: Interaction,
    open: bool,
    hover: f32,
    chevron: f32,
    t: &Theme,
    dpi: u32,
) {
    let s = |v| scale(v, dpi);
    // Pressed looks like hovered; the press mask goes on top (Tor ui-design §5.3).
    let pressed = state == Interaction::Pressed;
    let hover = if pressed || (open && state == Interaction::Normal) {
        1.0
    } else {
        hover
    };
    // The fill covers the trigger itself: 28 high, radius 6 (Tor ui-design §6.3).
    if hover > 0.0 && state != Interaction::Disabled {
        f.round_rect(
            rect,
            s(crate::metrics::RADIUS_CONTROL) as f32,
            t.btn_hover_bg,
            hover,
            None,
        );
    }
    let fg = match state {
        Interaction::Disabled => t.text_disabled,
        _ => crate::color::lerp(t.text_primary, t.text_bright, hover),
    };
    // Text 16 in (= list padding 4 + item inset 12, so the open list's selected text lies
    // over it); the chevron's centre 14 from the right (Tor ui-design §6.3).
    let cx = (rect.right() - s(14)) as f32;
    f.text(
        Rect::new(rect.x + s(16), rect.y, rect.w - s(16) - s(24), rect.h),
        label,
        Font::Body,
        fg,
        Align::Left,
    );
    crate::widgets::morph_chevron(
        f,
        cx,
        rect.y as f32 + rect.h as f32 / 2.0,
        chevron,
        4.0,
        t.text_secondary,
        dpi,
    );
    if pressed {
        crate::widgets::press_overlay(f, rect, t, dpi);
    }
}

/// Form ComboBox (WinUI ComboBox): a filled control background with a border like a
/// standard button, the value on the left and a chevron on the right; used for a choice
/// inside a form (the borderless [`trigger`] is for command bars).
#[allow(clippy::too_many_arguments)]
pub fn combo(
    f: &mut Frame,
    rect: Rect,
    label: &str,
    state: Interaction,
    open: bool,
    chevron: f32,
    t: &Theme,
    dpi: u32,
) {
    let s = |v| scale(v, dpi);
    let state = if open && state == Interaction::Normal {
        Interaction::Hover
    } else {
        state
    };
    let (bg, border, fg) = match state {
        Interaction::Hover | Interaction::Pressed => (t.btn_hover_bg, t.btn_hover_border, t.text_bright),
        Interaction::Disabled => (
            crate::color::lerp(t.btn_bg, t.card_bg, 0.5),
            t.btn_border,
            t.text_disabled,
        ),
        Interaction::Normal => (t.btn_bg, t.btn_border, t.text_primary),
    };
    // Radius 6 like every drop-down trigger (Tor ui-design §6.3).
    f.round_rect(
        rect,
        s(crate::metrics::RADIUS_CONTROL) as f32,
        bg,
        1.0,
        Some((border, 1.0)),
    );
    // Text 16 in, the chevron's centre 14 from the right (Tor ui-design §6.3).
    f.text(
        Rect::new(rect.x + s(16), rect.y, rect.w - s(16) - s(24), rect.h),
        label,
        Font::Body,
        fg,
        Align::Left,
    );
    let cy = rect.y as f32 + rect.h as f32 / 2.0;
    crate::widgets::morph_chevron(
        f,
        (rect.right() - s(14)) as f32,
        cy,
        chevron,
        4.0,
        t.text_secondary,
        dpi,
    );
    if state == Interaction::Pressed {
        crate::widgets::press_overlay(f, rect, t, dpi);
    }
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

    /// Dropdown text (Tor ui-design §6.3): every item's text starts 12 into the item, the
    /// selected one's accent bar sits inside those 12 px (left + 2, 3 wide, 5 in from top
    /// and bottom), so the selected text lies exactly over the trigger's text (16 in).
    #[test]
    fn item_text_lines_up_with_the_trigger() {
        let m = ApproxMeasure { dpi: 96 };
        let now = Instant::now();
        let t = Theme::new(true, crate::theme::Accent::default());
        let anchor = Rect::new(200, 300, 120, 28);
        let f = Flyout::open(anchor, items(), 1, Rect::new(0, 0, 800, 800), 96, &m, now);
        let mut frame = Frame::default();
        f.paint(&mut frame, &t, 96, now + Duration::from_millis(500));
        let texts: Vec<(Rect, String)> = frame
            .ops
            .iter()
            .filter_map(|o| match o {
                crate::frame::Op::Text(x) => Some((x.rect, x.text.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(texts.len(), 5);
        assert!(texts.iter().all(|(r, _)| r.x == anchor.x + 16), "{texts:?}");
        let sel = f.item_rect(1, 96);
        let bars: Vec<Rect> = frame
            .ops
            .iter()
            .filter_map(|o| match o {
                crate::frame::Op::RoundRect { rect, fill, .. } if *fill == t.accent.base && rect.w == 3 => Some(*rect),
                _ => None,
            })
            .collect();
        assert_eq!(bars, vec![Rect::new(sel.x + 2, sel.y + 5, 3, sel.h - 10)]);
        // The trigger's label starts 16 in; width = text + 40.
        let mut tf = Frame::default();
        trigger_with(&mut tf, anchor, "郵件", Interaction::Normal, false, 0.0, 0.0, &t, 96);
        let label = tf
            .ops
            .iter()
            .find_map(|o| match o {
                crate::frame::Op::Text(x) => Some(x.rect),
                _ => None,
            })
            .unwrap();
        assert_eq!(label.x, anchor.x + 16);
        assert_eq!(trigger_width("郵件", 96, &m), m.text_width("郵件", Font::Body) + 40);
        // The chevron is drawn, not a glyph: centre 14 from the right.
        let chevron = tf
            .ops
            .iter()
            .find_map(|o| match o {
                crate::frame::Op::Stroke { points, .. } => Some(points.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(chevron[1].0, (anchor.right() - 14) as f32);
    }

    /// Tor ui-design §6.4: a popup menu is 4 px under its button, left-aligned, at least 140
    /// wide, items 28 high in 4 px padding with 1 px separators; above the button when there
    /// is no room below; kept 8 px inside the window.
    #[test]
    fn popup_menu_placement() {
        let m = ApproxMeasure { dpi: 96 };
        let now = Instant::now();
        let bounds = Rect::new(0, 0, 800, 600);
        let items = || {
            vec![
                (Some('a'), "Mark all read".to_string()),
                (Some('b'), "Archive".to_string()),
                (Some('c'), "Delete".to_string()),
            ]
        };
        let anchor = Rect::new(500, 100, 100, 28);
        let f = Flyout::popup(anchor, items(), vec![2], bounds, 96, &m, now);
        let r = f.rect();
        assert_eq!((r.x, r.y), (500, 132), "4 px below, left-aligned");
        assert!(r.w >= 140);
        assert_eq!(r.h, 3 * 28 + 9 + 8, "items, one separator band, padding");
        assert!(!f.opens_up());
        assert_eq!(f.item_rect(0, 96).y, 136);
        assert_eq!(f.item_rect(1, 96).y, 164);
        assert_eq!(f.item_rect(2, 96).y, 201, "after the separator band");
        assert_eq!(f.item_at(510, 205, 96), Some(2));
        assert_eq!(f.item_at(510, 195, 96), None, "the separator is not an item");
        // No room below: it opens above.
        let low = Rect::new(500, 540, 100, 28);
        let f = Flyout::popup(low, items(), vec![], bounds, 96, &m, now);
        assert!(f.opens_up());
        assert_eq!(f.rect().bottom(), 536);
        // Near the right edge: moved left, 8 px in.
        let edge = Rect::new(760, 100, 30, 28);
        let f = Flyout::popup(edge, items(), vec![], bounds, 96, &m, now);
        assert_eq!(f.rect().right(), 792);
        // Without icons the text starts 10 in, with icons 32.
        let plain = Flyout::popup(anchor, vec![(None, "x".into())], vec![], bounds, 96, &m, now);
        assert_eq!(plain.rect().w, 140);
    }

    /// Tor ui-design §6.4: the popup grows over 0.16 s from its button's side while the
    /// content slides in from at most 22 px; no fade.
    #[test]
    fn popup_menu_grows_and_slides() {
        let m = ApproxMeasure { dpi: 96 };
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let bounds = Rect::new(0, 0, 800, 600);
        let items = vec![
            (None, "a".to_string()),
            (None, "b".to_string()),
            (None, "c".to_string()),
        ];
        let f = Flyout::popup(Rect::new(10, 10, 80, 28), items.clone(), vec![], bounds, 96, &m, t0);
        let (vis, dy) = f.popup_frame(t0, 96);
        assert_eq!((vis.y, vis.h, dy), (f.rect().y, 1, -22));
        let (vis, dy) = f.popup_frame(ms(80), 96);
        assert!(vis.h > f.rect().h / 2 && vis.h < f.rect().h, "{vis:?}");
        assert!(dy < 0 && dy > -22);
        assert_eq!(f.popup_frame(ms(160), 96), (f.rect(), 0));
        assert!(f.animating(ms(150)) && !f.animating(ms(161)));
        // Opening upwards it grows from the bottom.
        let up = Flyout::popup(Rect::new(10, 560, 80, 28), items, vec![], bounds, 96, &m, t0);
        let (vis, dy) = up.popup_frame(t0, 96);
        assert_eq!((vis.bottom(), dy), (up.rect().bottom(), 22));
        // No fade: the painted card is opaque.
        let mut fr = Frame::default();
        let t = Theme::new(true, crate::theme::Accent::default());
        f.paint(&mut fr, &t, 96, ms(40));
        assert!(fr.ops.iter().any(
            |o| matches!(o, crate::frame::Op::RoundRect { fill, alpha, .. } if *fill == t.card_bg && *alpha == 1.0)
        ));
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
        assert_eq!(OPEN_MS, 140, "dropdown list: 0.14 s (Tor ui-design §6.3)");
        // Ease-in-out: slow start (at 20 % of the time less than 20 % of the way).
        let early = f.visible(now + Duration::from_millis(32), 96);
        assert!(early.h < 28 + (f.rect().h - 28) / 5, "{early:?}");
        assert!(f.animating(now));
        let later = now + Duration::from_millis(200);
        assert_eq!(f.visible(later, 96), f.rect());
        assert!(!f.animating(later));
        let mut frame = Frame::default();
        let t = Theme::new(true, crate::theme::Accent::default());
        f.paint(&mut frame, &t, 96, later);
        assert!(!frame.ops.iter().any(|o| matches!(o, crate::frame::Op::Blur { .. })));
    }
}
