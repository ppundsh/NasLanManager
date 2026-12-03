//! Theme tokens (doc §3.1) and accent derivation (doc §3.2).

use crate::color::{lerp, mix_black, mix_white, yiq, Rgb};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Accent {
    pub base: Rgb,
    pub light1: Rgb,
    pub light2: Rgb,
    pub dark1: Rgb,
    pub dark2: Rgb,
}

impl Default for Accent {
    fn default() -> Self {
        Self {
            base: 0x0078D4,
            light1: 0x4CA0E0,
            light2: 0x60CDFF,
            dark1: 0x005A9E,
            dark2: 0x004578,
        }
    }
}

impl Accent {
    /// `HKCU\…\Explorer\Accent\AccentPalette`: 8 RGBA entries; 1..=5 are
    /// Light2, Light1, Base, Dark1, Dark2.
    pub fn from_palette(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 24 {
            return None;
        }
        let e = |i: usize| ((bytes[i * 4] as u32) << 16) | ((bytes[i * 4 + 1] as u32) << 8) | bytes[i * 4 + 2] as u32;
        Some(Self {
            light2: e(1),
            light1: e(2),
            base: e(3),
            dark1: e(4),
            dark2: e(5),
        })
    }

    /// `HKCU\Software\Microsoft\Windows\DWM\AccentColor` (0xAABBGGRR).
    pub fn from_dwm(abgr: u32) -> Self {
        let base = ((abgr & 0xFF) << 16) | (abgr & 0xFF00) | ((abgr >> 16) & 0xFF);
        Self {
            base,
            light1: mix_white(base, 0.28),
            light2: mix_white(base, 0.45),
            dark1: mix_black(base, 0.18),
            dark2: mix_black(base, 0.34),
        }
    }

    pub fn hover(&self) -> Rgb {
        mix_white(self.base, 0.14)
    }

    pub fn pressed(&self) -> Rgb {
        self.dark1
    }

    pub fn checkbox_hover(&self) -> Rgb {
        mix_black(self.base, 0.16)
    }

    /// Accent-colored text on the normal background.
    pub fn text(&self, dark: bool) -> Rgb {
        if dark {
            if yiq(self.light1) < 120 {
                self.light2
            } else {
                self.light1
            }
        } else {
            self.dark1
        }
    }

    /// Text drawn on top of the accent fill.
    pub fn on_accent(&self) -> Rgb {
        if yiq(self.base) >= 150 {
            0x111111
        } else {
            0xFFFFFF
        }
    }

    /// Faint accent-tinted background.
    pub fn tint(&self, dark: bool) -> Rgb {
        if dark {
            lerp(0x202020, self.base, 0.22)
        } else {
            lerp(0xFFFFFF, self.base, 0.12)
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub accent: Accent,
    pub win_bg: Rgb,
    pub sidebar_bg: Rgb,
    pub card_bg: Rgb,
    pub card_border: Rgb,
    pub sub_card_bg: Rgb,
    pub sub_card_border: Rgb,
    pub input_bg: Rgb,
    pub input_border: Rgb,
    pub btn_bg: Rgb,
    pub btn_border: Rgb,
    pub btn_hover_bg: Rgb,
    pub btn_hover_border: Rgb,
    pub text_bright: Rgb,
    pub text_primary: Rgb,
    pub text_secondary: Rgb,
    pub text_muted: Rgb,
    pub text_disabled: Rgb,
    pub status_ok: Rgb,
    pub status_warn: Rgb,
    pub status_err: Rgb,
    pub divider: Rgb,
    pub caution_bg: Rgb,
    pub caution_border: Rgb,
    pub caution_text: Rgb,
    pub modal_backdrop: Rgb,
    pub scrollbar_track: Rgb,
    pub scrollbar_thumb: Rgb,
    /// Overlay used for rail items: white (dark) / black (light).
    pub overlay: Rgb,
}

impl Theme {
    pub fn new(dark: bool, accent: Accent) -> Self {
        if dark {
            Self {
                dark,
                accent,
                win_bg: 0x19191C,
                sidebar_bg: 0x1E1B1B,
                card_bg: 0x202024,
                card_border: 0x2D2D33,
                sub_card_bg: 0x17171B,
                sub_card_border: 0x28282F,
                input_bg: 0x1B1B1E,
                input_border: 0x404045,
                btn_bg: 0x222020,
                btn_border: 0x443D3D,
                btn_hover_bg: 0x2E2B2B,
                btn_hover_border: 0x666666,
                text_bright: 0xFFFFFF,
                text_primary: 0xF0F0F0,
                text_secondary: 0xD0D0D0,
                text_muted: 0xA0A0A0,
                text_disabled: 0x888888,
                status_ok: 0x5FCB6C,
                status_warn: 0xFFB833,
                status_err: 0xEE5555,
                divider: 0x28282F,
                caution_bg: 0x3D2C18,
                caution_border: 0x9E6430,
                caution_text: 0xFFE09C,
                modal_backdrop: 0x121214,
                scrollbar_track: 0x1C1C20,
                scrollbar_thumb: 0x44444A,
                overlay: 0xFFFFFF,
            }
        } else {
            Self {
                dark,
                accent,
                win_bg: 0xF3F3F3,
                sidebar_bg: 0xECECEC,
                card_bg: 0xFFFFFF,
                card_border: 0xE5E5E5,
                sub_card_bg: 0xF9F9F9,
                sub_card_border: 0xE5E5E5,
                input_bg: 0xFFFFFF,
                input_border: 0xCCCCCC,
                btn_bg: 0xFBFBFB,
                btn_border: 0xDCDCDC,
                btn_hover_bg: 0xF2F2F2,
                btn_hover_border: 0xBDBDBD,
                text_bright: 0x000000,
                text_primary: 0x1A1A1A,
                text_secondary: 0x3A3A3A,
                text_muted: 0x5C5C5C,
                text_disabled: 0x9E9E9E,
                status_ok: 0x0F7B0F,
                status_warn: 0x9D5D00,
                status_err: 0xC42B1C,
                divider: 0xE5E5E5,
                caution_bg: 0xFFF4CE,
                caution_border: 0xE6B800,
                caution_text: 0x664400,
                modal_backdrop: 0xE6E6E6,
                scrollbar_track: 0xEBEBEB,
                scrollbar_thumb: 0xB8B8B8,
                overlay: 0x000000,
            }
        }
    }

    /// Rail item overlay alpha (doc §7): (hover-or-selected, selected-and-hover).
    pub fn rail_alphas(&self) -> (f32, f32) {
        if self.dark {
            (16.0 / 255.0, 10.0 / 255.0)
        } else {
            (11.0 / 255.0, 7.0 / 255.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_parsing() {
        let mut pal = [0u8; 32];
        pal[12..16].copy_from_slice(&[0x00, 0x78, 0xD4, 0x00]);
        assert_eq!(Accent::from_palette(&pal).unwrap().base, 0x0078D4);
        assert_eq!(Accent::from_dwm(0xFFD47800).base, 0x0078D4);
        assert_eq!(Accent::default().on_accent(), 0xFFFFFF);
    }
}
