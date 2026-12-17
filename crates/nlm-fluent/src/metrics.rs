//! Layout numbers from the design doc (§2), in 96-DPI design pixels.

use crate::Rect;

/// `scale_px(px, dpi) = (px × dpi + 48) / 96` (doc §2).
pub fn scale(px: i32, dpi: u32) -> i32 {
    (px * dpi as i32 + 48) / 96
}

/// GDI font height for a point size: `-(pt × dpi / 72)`.
pub fn font_height(pt: f32, dpi: u32) -> i32 {
    -((pt * dpi as f32 / 72.0).round() as i32)
}

pub const WINDOW_W: i32 = 1140;
pub const WINDOW_H: i32 = 910;
pub const WINDOW_MIN_W: i32 = 880;
pub const WINDOW_MIN_H: i32 = 620;

pub const TITLEBAR_H: i32 = 44;
pub const TITLE_X: i32 = 16;
/// The three caption buttons (minimise, maximise, close), 46 wide each.
pub const CAPTION_BUTTONS_W: i32 = 3 * 46;

/// The title-bar search box (Tor ui-design §6.7, §7.1), in window coordinates: width = the
/// title bar's free width × 0.55 within 240–440, height 26, centred on the whole window,
/// moved left when needed but never over the caption buttons; none when the free width is
/// 320 or less. `title_end` is where the window title's text ends.
pub fn title_search_rect(win_w: i32, title_end: i32, dpi: u32) -> Option<Rect> {
    let s = |v| scale(v, dpi);
    let right = win_w - s(CAPTION_BUTTONS_W) - s(8);
    let left = title_end + s(16);
    let free = right - left;
    if free <= s(320) {
        return None;
    }
    let w = (free * 55 / 100).clamp(s(240), s(440));
    let h = s(26);
    let x = ((win_w - w) / 2).min(right - w).max(left);
    Some(Rect::new(x, (s(TITLEBAR_H) - h) / 2, w, h))
}
pub const RAIL_W: i32 = 220;
pub const RAIL_COLLAPSED_W: i32 = 60;
pub const RAIL_TOGGLE: (i32, i32, i32, i32) = (10, 2, 40, 36);
pub const RAIL_FIRST_ITEM_Y: i32 = 48;
pub const RAIL_ITEM_STEP: i32 = 40;
pub const RAIL_ITEM_H: i32 = 38;
pub const RAIL_ITEM_INSET: i32 = 10;
pub const RAIL_ICON_COL_W: i32 = 40;
pub const RAIL_LABEL_GAP: i32 = 4;
pub const CONTENT_LEFT_PAD: i32 = 18;
pub const PAGE_TITLE_Y: i32 = 25;
pub const FIRST_CARD_Y: i32 = 75;
pub const CARD_GAP: i32 = 10;
pub const CARD_PAD: i32 = 14;
pub const CARD_HEADER_H: i32 = 52;
pub const PANEL_RADIUS: i32 = 10;
/// Corner radii (§4).
pub const RADIUS_CARD: i32 = 8;
pub const RADIUS_DIALOG: i32 = 10;
/// Nav items, dropdown triggers, tool buttons.
pub const RADIUS_CONTROL: i32 = 6;
/// Buttons, inputs, menu items, press mask.
pub const RADIUS_BUTTON: i32 = 5;
pub const RADIUS_CHECK: i32 = 4;
pub const RADIUS_INDICATOR: i32 = 2;
pub const BUTTON_H: i32 = 30;
pub const FLAT_BUTTON_H: i32 = 28;
pub const TOGGLE_W: i32 = 40;
pub const TOGGLE_H: i32 = 20;
pub const NAV_CARD_H: i32 = 64;
pub const NAV_CARD_GAP: i32 = 4;
pub const SCROLLBAR_W: i32 = 10;
pub const SCROLLBAR_MARGIN: i32 = 4;
pub const WHEEL_STEP: i32 = 50;

/// A caption button drawn by DWM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionButton {
    Minimize,
    Maximize,
    Close,
}

