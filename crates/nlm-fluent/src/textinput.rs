//! Single-line text box (doc §8 "TextBox"): caret, selection, clipboard, horizontal scrolling.
//! Platform-neutral; the Windows host turns WM_CHAR / WM_KEYDOWN into [`Key`]s.

use crate::color::lerp;
use crate::frame::{Align, Font, Frame, Measure};
use crate::metrics::scale;
use crate::theme::Theme;
use crate::Rect;

/// Keyboard input delivered to the focused control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    /// A printable character (control characters are never sent as `Char`).
    Char(char),
    Back,
    Delete,
    /// `shift` extends the selection.
    Left {
        shift: bool,
    },
    Right {
        shift: bool,
    },
    Home {
        shift: bool,
    },
    End {
        shift: bool,
    },
    Enter,
    Escape,
    /// Arrow up / down (a text box ignores them; result lists move their selection).
    Up,
    Down,
    Tab {
        shift: bool,
    },
    SelectAll,
    Copy,
    Cut,
    /// Clipboard text (already read by the host).
    Paste(String),
}

/// A window's answer to a key: repaint, and text for the clipboard (copy / cut).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct KeyReply {
    pub repaint: bool,
    pub clipboard: Option<String>,
}

/// What a key did to a text box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// Not handled (e.g. Tab: the page moves focus).
    Ignored,
    /// Caret or selection moved.
    Moved,
    /// The text changed.
    Changed,
    /// Put this text on the clipboard (copy / cut; cut also changed the text).
    Clipboard(String, bool),
    Submit,
    Cancel,
}

#[derive(Debug, Clone)]
pub struct TextInput {
    text: String,
    /// Caret and selection anchor, in chars.
    caret: usize,
    anchor: usize,
    pub max_chars: usize,
    /// Characters accepted from typing and pasting.
    pub accept: fn(char) -> bool,
    /// Horizontal scroll in pixels (kept so the caret stays visible).
    scroll: i32,
    /// Password box: dots (drawn as shapes, so the caret matches exactly), no copy / cut,
    /// and an eye button that shows the text while `reveal` is on.
    pub masked: bool,
    pub reveal: bool,
    /// What the clear button restores (doc §8.5: the default value, else empty).
    pub default: String,
    /// The clear button was drawn in the last paint (so a click there clears).
    clear_shown: bool,
    /// A search box (Tor ui-design §6.7): a magnifier on the left, the text 20 px further
    /// right, and no underline while empty and not focused.
    pub search: bool,
}

pub fn any_char(c: char) -> bool {
    !c.is_control()
}

/// Digits and dots: IPv4 addresses.
pub fn ipv4_char(c: char) -> bool {
    c.is_ascii_digit() || c == '.'
}

/// Digits, dots, a slash: IPv4 with prefix length.
pub fn cidr_char(c: char) -> bool {
    ipv4_char(c) || c == '/'
}

pub fn digit_char(c: char) -> bool {
    c.is_ascii_digit()
}

/// IPv4 addresses separated by commas or spaces.
pub fn ipv4_list_char(c: char) -> bool {
    ipv4_char(c) || c == ',' || c == ' '
}

