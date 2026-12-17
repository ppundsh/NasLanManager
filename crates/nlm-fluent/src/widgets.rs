//! Reusable controls drawn into a [`Frame`]: navigation rail, cards, buttons. Layout and hit
//! testing are platform-neutral; coordinates are physical pixels in the UI area (y = 0 is the
//! first row under the title bar).

use crate::anim::{Fade, TimedSpring, Tween};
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
    /// Selected index as a float, following the selection on a critically damped spring
    /// (Tor ui-design §7.2).
    indicator: TimedSpring,
    /// Hover amount of each item, then of the menu button (Tor ui-design §5.2).
    hover: Vec<Fade>,
}

/// Selection indicator size in design pixels (Tor ui-design §7.2).
const INDICATOR_W: f32 = 3.5;
const INDICATOR_H: f32 = 16.0;
const INDICATOR_H_MAX: f32 = 24.0;

pub const GLYPH_MENU: char = '\u{E700}';

impl NavRail {
    pub fn new(items: Vec<NavItem>) -> Self {
        Self {
            items,
            selected: 0,
            collapsed: false,
            width: Tween::settled(0.0),
            indicator: TimedSpring::critical(0.0),
            hover: Vec::new(),
        }
    }

    /// Where the pointer is (or the pressed control): the hover fills fade towards it.
    pub fn set_hover(&mut self, hover: Option<RailHit>, now: Instant) {
        let n = self.items.len();
        self.hover.resize(n + 1, Fade::settled(0.0));
        for (i, fade) in self.hover.iter_mut().enumerate() {
            let on = match hover {
                Some(RailHit::Item(k)) => k == i,
                Some(RailHit::Toggle) => i == n,
                None => false,
            };
            fade.set(if on { 1.0 } else { 0.0 }, now);
        }
    }

    fn hover_amount(&self, i: usize, now: Instant) -> f32 {
        self.hover.get(i).map_or(0.0, |f| f.value(now))
    }

    pub fn width(&self, dpi: u32, now: Instant) -> i32 {
        let full = scale(m::RAIL_W, dpi) as f32;
        let narrow = scale(m::RAIL_COLLAPSED_W, dpi) as f32;
        (full + (narrow - full) * self.width.value(now)).round() as i32
    }

    pub fn animating(&self, now: Instant) -> bool {
        !self.width.done(now) || self.indicator.animating(now) || self.hover.iter().any(|h| h.animating(now))
    }

    pub fn toggle(&mut self, now: Instant) {
        self.collapsed = !self.collapsed;
        self.width.retarget(if self.collapsed { 1.0 } else { 0.0 }, 200, now);
    }