/// Which caption button a point is on while the window is maximized. DWM still draws the
/// buttons then, but `DwmDefWindowProc` no longer hit-tests them, so the host does.
/// `bounds` is `DWMWA_CAPTION_BUTTON_BOUNDS` (window-relative); `inset` is how far the
/// client top sits below the window top (the frame pushed off screen); `x`, `y` are
/// window-relative. The buttons are drawn from the client top, `bounds.h` tall, and split
/// into equal thirds; anything right of them (off screen) counts as Close.
pub fn caption_button(bounds: Rect, inset: i32, x: i32, y: i32) -> Option<CaptionButton> {
    if bounds.w <= 0 || bounds.h <= 0 || x < bounds.x || y < 0 || y >= inset + bounds.h {
        return None;
    }
    Some(match (x - bounds.x) * 3 / bounds.w {
        0 => CaptionButton::Minimize,
        1 => CaptionButton::Maximize,
        _ => CaptionButton::Close,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn maximized_caption_buttons() {
        use super::{caption_button, CaptionButton::*};
        use crate::Rect;
        // Measured on a maximized 2560-px-wide window: bounds 2373..2519 x 0..30 relative
        // to the window, whose top 8 px are off screen; DWM draws the buttons below them.
        let b = Rect::new(2373, 0, 146, 30);
        let y = 8 + 15;
        assert_eq!(caption_button(b, 8, 2373 + 10, y), Some(Minimize));
        assert_eq!(caption_button(b, 8, 2373 + 73, y), Some(Maximize));
        assert_eq!(caption_button(b, 8, 2519 - 10, y), Some(Close));
        // The very top-right pixel of the screen still closes (Fitts's law).
        assert_eq!(caption_button(b, 8, 2519, 8), Some(Close));
        assert_eq!(caption_button(b, 8, 2519 + 7, 8), Some(Close));
        // Left of the buttons, or below them, is title bar / page.
        assert_eq!(caption_button(b, 8, 2373 - 1, y), None);
        assert_eq!(caption_button(b, 8, 2400, 8 + 30), None);
        // No bounds reported: nothing to hit.
        assert_eq!(caption_button(Rect::default(), 8, 10, y), None);
    }

    #[test]
    fn scaling() {
        assert_eq!(super::scale(195, 96), 195);
        assert_eq!(super::scale(195, 144), 293);
        assert_eq!(super::font_height(10.0, 96), -13);
    }

    #[test]
    fn spec_values() {
        use super::*;
        assert_eq!((TITLEBAR_H, TITLE_X), (44, 16));
        assert_eq!((RAIL_W, RAIL_COLLAPSED_W), (220, 60));
        assert_eq!((RAIL_ITEM_H, RAIL_ITEM_STEP), (38, 40));
        assert_eq!((CONTENT_LEFT_PAD, CARD_GAP, CARD_PAD, PANEL_RADIUS), (18, 10, 14, 10));
        assert_eq!((RADIUS_CARD, RADIUS_DIALOG, RADIUS_CONTROL), (8, 10, 6));
        assert_eq!((RADIUS_BUTTON, RADIUS_CHECK, RADIUS_INDICATOR), (5, 4, 2));
        assert_eq!((BUTTON_H, FLAT_BUTTON_H, TOGGLE_W, TOGGLE_H), (30, 28, 40, 20));
        assert_eq!((NAV_CARD_H, NAV_CARD_GAP), (64, 4));
    }

    #[test]
    fn title_search_box_is_centred_in_the_title_bar() {
        use super::*;
        // Wide window: 440 wide, centred on the whole window, 26 high, middle of the bar.
        let r = title_search_rect(1400, 200, 96).unwrap();
        assert_eq!((r.w, r.h, r.y), (440, 26, 9));
        assert_eq!(r.x + r.w / 2, 700);
        // Narrower: 0.55 of the free width, still centred.
        let r = title_search_rect(1000, 200, 96).unwrap();
        let free = 1000 - 138 - 8 - 216;
        assert_eq!(r.w, free * 55 / 100);
        assert_eq!(r.x, (1000 - r.w) / 2);
        // Never over the caption buttons; hidden when the free width is 320 or less.
        let r = title_search_rect(800, 300, 96).unwrap();
        assert!(r.right() <= 800 - 138 - 8 && r.x >= 316);
        assert_eq!(title_search_rect(700, 220, 96), None);
        // 150 %: everything scales.
        assert_eq!(title_search_rect(2100, 300, 144).unwrap().h, 39);
    }
}