impl TextInput {
    pub fn new(text: &str, max_chars: usize, accept: fn(char) -> bool) -> Self {
        let mut t = Self {
            text: String::new(),
            caret: 0,
            anchor: 0,
            max_chars,
            accept,
            scroll: 0,
            masked: false,
            reveal: false,
            default: String::new(),
            clear_shown: false,
            search: false,
        };
        t.set_text(text);
        t
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Replaces the text (caret at the end, no selection).
    pub fn set_text(&mut self, s: &str) {
        self.text = s.chars().filter(|c| (self.accept)(*c)).take(self.max_chars).collect();
        self.caret = self.len();
        self.anchor = self.caret;
        self.scroll = 0;
    }

    fn len(&self) -> usize {
        self.text.chars().count()
    }

    /// Selected range in chars (start <= end).
    pub fn selection(&self) -> (usize, usize) {
        (self.caret.min(self.anchor), self.caret.max(self.anchor))
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    fn byte(&self, ch: usize) -> usize {
        self.text
            .char_indices()
            .nth(ch)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }

    fn hidden(&self) -> bool {
        self.masked && !self.reveal
    }

    /// Width of one password dot.
    fn dot_w(dpi: u32) -> i32 {
        scale(9, dpi)
    }

    /// The eye button inside a password box.
    pub fn eye_rect(rect: Rect, dpi: u32) -> Rect {
        let w = scale(32, dpi);
        Rect::new(
            rect.right() - w - scale(2, dpi),
            rect.y + scale(2, dpi),
            w,
            rect.h - scale(4, dpi),
        )
    }

    /// The clear button (U+E894): inside the box, left of the eye button of a password box.
    pub fn clear_rect(&self, rect: Rect, dpi: u32) -> Rect {
        let w = scale(24, dpi);
        let right = if self.masked {
            Self::eye_rect(rect, dpi).x
        } else {
            rect.right() - scale(3, dpi)
        };
        Rect::new(right - w, rect.y + scale(3, dpi), w, rect.h - scale(6, dpi))
    }

    /// Whether the clear button is showing (focused with text).
    pub fn clear_visible(&self) -> bool {
        self.clear_shown
    }

    /// Restores the default value (or empties the box).
    pub fn clear(&mut self) {
        let d = self.default.clone();
        self.set_text(&d);
    }

    /// Show / hide the password.
    pub fn toggle_reveal(&mut self) {
        self.reveal = !self.reveal;
    }

    fn selected_text(&self) -> String {
        let (a, b) = self.selection();
        self.text[self.byte(a)..self.byte(b)].to_string()
    }

    /// Deletes the selection; true when something was selected.
    fn delete_selection(&mut self) -> bool {
        let (a, b) = self.selection();
        if a == b {
            return false;
        }
        let (ba, bb) = (self.byte(a), self.byte(b));
        self.text.replace_range(ba..bb, "");
        self.caret = a;
        self.anchor = a;
        true
    }

    fn insert(&mut self, s: &str) -> bool {
        let had = self.delete_selection();
        let room = self.max_chars.saturating_sub(self.len());
        let add: String = s.chars().filter(|c| (self.accept)(*c)).take(room).collect();
        if add.is_empty() {
            return had;
        }
        let at = self.byte(self.caret);
        self.text.insert_str(at, &add);
        self.caret += add.chars().count();
        self.anchor = self.caret;
        true
    }

    fn move_to(&mut self, to: usize, shift: bool) -> Edit {
        self.caret = to.min(self.len());
        if !shift {
            self.anchor = self.caret;
        }
        Edit::Moved
    }

    pub fn key(&mut self, k: &Key) -> Edit {
        match k {
            Key::Char(c) => {
                if (self.accept)(*c) && self.insert(&c.to_string()) {
                    Edit::Changed
                } else {
                    Edit::Moved
                }
            }
            Key::Paste(s) => {
                // One line only: line breaks and tabs become nothing.
                let line: String = s.chars().filter(|c| !c.is_control()).collect();
                if self.insert(line.trim()) {
                    Edit::Changed
                } else {
                    Edit::Moved
                }
            }
            Key::Back => {
                if self.delete_selection() {
                    return Edit::Changed;
                }
                if self.caret == 0 {
                    return Edit::Moved;
                }
                self.anchor = self.caret - 1;
                self.delete_selection();
                Edit::Changed
            }
            Key::Delete => {
                if self.delete_selection() {
                    return Edit::Changed;
                }
                if self.caret >= self.len() {
                    return Edit::Moved;
                }
                self.anchor = self.caret + 1;
                self.delete_selection();
                Edit::Changed
            }
            Key::Left { shift } => {
                let (a, _) = self.selection();
                let to = if !shift && a != self.selection().1 {
                    a
                } else {
                    self.caret.saturating_sub(1)
                };
                self.move_to(to, *shift)
            }
            Key::Right { shift } => {
                let (_, b) = self.selection();
                let to = if !shift && b != self.selection().0 {
                    b
                } else {
                    self.caret + 1
                };
                self.move_to(to, *shift)
            }
            Key::Home { shift } => self.move_to(0, *shift),
            Key::End { shift } => self.move_to(self.len(), *shift),
            Key::SelectAll => {
                self.anchor = 0;
                self.caret = self.len();
                Edit::Moved
            }
            Key::Copy | Key::Cut if self.hidden() => Edit::Moved,
            Key::Copy => {
                let s = self.selected_text();
                if s.is_empty() {
                    Edit::Moved
                } else {
                    Edit::Clipboard(s, false)
                }
            }
            Key::Cut => {
                let s = self.selected_text();
                if s.is_empty() {
                    Edit::Moved
                } else {
                    self.delete_selection();
                    Edit::Clipboard(s, true)
                }
            }
            Key::Enter => Edit::Submit,
            Key::Escape => Edit::Cancel,
            Key::Tab { .. } | Key::Up | Key::Down => Edit::Ignored,
        }
    }

    fn pad(dpi: u32) -> i32 {
        scale(10, dpi)
    }

    /// x of the caret position `ch` relative to the text origin.
    fn x_of(&self, ch: usize, m: &dyn Measure, dpi: u32) -> i32 {
        if ch == 0 {
            return 0;
        }
        if self.hidden() {
            return ch as i32 * Self::dot_w(dpi);
        }
        m.text_width(&self.text[..self.byte(ch)], Font::Body)
    }

    /// The text area of a box at `rect` (the eye button excluded).
    fn inner(&self, rect: Rect, line_h: i32, dpi: u32) -> Rect {
        let pad = Self::pad(dpi);
        let eye = if self.masked { scale(32, dpi) } else { 0 };
        let clear = if self.clear_shown { scale(26, dpi) } else { 0 };
        let lead = if self.search { scale(20, dpi) } else { 0 };
        Rect::new(
            rect.x + pad + lead,
            rect.y,
            (rect.w - 2 * pad - eye - clear - lead).max(1),
            rect.h - line_h,
        )
    }

    /// Places the caret at a click (`x` in the same coordinates as the painted `rect`).
    pub fn click(&mut self, x: i32, rect: Rect, shift: bool, dpi: u32, m: &dyn Measure) {
        if self.clear_shown {
            let c = self.clear_rect(rect, dpi);
            if x >= c.x && x < c.right() {
                self.clear();
                return;
            }
        }
        let rel = x - self.inner(rect, 1, dpi).x + self.scroll;
        let mut best = 0;
        let mut best_d = i32::MAX;
        for ch in 0..=self.len() {
            let d = (self.x_of(ch, m, dpi) - rel).abs();
            if d < best_d {
                best_d = d;
                best = ch;
            }
        }
        self.caret = best;
        if !shift {
            self.anchor = best;
        }
    }

    /// Standard text box. `invalid` draws the error border; `placeholder` shows when empty.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        f: &mut Frame,
        rect: Rect,
        focused: bool,
        hover: bool,
        invalid: bool,
        placeholder: &str,
        t: &Theme,
        dpi: u32,
        m: &dyn Measure,
    ) {
        let radius = scale(crate::metrics::RADIUS_BUTTON, dpi) as f32;
        let bg = if focused {
            t.card_bg
        } else if hover {
            lerp(t.input_bg, t.btn_hover_bg, 0.5)
        } else {
            t.input_bg
        };
        let border = if invalid { t.status_err } else { t.input_border };
        f.round_rect(rect, radius, bg, 1.0, Some((border, 1.0)));
        // Bottom stroke: accent 2 px when focused (doc §8 TextBox).
        let line_h = if focused { scale(2, dpi) } else { 1 };
        let line = if invalid {
            t.status_err
        } else if focused {
            t.accent.base
        } else {
            t.text_muted
        };
        if !(self.search && self.text.is_empty() && !focused) {
            f.rect(
                Rect::new(
                    rect.x + scale(1, dpi),
                    rect.bottom() - line_h,
                    rect.w - 2 * scale(1, dpi),
                    line_h,
                ),
                line,
                1.0,
            );
        }
        if self.search {
            // Magnifier (Tor ui-design §6.7): ring r 4.6 / line 1.3, handle to the lower
            // right / line 1.5.
            let k = dpi as f32 / 96.0;
            let (cx, cy) = (
                rect.x as f32 + Self::pad(dpi) as f32 + 5.0 * k,
                rect.y as f32 + (rect.h - line_h) as f32 / 2.0 - 0.5 * k,
            );
            let r = 4.6 * k;
            let ring: Vec<(f32, f32)> = (0..=24)
                .map(|i| {
                    let a = i as f32 / 24.0 * std::f32::consts::TAU;
                    (cx + r * a.cos(), cy + r * a.sin())
                })
                .collect();
            f.stroke(ring, 1.3 * k, t.text_secondary, 1.0);
            let d = r * std::f32::consts::FRAC_1_SQRT_2;
            f.stroke(
                vec![(cx + d, cy + d), (cx + d + 3.2 * k, cy + d + 3.2 * k)],
                1.5 * k,
                t.text_secondary,
                1.0,
            );
        }

        let pad = Self::pad(dpi);
        self.clear_shown = focused && !self.text.is_empty();
        let inner = self.inner(rect, line_h, dpi);
        if self.clear_shown {
            let c = self.clear_rect(rect, dpi);
            if hover {
                f.round_rect(c, scale(3, dpi) as f32, t.btn_hover_bg, 0.6, None);
            }
            // Segoe Fluent Icons: Cancel.
            f.glyph(c, '\u{E894}', 10, t.text_secondary);
        }
        if self.text.is_empty() {
            f.text(inner, placeholder, Font::Body, t.text_muted, Align::Left);
        }
        if self.masked {
            let eye = Self::eye_rect(rect, dpi);
            if hover {
                f.round_rect(eye, scale(3, dpi) as f32, t.btn_hover_bg, 1.0, None);
            }
            // Segoe Fluent Icons: View (shown while hidden) / Hide.
            let glyph = if self.reveal { '\u{ED1A}' } else { '\u{E890}' };
            f.glyph(eye, glyph, 14, t.text_secondary);
        }
        // Keep the caret inside the visible part.
        let caret_x = self.x_of(self.caret, m, dpi);
        let total = self.x_of(self.len(), m, dpi);
        if caret_x - self.scroll > inner.w - 1 {
            self.scroll = caret_x - inner.w + 1;
        }
        if caret_x < self.scroll {
            self.scroll = caret_x;
        }
        self.scroll = self.scroll.clamp(0, (total - inner.w + 1).max(0));

        let ox = inner.x - self.scroll;
        let (a, b) = self.selection();
        if focused && a != b {
            let x0 = (ox + self.x_of(a, m, dpi)).max(inner.x);
            let x1 = (ox + self.x_of(b, m, dpi)).min(inner.right());
            let sh = scale(20, dpi).min(inner.h);
            if x1 > x0 {
                f.rect(
                    Rect::new(x0, inner.y + (inner.h - sh) / 2, x1 - x0, sh),
                    t.accent.base,
                    0.45,
                );
            }
        }
        if !self.text.is_empty() {
            let overflow = total > inner.w;
            if overflow {
                f.clip(Some(inner));
            }
            if self.hidden() {
                // Never draw the password itself.
                let dw = Self::dot_w(dpi);
                let cy = (inner.y + inner.h / 2) as f32;
                for i in 0..self.len() as i32 {
                    let cx = ox + i * dw + dw / 2;
                    if cx > inner.x - dw && cx < inner.right() + dw {
                        f.circle(cx as f32, cy, scale(3, dpi) as f32, t.text_primary, 1.0);
                    }
                }
            } else {
                f.text(
                    Rect::new(ox, inner.y, total + pad, inner.h),
                    self.text.clone(),
                    Font::Body,
                    t.text_primary,
                    Align::Left,
                );
            }
            if overflow {
                f.clip(None);
            }
        }
        if focused {
            let ch = scale(16, dpi).min(inner.h);
            let x = ox + caret_x;
            f.rect(
                Rect::new(x, inner.y + (inner.h - ch) / 2, 1.max(dpi as i32 / 96), ch),
                t.text_primary,
                1.0,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::ApproxMeasure;

    fn ip(s: &str) -> TextInput {
        TextInput::new(s, 15, ipv4_char)
    }

    #[test]
    fn typing_filters_and_limits() {
        let mut t = ip("");
        for c in "192.168.x1.1/24".chars() {
            t.key(&Key::Char(c));
        }
        assert_eq!(t.text(), "192.168.1.124");
        let mut t = TextInput::new("", 3, digit_char);
        assert_eq!(t.key(&Key::Paste("12345\r\n".into())), Edit::Changed);
        assert_eq!(t.text(), "123");
    }

    #[test]
    fn editing_and_selection() {
        let mut t = ip("10.0.0.1");
        t.key(&Key::Back);
        assert_eq!(t.text(), "10.0.0.");
        t.key(&Key::Home { shift: false });
        t.key(&Key::Right { shift: true });
        t.key(&Key::Right { shift: true });
        assert_eq!(t.selection(), (0, 2));
        assert_eq!(t.key(&Key::Copy), Edit::Clipboard("10".into(), false));
        t.key(&Key::Char('7'));
        assert_eq!(t.text(), "7.0.0.");
        t.key(&Key::SelectAll);
        assert_eq!(t.key(&Key::Cut), Edit::Clipboard("7.0.0.".into(), true));
        assert_eq!(t.text(), "");
        t.key(&Key::Delete);
        t.key(&Key::Paste("192.168.137.1".into()));
        assert_eq!(t.text(), "192.168.137.1");
        t.key(&Key::Left { shift: false });
        t.key(&Key::Delete);
        assert_eq!(t.text(), "192.168.137.");
        // Left with a selection collapses to its start.
        t.key(&Key::End { shift: false });
        t.key(&Key::Left { shift: true });
        t.key(&Key::Left { shift: true });
        t.key(&Key::Left { shift: false });
        assert_eq!(t.selection(), (10, 10));
        assert_eq!(t.key(&Key::Enter), Edit::Submit);
        assert_eq!(t.key(&Key::Tab { shift: false }), Edit::Ignored);
    }

    #[test]
    fn masked() {
        let mut t = TextInput::new("pw", 32, any_char);
        t.masked = true;
        t.key(&Key::SelectAll);
        assert_eq!(t.key(&Key::Copy), Edit::Moved);
        assert_eq!(t.key(&Key::Cut), Edit::Moved);
        assert_eq!(t.text(), "pw");
        // The password is never drawn as text; dots have a fixed width, so the caret lands
        // exactly after each one.
        let m = ApproxMeasure { dpi: 96 };
        let th = Theme::new(true, crate::theme::Accent::from_dwm(0xFF0078D4));
        let r = Rect::new(0, 0, 200, 32);
        let mut f = Frame::default();
        t.paint(&mut f, r, true, false, false, "", &th, 96, &m);
        assert!(!f
            .ops
            .iter()
            .any(|o| matches!(o, crate::frame::Op::Text(x) if x.text.contains("pw"))));
        assert_eq!(t.x_of(2, &m, 96), 2 * TextInput::dot_w(96));
        t.click(10 + TextInput::dot_w(96) + 1, r, false, 96, &m);
        assert_eq!(t.caret(), 1);
        // The eye shows the text (and allows copying it).
        t.toggle_reveal();
        let mut f = Frame::default();
        t.paint(&mut f, r, true, false, false, "", &th, 96, &m);
        assert!(f
            .ops
            .iter()
            .any(|o| matches!(o, crate::frame::Op::Text(x) if x.text == "pw")));
        t.key(&Key::SelectAll);
        assert_eq!(t.key(&Key::Copy), Edit::Clipboard("pw".into(), false));
        assert!(TextInput::eye_rect(r, 96).right() <= r.right());
        // Clear button: only while focused with text; restores the default.
        let mut c = TextInput::new("2525", 5, digit_char);
        c.default = "25".into();
        let mut f = Frame::default();
        c.paint(
            &mut f,
            r,
            true,
            false,
            false,
            "",
            &Theme::new(true, crate::theme::Accent::default()),
            96,
            &m,
        );
        assert!(c.clear_visible());
        let cr = c.clear_rect(r, 96);
        c.click(cr.x + 2, r, false, 96, &m);
        assert_eq!(c.text(), "25");
        c.paint(
            &mut f,
            r,
            false,
            false,
            false,
            "",
            &Theme::new(true, crate::theme::Accent::default()),
            96,
            &m,
        );
        assert!(!c.clear_visible());
    }

    #[test]
    fn click_and_scroll() {
        let m = ApproxMeasure { dpi: 96 };
        let th = Theme::new(true, crate::theme::Accent::from_dwm(0xFF0078D4));
        let mut t = TextInput::new("0123456789012345678901234567890123456789", 64, any_char);
        let r = Rect::new(0, 0, 120, 32);
        let mut f = Frame::default();
        t.paint(&mut f, r, true, false, false, "", &th, 96, &m);
        assert!(t.scroll > 0, "caret at the end must scroll into view");
        t.key(&Key::Home { shift: false });
        let mut f = Frame::default();
        t.paint(&mut f, r, true, false, false, "", &th, 96, &m);
        assert_eq!(t.scroll, 0);
        t.click(r.x + 10 + m.text_width("012", Font::Body) + 1, r, false, 96, &m);
        assert_eq!(t.caret(), 3);
    }

    /// Tor ui-design §6.7: a search box has a magnifier on the left (the text starts 20 px
    /// further right) and no underline while empty and not focused.
    #[test]
    fn search_box_has_a_magnifier_and_a_quiet_underline() {
        use crate::frame::Op;
        let m = ApproxMeasure { dpi: 96 };
        let theme = crate::theme::Theme::new(false, crate::theme::Accent::default());
        let rect = Rect::new(10, 10, 200, 32);
        let paint = |search: bool, text: &str, focused: bool| {
            let mut t = TextInput::new(text, 40, any_char);
            t.search = search;
            let mut f = Frame::default();
            t.paint(&mut f, rect, focused, false, false, "Search", &theme, 96, &m);
            f.ops
        };
        let underline = |ops: &[Op]| {
            ops.iter()
                .any(|o| matches!(o, Op::Rect { rect: r, .. } if r.y >= rect.bottom() - 2 && r.w >= rect.w - 4))
        };
        let placeholder_x = |ops: &[Op]| {
            ops.iter()
                .find_map(|o| match o {
                    Op::Text(t) if t.text == "Search" => Some(t.rect.x),
                    _ => None,
                })
                .unwrap()
        };
        let strokes = |ops: &[Op]| ops.iter().filter(|o| matches!(o, Op::Stroke { .. })).count();
        let plain = paint(false, "", false);
        let quiet = paint(true, "", false);
        assert!(underline(&plain), "a normal box keeps its line");
        assert_eq!(strokes(&plain), 0);
        assert_eq!(placeholder_x(&quiet) - placeholder_x(&plain), 20);
        assert!(!underline(&quiet), "empty and not focused: no line");
        // Ring (radius 4.6, line 1.3) and handle (line 1.5) in text_secondary.
        let widths: Vec<f32> = quiet
            .iter()
            .filter_map(|o| match o {
                Op::Stroke { width, color, .. } if *color == theme.text_secondary => Some(*width),
                _ => None,
            })
            .collect();
        assert_eq!(widths, vec![1.3, 1.5]);
        // Focused, or with text: the line is back.
        assert!(underline(&paint(true, "", true)));
        assert!(underline(&paint(true, "abc", false)));
        assert_eq!(strokes(&paint(true, "abc", false)), 2);
    }
}
