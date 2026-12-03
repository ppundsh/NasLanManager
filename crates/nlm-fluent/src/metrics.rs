//! Layout numbers from the design doc (§2), in 96-DPI design pixels.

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
pub const TITLEBAR_H: i32 = 48;
pub const TITLE_X: i32 = 20;
pub const RAIL_W: i32 = 195;
pub const RAIL_COLLAPSED_W: i32 = 60;
pub const RAIL_TOGGLE: (i32, i32, i32, i32) = (10, 2, 40, 36);
pub const RAIL_FIRST_ITEM_Y: i32 = 48;
pub const RAIL_ITEM_STEP: i32 = 44;
pub const RAIL_ITEM_H: i32 = 40;
pub const RAIL_ITEM_INSET: i32 = 10;
pub const RAIL_ICON_COL_W: i32 = 40;
pub const RAIL_LABEL_GAP: i32 = 4;
pub const CONTENT_LEFT_PAD: i32 = 25;
pub const PAGE_TITLE_Y: i32 = 25;
pub const FIRST_CARD_Y: i32 = 75;
pub const CARD_GAP: i32 = 14;
pub const CARD_PAD: i32 = 18;
pub const CARD_HEADER_H: i32 = 52;
pub const PANEL_RADIUS: i32 = 10;
pub const SCROLLBAR_W: i32 = 10;
pub const SCROLLBAR_MARGIN: i32 = 4;
pub const WHEEL_STEP: i32 = 50;

#[cfg(test)]
mod tests {
    #[test]
    fn scaling() {
        assert_eq!(super::scale(195, 96), 195);
        assert_eq!(super::scale(195, 144), 293);
        assert_eq!(super::font_height(10.0, 96), -13);
    }
}