    pub fn select(&mut self, i: usize, now: Instant) {
        if i < self.items.len() && i != self.selected {
            self.selected = i;
            self.indicator.set_target(i as f32, now);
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
        // The hover fills fade (see `set_hover`); a pressed control counts as fully hovered.
        let _ = hover;
        let amount = |i: usize, pressed_here: bool| {
            if pressed_here {
                1.0
            } else {
                self.hover_amount(i, now)
            }
        };
        let toggle_amt = amount(self.items.len(), pressed == Some(RailHit::Toggle));
        if toggle_amt > 0.0 {
            f.round_rect(tr, scale(8, dpi) as f32, t.overlay, a_hover * toggle_amt, None);
        }
        f.glyph(tr, GLYPH_MENU, 16, t.text_primary);
        if pressed == Some(RailHit::Toggle) {
            press_overlay(f, tr, t, dpi);
        }

        let icon_w = scale(m::RAIL_ICON_COL_W, dpi);
        for (i, item) in self.items.iter().enumerate() {
            let r = self.item_rect(i, dpi, now);
            let selected = i == self.selected;
            let is_pressed = pressed == Some(RailHit::Item(i));
            // Pressed looks like hovered; the press mask is added at the end of the item.
            let (rest, hot) = if selected {
                (a_hover, a_sel_hover)
            } else {
                (0.0, a_hover)
            };
            let alpha = rest + (hot - rest) * amount(i, is_pressed);
            if alpha > 0.0 {
                f.round_rect(r, scale(8, dpi) as f32, t.overlay, alpha, None);
            }
            let text_color = t.text_primary;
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
            if is_pressed {
                press_overlay(f, r, t, dpi);
            }
        }

        // The one selection indicator (Tor ui-design §7.2): 3.5 wide, 16 tall (up to 24 while
        // it moves, by speed), radius 2, 3 px from the item's left edge, centred on the spring.
        let spring = self.indicator.at(now);
        let first = self.item_rect(0, dpi, now);
        let step = scale(m::RAIL_ITEM_STEP, dpi) as f32;
        let cy = first.y as f32 + first.h as f32 / 2.0 + spring.value * step;
        // Speed in design pixels per second; 34 px/s of it is one more pixel of height.
        let speed = spring.velocity.abs() * m::RAIL_ITEM_STEP as f32;
        let k = dpi as f32 / 96.0;
        let h = (INDICATOR_H + (speed / 34.0).min(INDICATOR_H_MAX - INDICATOR_H)) * k;
        let ind = Rect::new(
            first.x + scale(3, dpi),
            (cy - h / 2.0).round() as i32,
            (INDICATOR_W * k).round() as i32,
            h.round() as i32,
        );
        f.round_rect(ind, scale(m::RADIUS_INDICATOR, dpi) as f32, t.accent.base, 1.0, None);
        f.clip(None);
    }
}

// ---------------------------------------------------------------------------------------------
// Cards and buttons (doc §6, §8.1)
// ---------------------------------------------------------------------------------------------

pub fn card(f: &mut Frame, rect: Rect, t: &Theme, dpi: u32) {
    // Cards have no border and no shadow (§7.5).
    f.round_rect(rect, scale(m::RADIUS_CARD, dpi) as f32, t.card_bg, 1.0, None);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Interaction {
    #[default]
    Normal,
    Hover,
    Pressed,
    Disabled,
}

/// The global press mask (Tor ui-design §5.3): while the pointer is held on a control, one
/// rounded (radius 5) layer over it; the control keeps its hover look. Not on big areas
/// (taller than 120 and wider than 240 design px). Draw it last, over the control's content.
pub fn press_overlay(f: &mut Frame, rect: Rect, t: &Theme, dpi: u32) {
    if rect.h > scale(120, dpi) && rect.w > scale(240, dpi) {
        return;
    }
    let (color, alpha) = t.pressed_overlay();
    f.round_rect(rect, scale(m::RADIUS_BUTTON, dpi) as f32, color, alpha, None);
}

/// The hover amount a state stands for when nothing animates it.
pub fn hover_of(state: Interaction) -> f32 {
    if matches!(state, Interaction::Hover | Interaction::Pressed) {
        1.0
    } else {
        0.0
    }
}

/// Standard bordered button; `primary` uses the accent.
pub fn button(f: &mut Frame, rect: Rect, label: &str, primary: bool, state: Interaction, t: &Theme, dpi: u32) {
    button_with(f, rect, label, primary, state, hover_of(state), t, dpi);
}

/// [`button`] with the hover as an amount 0..=1 (a fade, Tor ui-design §5.2): the colours are
/// the mix of rest and hover. A pressed button looks hovered; the press mask goes on top.
#[allow(clippy::too_many_arguments)]
pub fn button_with(
    f: &mut Frame,
    rect: Rect,
    label: &str,
    primary: bool,
    state: Interaction,
    hover: f32,
    t: &Theme,
    dpi: u32,
) {
    let radius = scale(m::RADIUS_BUTTON, dpi) as f32;
    let hover = if state == Interaction::Pressed { 1.0 } else { hover };
    let mix = |rest: (Rgb, Rgb, Rgb), hov: (Rgb, Rgb, Rgb)| {
        (
            lerp(rest.0, hov.0, hover),
            lerp(rest.1, hov.1, hover),
            lerp(rest.2, hov.2, hover),
        )
    };
    let (bg, border, fg): (Rgb, Rgb, Rgb) = match (primary, state) {
        (_, Interaction::Disabled) => (lerp(t.btn_bg, t.card_bg, 0.5), t.btn_border, t.text_disabled),
        (true, _) => mix(
            (t.accent.base, t.accent.base, t.accent.on_accent()),
            (t.accent_hover(), t.accent_hover(), t.accent.on_accent()),
        ),
        (false, _) => mix(
            (t.btn_bg, t.btn_border, t.text_primary),
            (t.btn_hover_bg, t.btn_hover_border, t.text_bright),
        ),
    };
    f.round_rect(rect, radius, bg, 1.0, Some((border, 1.0)));
    f.text(rect, label, Font::Body, fg, Align::Center);
    if state == Interaction::Pressed {
        press_overlay(f, rect, t, dpi);
    }
}

/// Borderless command-bar button (doc §9.1).
/// Toggle switch (doc §8.3) in a 40 × 20 (design px) `rect`; `on` is the animation progress
/// (a spring, so it may leave 0..=1 a little: the knob follows it, the colours clamp).
pub fn toggle(f: &mut Frame, rect: Rect, on: f32, hover: bool, disabled: bool, t: &Theme, dpi: u32) {
    toggle_with(f, rect, on, if hover { 1.0 } else { 0.0 }, disabled, t, dpi);
}

/// [`toggle`] with the hover as an amount 0..=1 (Tor ui-design §6.1): with c = clamp(on),
/// off = lerp(bg_control, bg_control_hover, h), on = lerp(accent, accent_hover, h), the track
/// is lerp(off, on, c) with a lerp(text_secondary, on, c) border, the knob lerp(text_secondary,
/// white, c) of radius 6 (6.8 when hovered).
pub fn toggle_with(f: &mut Frame, rect: Rect, on: f32, hover: f32, disabled: bool, t: &Theme, dpi: u32) {
    let c = on.clamp(0.0, 1.0);
    let h = if disabled { 0.0 } else { hover.clamp(0.0, 1.0) };
    let off_fill = lerp(t.btn_bg, t.btn_hover_bg, h);
    let on_fill = lerp(t.accent.base, t.accent_hover(), h);
    let mut fill = lerp(off_fill, on_fill, c);
    let mut border = lerp(t.text_secondary, on_fill, c);
    let mut knob = lerp(t.text_secondary, 0xFFFFFF, c);
    if disabled {
        knob = lerp(knob, t.text_disabled, 0.6);
        fill = lerp(fill, t.card_bg, 0.5);
        border = lerp(border, t.card_bg, 0.5);
    }
    let r = scale(m::TOGGLE_H, dpi) as f32 / 2.0;
    f.round_rect(rect, r, fill, 1.0, Some((border, 1.0)));
    let k = dpi as f32 / 96.0;
    let radius = (6.0 + 0.8 * h) * k;
    // The knob follows the unclamped spring value, at most 8.5 px from the track ends
    // (Tor ui-design §6.1).
    let cx = rect.x as f32 + (10.0 + 20.0 * on).clamp(8.5, 31.5) * rect.w as f32 / 40.0;
    let cy = rect.y as f32 + rect.h as f32 / 2.0;
    f.circle(cx, cy, radius, knob, 1.0);
}

pub fn subtle_button(f: &mut Frame, rect: Rect, label: &str, state: Interaction, t: &Theme, dpi: u32) {
    subtle_button_with(f, rect, label, state, hover_of(state), t, dpi);
}

/// [`subtle_button`] with the hover as an amount 0..=1: drawn as a flat text button
/// (Tor ui-design §6.5) without an icon.
pub fn subtle_button_with(f: &mut Frame, rect: Rect, label: &str, state: Interaction, hover: f32, t: &Theme, dpi: u32) {
    flat_button_with(f, rect, None, label, Font::Body, state, hover, t, dpi);
}

/// The hover fill of a flat text button: white (dark) / black (light) at α 15 (Tor ui-design
/// §6.5).
pub const FLAT_HOVER_ALPHA: f32 = 15.0 / 255.0;
/// The hover / open fill of a menu button: α 18 (Tor ui-design §6.5).
pub const MENU_HOVER_ALPHA: f32 = 18.0 / 255.0;
/// The "+" of add buttons (Segoe Fluent Icons "Add").
pub const GLYPH_ADD: char = '\u{E710}';

/// Width of a flat text button (Tor ui-design §6.5): max(54, text + 20), and 10 more with
/// an icon (the icon and its gap count as text).
pub fn flat_button_width(label: &str, icon: bool, font: Font, dpi: u32, m: &dyn crate::frame::Measure) -> i32 {
    let s = |v| scale(v, dpi);
    let text = m.text_width(label, font) + if icon { s(FLAT_ICON + FLAT_ICON_GAP) } else { 0 };
    (text + s(20) + if icon { s(10) } else { 0 }).max(s(54))
}

const FLAT_ICON: i32 = 12;
const FLAT_ICON_GAP: i32 = 6;

/// Flat text button (Tor ui-design §6.5): 28 high, radius 5, no fill until pointed at
/// (white α15, fading in), primary text centred; with an icon (the "+" of add buttons) the
/// content moves 5 px right (the extra 10 px is on the left). Font 13.5 ([`Font::Body`]), or
/// 14.5 ([`Font::Action`]) in a page's action row.
#[allow(clippy::too_many_arguments)]
pub fn flat_button_with(
    f: &mut Frame,
    rect: Rect,
    icon: Option<char>,
    label: &str,
    font: Font,
    state: Interaction,
    hover: f32,
    t: &Theme,
    dpi: u32,
) {
    let s = |v| scale(v, dpi);
    let hover = if state == Interaction::Pressed { 1.0 } else { hover };
    if hover > 0.0 && state != Interaction::Disabled {
        f.round_rect(
            rect,
            s(m::RADIUS_BUTTON) as f32,
            t.overlay,
            FLAT_HOVER_ALPHA * hover,
            None,
        );
    }
    let fg = if state == Interaction::Disabled {
        t.text_disabled
    } else {
        t.text_primary
    };
    match icon {
        Some(g) => {
            let shift = s(5);
            let body = Rect::new(rect.x + shift, rect.y, rect.w - shift, rect.h);
            // Icon and text are centred together: measured from the label's own width.
            let tw = (rect.w - s(30) - s(FLAT_ICON + FLAT_ICON_GAP)).max(0);
            let x = body.x + (body.w - s(FLAT_ICON + FLAT_ICON_GAP) - tw) / 2;
            f.glyph(Rect::new(x, rect.y, s(FLAT_ICON), rect.h), g, FLAT_ICON as u8, fg);
            let tx = x + s(FLAT_ICON + FLAT_ICON_GAP);
            f.text(
                Rect::new(tx, rect.y, (rect.right() - tx).max(0), rect.h),
                label,
                font,
                fg,
                Align::Left,
            );
        }
        None => f.text(rect, label, font, fg, Align::Center),
    }
    if state == Interaction::Pressed {
        press_overlay(f, rect, t, dpi);
    }
}

/// Width of a menu button (Tor ui-design §6.5 `draw_flat_menu_button`): 10 + icon 16 + 6 +
/// text + 6 + chevron 10 + 8.
pub fn menu_button_width(label: &str, dpi: u32, m: &dyn crate::frame::Measure) -> i32 {
    m.text_width(label, Font::Body) + scale(56, dpi)
}

/// Menu button (Tor ui-design §6.5): 28 high, radius 5; white α18 while hovered or open
/// (`hover` already counts the open state); the icon centred 18 in, the text at 32, a morphing
/// chevron (half width 3.5) 12 from the right, `chevron` its spring (0 closed … 1 open).
#[allow(clippy::too_many_arguments)]
pub fn menu_button_with(
    f: &mut Frame,
    rect: Rect,
    icon: char,
    label: &str,
    state: Interaction,
    hover: f32,
    chevron: f32,
    t: &Theme,
    dpi: u32,
) {
    let s = |v| scale(v, dpi);
    let hover = if state == Interaction::Pressed { 1.0 } else { hover };
    if hover > 0.0 && state != Interaction::Disabled {
        f.round_rect(
            rect,
            s(m::RADIUS_BUTTON) as f32,
            t.overlay,
            MENU_HOVER_ALPHA * hover,
            None,
        );
    }
    let fg = if state == Interaction::Disabled {
        t.text_disabled
    } else {
        t.text_primary
    };
    f.glyph(Rect::new(rect.x + s(10), rect.y, s(16), rect.h), icon, 16, fg);
    f.text(
        Rect::new(rect.x + s(32), rect.y, (rect.w - s(32) - s(24)).max(0), rect.h),
        label,
        Font::Body,
        fg,
        Align::Left,
    );
    morph_chevron(
        f,
        (rect.right() - s(12)) as f32,
        rect.y as f32 + rect.h as f32 / 2.0,
        chevron,
        3.5,
        t.text_secondary,
        dpi,
    );
    if state == Interaction::Pressed {
        press_overlay(f, rect, t, dpi);
    }
}

/// Subtle icon button (doc §9.1 command bar): a Segoe Fluent Icons glyph, no border or
/// fill until pointed at.
pub fn icon_button(f: &mut Frame, rect: Rect, glyph: char, state: Interaction, t: &Theme, dpi: u32) {
    icon_button_with(f, rect, glyph, state, hover_of(state), t, dpi);
}

/// [`icon_button`] with the hover as an amount 0..=1: the fill fades in.
pub fn icon_button_with(f: &mut Frame, rect: Rect, glyph: char, state: Interaction, hover: f32, t: &Theme, dpi: u32) {
    let hover = if state == Interaction::Pressed { 1.0 } else { hover };
    let fg = match state {
        Interaction::Disabled => t.text_disabled,
        _ => lerp(t.text_primary, t.text_bright, hover),
    };
    // Tool icon buttons: radius 6 (Tor ui-design §6.5).
    if hover > 0.0 && state != Interaction::Disabled {
        f.round_rect(rect, scale(m::RADIUS_CONTROL, dpi) as f32, t.btn_hover_bg, hover, None);
    }
    f.glyph(rect, glyph, 14, fg);
    if state == Interaction::Pressed {
        press_overlay(f, rect, t, dpi);
    }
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
    admin_button_with(f, rect, label, state, hover_of(state), t, dpi, m);
}

/// [`admin_button`] with the hover as an amount 0..=1.
#[allow(clippy::too_many_arguments)]
pub fn admin_button_with(
    f: &mut Frame,
    rect: Rect,
    label: &str,
    state: Interaction,
    hover: f32,
    t: &Theme,
    dpi: u32,
    m: &dyn crate::frame::Measure,
) {
    admin_button_ex(f, rect, label, false, state, hover, t, dpi, m);
}

/// [`admin_button_with`], or the primary (accent) look when `primary`: a dialog's confirm
/// button that needs administrator rights (Tor ui-design §6.5).
#[allow(clippy::too_many_arguments)]
pub fn admin_button_ex(
    f: &mut Frame,
    rect: Rect,
    label: &str,
    primary: bool,
    state: Interaction,
    hover: f32,
    t: &Theme,
    dpi: u32,
    m: &dyn crate::frame::Measure,
) {
    // The press mask goes over the shield and label too: draw the body as hovered, mask last.
    let look = if state == Interaction::Pressed {
        Interaction::Hover
    } else {
        state
    };
    button_with(f, rect, "", primary, look, hover, t, dpi);
    let icon = scale(16, dpi);
    let gap = scale(8, dpi);
    let tw = m.text_width(label, Font::Body);
    let x = rect.x + (rect.w - icon - gap - tw).max(0) / 2;
    f.uac_shield(Rect::new(x, rect.y + (rect.h - icon) / 2, icon, icon));
    let fg = match state {
        Interaction::Disabled => t.text_disabled,
        _ if primary => t.accent.on_accent(),
        _ => t.text_primary,
    };
    f.text(
        Rect::new(x + icon + gap, rect.y, tw + scale(4, dpi), rect.h),
        label,
        Font::Body,
        fg,
        Align::Left,
    );
    if state == Interaction::Pressed {
        press_overlay(f, rect, t, dpi);
    }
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
    let radius = scale(m::RADIUS_DIALOG, dpi) as f32;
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

/// The morphing chevron (Tor ui-design §5.4): `t` 0 is v (closed), 0.5 a flat line, 1 is ^
/// (open), driven by a standard spring (it may overshoot). Two segments, 1.5 wide; `half_w`
/// is 4 (3.5 for menu buttons), the half height 2; centred on (`cx`, `cy`); scaled by `dpi`.
pub fn morph_chevron(f: &mut Frame, cx: f32, cy: f32, t: f32, half_w: f32, color: Rgb, dpi: u32) {
    let k = dpi as f32 / 96.0;
    let dir = 1.0 + (-1.0 - 1.0) * t;
    let (hw, hh) = (half_w * k, 2.0 * k * dir);
    f.stroke(
        vec![(cx - hw, cy - hh), (cx, cy + hh), (cx + hw, cy - hh)],
        1.5 * k,
        color,
        1.0,
    );
}

/// Chevron springs of a page that paints itself (Tor ui-design §5.4), by key: each follows
/// a standard spring to 1 (open) or 0 (closed); one seen for the first time is settled.
#[derive(Debug, Default)]
pub struct Chevrons(Vec<(String, TimedSpring)>);

impl Chevrons {
    pub fn progress(&mut self, key: &str, open: bool, now: Instant) -> f32 {
        let target = if open { 1.0 } else { 0.0 };
        match self.0.iter_mut().find(|(k, _)| k == key) {
            Some((_, sp)) => {
                if sp.target() != target {
                    sp.set_target(target, now);
                }
                sp.value(now)
            }
            None => {
                let mut sp = TimedSpring::standard(target);
                sp.snap(target, now);
                self.0.push((key.to_string(), sp));
                target
            }
        }
    }

    pub fn animating(&self, now: Instant) -> bool {
        self.0.iter().any(|(_, s)| s.animating(now))
    }
}

/// Standard springs of a page that paints itself (Tor ui-design §5.2), by key: each follows
/// its target (a segmented control's pill edges); one seen for the first time is settled.
#[derive(Debug, Default)]
pub struct Springs(Vec<(String, TimedSpring)>);

impl Springs {
    pub fn follow(&mut self, key: &str, target: f32, now: Instant) -> f32 {
        match self.0.iter_mut().find(|(k, _)| k == key) {
            Some((_, sp)) => {
                if sp.target() != target {
                    sp.set_target(target, now);
                }
                sp.value(now)
            }
            None => {
                let mut sp = TimedSpring::standard(target);
                sp.snap(target, now);
                self.0.push((key.to_string(), sp));
                target
            }
        }
    }

    pub fn animating(&self, now: Instant) -> bool {
        self.0.iter().any(|(_, s)| s.animating(now))
    }
}

/// Hover amounts of a page that paints itself (Tor ui-design §5.2), by key: each fades over
/// 0.12 s towards 1 (pointed at) or 0; an unknown key not pointed at is 0 without an entry.
#[derive(Debug, Default)]
pub struct Hovers(Vec<(String, Fade)>);

impl Hovers {
    pub fn amount(&mut self, key: &str, on: bool, now: Instant) -> f32 {
        let target = if on { 1.0 } else { 0.0 };
        match self.0.iter_mut().find(|(k, _)| k == key) {
            Some((_, fade)) => {
                fade.set(target, now);
                fade.value(now)
            }
            None if on => {
                let mut fade = Fade::settled(0.0);
                fade.set(1.0, now);
                let v = fade.value(now);
                self.0.push((key.to_string(), fade));
                v
            }
            None => 0.0,
        }
    }

    pub fn animating(&self, now: Instant) -> bool {
        self.0.iter().any(|(_, f)| f.animating(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Accent;
    use std::time::Duration;

    #[test]
    fn chevron_springs_follow_open_state() {
        let t0 = Instant::now();
        let mut c = Chevrons::default();
        assert_eq!(c.progress("a", false, t0), 0.0, "first sight is settled");
        assert!(!c.animating(t0));
        assert_eq!(c.progress("a", true, t0), 0.0);
        assert!(c.animating(t0 + Duration::from_millis(16)));
        let mid = c.progress("a", true, t0 + Duration::from_millis(100));
        assert!(mid > 0.2 && mid < 1.2, "{mid}");
        assert!((c.progress("a", true, t0 + Duration::from_secs(2)) - 1.0).abs() < 1e-3);
        assert!(!c.animating(t0 + Duration::from_secs(2)));
    }

    /// Morphing chevron (Tor ui-design §5.4): v when closed, a flat line half way, ^ when
    /// open; two segments 1.5 wide, half width 4 and half height 2 (scaled).
    #[test]
    fn morph_chevron_points() {
        let t = Theme::new(true, Accent::default());
        let pts = |p: f32, dpi: u32| {
            let mut f = Frame::default();
            morph_chevron(&mut f, 100.0, 50.0, p, 4.0, t.text_secondary, dpi);
            match &f.ops[..] {
                [crate::frame::Op::Stroke {
                    points, width, color, ..
                }] => {
                    assert_eq!(*color, t.text_secondary);
                    (points.clone(), *width)
                }
                other => panic!("{other:?}"),
            }
        };
        let (v, w) = pts(0.0, 96);
        assert_eq!(w, 1.5);
        assert_eq!(v, vec![(96.0, 48.0), (100.0, 52.0), (104.0, 48.0)], "v: tip below");
        let (flat, _) = pts(0.5, 96);
        assert!(flat.iter().all(|p| (p.1 - 50.0).abs() < 1e-4));
        let (up, _) = pts(1.0, 96);
        assert_eq!(up, vec![(96.0, 52.0), (100.0, 48.0), (104.0, 52.0)], "^: tip above");
        // Overshoot goes past ^ a little; 200 % scale doubles the size.
        let (over, _) = pts(1.1, 96);
        assert!(over[1].1 < 48.0);
        let (big, wb) = pts(0.0, 192);
        assert_eq!((big[0], wb), ((92.0, 46.0), 3.0));
    }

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
    fn card_has_no_border_and_primary_hover_uses_accent_hover() {
        let t = Theme::new(false, Accent::default());
        let mut f = Frame::default();
        card(&mut f, Rect::new(0, 0, 100, 50), &t, 96);
        assert!(matches!(f.ops[0], crate::frame::Op::RoundRect { border: None, .. }));
        let mut f = Frame::default();
        button(&mut f, Rect::new(0, 0, 80, 30), "x", true, Interaction::Hover, &t, 96);
        assert!(matches!(
            f.ops[0],
            crate::frame::Op::RoundRect { fill, .. } if fill == t.accent_hover()
        ));
    }

    #[test]
    fn rail_hit_testing_and_animation() {
        let t0 = Instant::now();
        let mut r = rail();
        assert_eq!(r.width(96, t0), 220);
        assert_eq!(r.hit(20, 10, 96, t0), Some(RailHit::Toggle));
        assert_eq!(r.hit(50, 48 + 44 + 5, 96, t0), Some(RailHit::Item(1)));
        assert_eq!(r.hit(50, 300, 96, t0), None);
        r.toggle(t0);
        assert!(r.animating(t0 + Duration::from_millis(50)));
        assert_eq!(r.width(96, t0 + Duration::from_millis(300)), 60);
        r.select(2, t0);
        assert_eq!(r.selected, 2);
    }

    /// The accent indicator pill of a paint, if one was drawn: (rect, radius).
    fn indicator(r: &NavRail, theme: &Theme, now: Instant) -> (Rect, f32) {
        let mut f = Frame::default();
        r.paint(&mut f, theme, 96, now, None, None);
        f.ops
            .iter()
            .find_map(|o| match o {
                crate::frame::Op::RoundRect { rect, radii, fill, .. } if *fill == theme.accent.base => {
                    Some((*rect, radii[0]))
                }
                _ => None,
            })
            .expect("an indicator")
    }

    /// Tor ui-design §7.2: one 3.5 x 16 pill (radius 2) 3 px from the item's left edge, on
    /// the selected item's centre; it follows a new selection with a critically damped spring
    /// (no overshoot), growing up to 24 px tall while it moves.
    #[test]
    fn rail_indicator_follows_selection_on_a_critical_spring() {
        let t0 = Instant::now();
        let theme = Theme::new(false, Accent::default());
        let mut r = rail();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let item_cy = |r: &NavRail, i: usize| {
            let it = r.item_rect(i, 96, t0);
            it.y as f32 + it.h as f32 / 2.0
        };
        let centre = |(rc, _): (Rect, f32)| rc.y as f32 + rc.h as f32 / 2.0;
        // First appearance: directly in place, 4 px wide (3.5 rounded), 16 tall, radius 2.
        let (rc, radius) = indicator(&r, &theme, t0);
        assert_eq!((rc.w, rc.h, radius), (4, 16, 2.0));
        assert_eq!(rc.x, r.item_rect(0, 96, t0).x + 3);
        assert!((centre((rc, radius)) - item_cy(&r, 0)).abs() <= 1.0);
        assert!(!r.animating(t0 + Duration::from_millis(50)));
        // Select the third item: starts where it was, then travels.
        r.select(2, t0);
        assert!(r.animating(ms(50)));
        assert!(
            (centre(indicator(&r, &theme, t0)) - item_cy(&r, 0)).abs() <= 1.0,
            "no jump"
        );
        let (from, to) = (item_cy(&r, 0), item_cy(&r, 2));
        let (mut tallest, mut last) = (0, from);
        for t in (0..1500).step_by(8) {
            let (rc, _) = indicator(&r, &theme, ms(t));
            let c = rc.y as f32 + rc.h as f32 / 2.0;
            assert!(c <= to + 1.0, "no overshoot at {t} ms: {c} > {to}");
            assert!(c >= last - 1.0, "moves one way");
            last = c;
            tallest = tallest.max(rc.h);
            assert!(rc.h <= 24, "{}", rc.h);
        }
        assert!(tallest > 16, "stretched while moving: {tallest}");
        let (rc, _) = indicator(&r, &theme, ms(1500));
        assert_eq!(rc.h, 16);
        assert!((centre((rc, 2.0)) - to).abs() <= 1.0);
        assert!(!r.animating(ms(1500)));
    }

    /// Tor ui-design §6.1: the knob follows the spring (which may overshoot), kept within
    /// 8.5 px of the track ends; the colours follow the progress clamped to 0..1.
    #[test]
    fn toggle_knob_overshoots_but_stays_within_the_track_and_colours_clamp() {
        let theme = Theme::new(false, Accent::default());
        let rect = Rect::new(100, 50, 40, 20);
        let paint = |p: f32| {
            let mut f = Frame::default();
            toggle(&mut f, rect, p, false, false, &theme, 96);
            let fill = match &f.ops[0] {
                crate::frame::Op::RoundRect { fill, .. } => *fill,
                _ => panic!("track first"),
            };
            let cx = match f.ops[1] {
                crate::frame::Op::Circle { cx, .. } => cx,
                _ => panic!("knob second"),
            };
            (fill, cx)
        };
        let (fill_on, cx_on) = paint(1.0);
        assert_eq!(fill_on, theme.accent.base);
        assert_eq!(cx_on, 130.0, "centre 10 px from the right end");
        assert_eq!(paint(0.0).1, 110.0);
        let (fill, cx) = paint(1.05);
        assert_eq!(fill, fill_on, "colour clamped at the end value");
        assert!((cx - 131.0).abs() < 1e-3, "{cx}");
        assert_eq!(paint(1.9).1, 131.5, "clamped 8.5 px from the end");
        assert_eq!(paint(-0.9).1, 108.5);
        assert_eq!(paint(-0.9).0, paint(0.0).0);
    }

    /// Tor ui-design §5.3: pressing adds one rounded (5) overlay and nothing else changes:
    /// the control looks as when hovered. Big areas get none.
    #[test]
    fn press_is_one_overlay_over_the_hover_look() {
        use crate::frame::Op;
        for dark in [false, true] {
            let t = Theme::new(dark, Accent::default());
            let (color, alpha) = t.pressed_overlay();
            let r = Rect::new(10, 20, 90, 30);
            let draw = |kind: usize, st: Interaction| {
                let mut f = Frame::default();
                match kind {
                    0 => button(&mut f, r, "ok", false, st, &t, 96),
                    1 => button(&mut f, r, "ok", true, st, &t, 96),
                    2 => subtle_button(&mut f, r, "ok", st, &t, 96),
                    3 => icon_button(&mut f, r, 'x', st, &t, 96),
                    _ => admin_button(&mut f, r, "ok", st, &t, 96, &crate::frame::ApproxMeasure { dpi: 96 }),
                }
                f.ops
            };
            for kind in 0..5 {
                let hover = draw(kind, Interaction::Hover);
                let mut pressed = draw(kind, Interaction::Pressed);
                let mask = pressed.pop().expect("an overlay");
                assert_eq!(pressed, hover, "kind {kind}: only the overlay is added");
                assert_eq!(
                    mask,
                    Op::RoundRect {
                        rect: r,
                        radii: [5.0; 4],
                        fill: color,
                        alpha,
                        border: None
                    }
                );
            }
        }
        // Not on big areas (taller than 120 and wider than 240); one of the two is not enough.
        let t = Theme::new(false, Accent::default());
        let count = |r: Rect| {
            let mut f = Frame::default();
            press_overlay(&mut f, r, &t, 96);
            f.ops.len()
        };
        assert_eq!(count(Rect::new(0, 0, 300, 130)), 0);
        assert_eq!(count(Rect::new(0, 0, 300, 100)), 1);
        assert_eq!(count(Rect::new(0, 0, 200, 130)), 1);
        assert_eq!(count(Rect::new(0, 0, 192, 104)), 1);
    }

    #[test]
    fn rail_press_adds_the_mask_without_darkening_the_text() {
        let t0 = Instant::now();
        let theme = Theme::new(false, Accent::default());
        let r = rail();
        let (color, alpha) = theme.pressed_overlay();
        let paint = |pressed: Option<RailHit>| {
            let mut f = Frame::default();
            r.paint(&mut f, &theme, 96, t0, pressed, pressed);
            f
        };
        let f = paint(Some(RailHit::Item(1)));
        let masks = f
            .ops
            .iter()
            .filter(
                |o| matches!(o, crate::frame::Op::RoundRect { fill, alpha: a, .. } if *fill == color && *a == alpha),
            )
            .count();
        assert_eq!(masks, 1);
        assert!(f
            .ops
            .iter()
            .all(|o| !matches!(o, crate::frame::Op::Text(t) if t.color != theme.text_primary)));
    }

    /// Tor ui-design §5.3: with a hover amount the colours are the mix of rest and hover;
    /// the plain functions are the two ends.
    #[test]
    fn hover_amount_mixes_rest_and_hover_colours() {
        use crate::frame::Op;
        let t = Theme::new(false, Accent::default());
        let r = Rect::new(0, 0, 80, 30);
        let fill = |f: &Frame| match &f.ops[0] {
            Op::RoundRect { fill, .. } => *fill,
            _ => panic!(),
        };
        for primary in [false, true] {
            let mut rest = Frame::default();
            button(&mut rest, r, "x", primary, Interaction::Normal, &t, 96);
            let mut hov = Frame::default();
            button(&mut hov, r, "x", primary, Interaction::Hover, &t, 96);
            let mut half = Frame::default();
            button_with(&mut half, r, "x", primary, Interaction::Normal, 0.5, &t, 96);
            assert_eq!(fill(&half), lerp(fill(&rest), fill(&hov), 0.5));
            let mut zero = Frame::default();
            button_with(&mut zero, r, "x", primary, Interaction::Normal, 0.0, &t, 96);
            assert_eq!(zero.ops, rest.ops);
            let mut one = Frame::default();
            button_with(&mut one, r, "x", primary, Interaction::Normal, 1.0, &t, 96);
            assert_eq!(one.ops, hov.ops);
        }
        // Subtle and icon buttons fade their fill in.
        let alpha = |f: &Frame| match f.ops.first() {
            Some(Op::RoundRect { alpha, .. }) => *alpha,
            _ => 0.0,
        };
        let mut f = Frame::default();
        icon_button_with(&mut f, r, 'x', Interaction::Normal, 0.4, &t, 96);
        assert!((alpha(&f) - 0.4).abs() < 1e-6);
        let mut f = Frame::default();
        subtle_button_with(&mut f, r, "x", Interaction::Normal, 0.25, &t, 96);
        assert!((alpha(&f) - 0.25 * FLAT_HOVER_ALPHA).abs() < 1e-6);
    }

    /// Tor ui-design §6.1: track colours lerp(off, on, c) with off/on mixed by the hover, the
    /// border from text_secondary, the knob from text_secondary to white, radius 6 → 6.8.
    #[test]
    fn toggle_colours_follow_the_spec() {
        use crate::frame::Op;
        let t = Theme::new(true, Accent::default());
        let rect = Rect::new(0, 0, 40, 20);
        let parts = |on: f32, h: f32| {
            let mut f = Frame::default();
            toggle_with(&mut f, rect, on, h, false, &t, 96);
            let (fill, border) = match &f.ops[0] {
                Op::RoundRect { fill, border, .. } => (*fill, border.unwrap().0),
                o => panic!("{o:?}"),
            };
            let (knob, radius) = match &f.ops[1] {
                Op::Circle { color, radius, .. } => (*color, *radius),
                o => panic!("{o:?}"),
            };
            (fill, border, knob, radius)
        };
        assert_eq!(parts(0.0, 0.0), (t.btn_bg, t.text_secondary, t.text_secondary, 6.0));
        assert_eq!(
            parts(0.0, 1.0),
            (t.btn_hover_bg, t.text_secondary, t.text_secondary, 6.8)
        );
        assert_eq!(parts(1.0, 0.0), (t.accent.base, t.accent.base, 0xFFFFFF, 6.0));
        assert_eq!(parts(1.0, 1.0).0, t.accent_hover());
        let half = parts(0.5, 0.0);
        assert_eq!(half.0, lerp(t.btn_bg, t.accent.base, 0.5));
        assert_eq!(half.2, lerp(t.text_secondary, 0xFFFFFF, 0.5));
    }

    /// Tor ui-design §6.5: flat text buttons are max(54, text + 20) wide, 10 more with an
    /// icon; fill only when pointed at (white α15, radius 5); the icon moves the content right.
    #[test]
    fn flat_text_button_follows_the_spec() {
        use crate::frame::{ApproxMeasure, Measure, Op};
        let m = ApproxMeasure { dpi: 96 };
        assert_eq!(flat_button_width("ab", false, Font::Body, 96, &m), 54);
        let long = "a long label here";
        let tw = m.text_width(long, Font::Body);
        assert_eq!(flat_button_width(long, false, Font::Body, 96, &m), tw + 20);
        assert_eq!(flat_button_width(long, true, Font::Body, 96, &m), tw + 18 + 20 + 10);
        let t = Theme::new(true, Accent::default());
        let r = Rect::new(0, 0, 120, 28);
        let mut f = Frame::default();
        flat_button_with(&mut f, r, None, "x", Font::Body, Interaction::Normal, 0.0, &t, 96);
        assert!(matches!(&f.ops[..], [Op::Text(_)]), "no fill at rest");
        let mut f = Frame::default();
        flat_button_with(
            &mut f,
            r,
            Some(GLYPH_ADD),
            "x",
            Font::Action,
            Interaction::Hover,
            1.0,
            &t,
            96,
        );
        match &f.ops[0] {
            Op::RoundRect {
                rect,
                radii,
                fill,
                alpha,
                border,
            } => {
                assert_eq!(
                    (*rect, radii[0], *fill, *alpha, *border),
                    (r, 5.0, 0xFFFFFF, FLAT_HOVER_ALPHA, None)
                );
            }
            o => panic!("{o:?}"),
        }
        let texts: Vec<_> = f
            .ops
            .iter()
            .filter_map(|o| match o {
                Op::Text(t) => Some(t.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(texts[0].text, GLYPH_ADD.to_string());
        assert_eq!(texts[1].font, Font::Action);
        assert!(texts[0].rect.x > texts[1].rect.x - 20, "icon right before the text");
    }

    /// Tor ui-design §6.5 menu button: radius 5, white α18 when hovered or open, icon centre
    /// 18, text at 32, a 3.5-wide chevron 12 from the right.
    #[test]
    fn menu_button_follows_the_spec() {
        use crate::frame::{ApproxMeasure, Measure, Op};
        let m = ApproxMeasure { dpi: 96 };
        assert_eq!(menu_button_width("abc", 96, &m), m.text_width("abc", Font::Body) + 56);
        let t = Theme::new(true, Accent::default());
        let r = Rect::new(100, 10, 140, 28);
        let mut f = Frame::default();
        menu_button_with(&mut f, r, 'i', "Bulk", Interaction::Normal, 1.0, 0.0, &t, 96);
        assert!(
            matches!(&f.ops[0], Op::RoundRect { alpha, fill, .. } if *alpha == MENU_HOVER_ALPHA && *fill == 0xFFFFFF)
        );
        let Op::Text(icon) = &f.ops[1] else { panic!() };
        assert_eq!(icon.rect.x + icon.rect.w / 2, 118);
        let Op::Text(text) = &f.ops[2] else { panic!() };
        assert_eq!(text.rect.x, 132);
        let Op::Stroke { points, .. } = &f.ops[3] else { panic!() };
        assert_eq!(points[1].0, 228.0);
        assert_eq!(points[2].0 - points[1].0, 3.5);
    }

    /// Tor ui-design §5.2: the rail's hover fill fades in over 120 ms, and fades out while
    /// the next item fades in.
    #[test]
    fn rail_hover_fades_between_items() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let theme = Theme::new(true, Accent::default());
        let (a_hover, _) = theme.rail_alphas();
        let mut r = rail();
        let fill = |r: &NavRail, i: usize, now: Instant| -> f32 {
            let mut f = Frame::default();
            r.paint(&mut f, &theme, 96, now, None, None);
            let item = r.item_rect(i, 96, now);
            f.ops
                .iter()
                .find_map(|o| match o {
                    crate::frame::Op::RoundRect { rect, fill, alpha, .. }
                        if *rect == item && *fill == theme.overlay =>
                    {
                        Some(*alpha)
                    }
                    _ => None,
                })
                .unwrap_or(0.0)
        };
        assert_eq!(fill(&r, 1, t0), 0.0);
        r.set_hover(Some(RailHit::Item(1)), t0);
        assert!(r.animating(ms(30)));
        assert!(
            (fill(&r, 1, ms(60)) - a_hover * 0.5).abs() < 1e-4,
            "half way in half the time"
        );
        assert!((fill(&r, 1, ms(200)) - a_hover).abs() < 1e-6);
        assert!(!r.animating(ms(200)));
        // Move to item 2: item 1 fades out as item 2 fades in.
        r.set_hover(Some(RailHit::Item(2)), ms(300));
        let (out, inn) = (fill(&r, 1, ms(360)), fill(&r, 2, ms(360)));
        assert!(
            (out - a_hover * 0.5).abs() < 1e-4 && (inn - a_hover * 0.5).abs() < 1e-4,
            "{out} {inn}"
        );
        assert_eq!(fill(&r, 1, ms(500)), 0.0);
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
