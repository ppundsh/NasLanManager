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
                win_bg: 0x181818,
                sidebar_bg: 0x181818,
                card_bg: 0x262626,
                card_border: 0x393939,
                sub_card_bg: 0x373737,
                sub_card_border: 0x393939,
                input_bg: 0x373737,
                input_border: 0x38383C,
                btn_bg: 0x373737,
                btn_border: 0x393939,
                btn_hover_bg: 0x3E3E3E,
                btn_hover_border: 0x666666,
                text_bright: 0xFFFFFF,
                text_primary: 0xF3F3F3,
                text_secondary: 0xAFAFAF,
                text_muted: 0xAFAFAF,
                text_disabled: 0x616161,
                status_ok: 0x6CCB5F,
                status_warn: 0xFCE100,
                status_err: 0xFF99A4,
                divider: 0x141414,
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
                win_bg: 0xEEEEEE,
                sidebar_bg: 0xEEEEEE,
                card_bg: 0xFCFCFC,
                card_border: 0xE6E6E6,
                sub_card_bg: 0xFFFFFF,
                sub_card_border: 0xE6E6E6,
                input_bg: 0xFFFFFF,
                input_border: 0xE6E6E6,
                btn_bg: 0xFFFFFF,
                btn_border: 0xE6E6E6,
                btn_hover_bg: 0xF6F6F6,
                btn_hover_border: 0xBDBDBD,
                text_bright: 0x000000,
                text_primary: 0x1A1A1A,
                text_secondary: 0x606060,
                text_muted: 0x606060,
                text_disabled: 0xB9B9B9,
                status_ok: 0x0F7B0F,
                status_warn: 0x9D5D00,
                status_err: 0xC42B1C,
                divider: 0xE4E4E4,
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
            (15.0 / 255.0, 10.0 / 255.0)
        } else {
            (9.0 / 255.0, 6.0 / 255.0)
        }
    }

    /// Primary-button hover fill (§5.3): accent base shifted by 20 (light, darker) or 24
    /// (dark, lighter) per channel, saturating.
    pub fn accent_hover(&self) -> Rgb {
        let b = self.accent.base;
        let sh = |c: u32| -> u32 {
            if self.dark {
                (c + 24).min(255)
            } else {
                c.saturating_sub(20)
            }
        };
        (sh((b >> 16) & 0xFF) << 16) | (sh((b >> 8) & 0xFF) << 8) | sh(b & 0xFF)
    }

    /// The shutdown countdown's seconds on a whole second (design §3.4); half-way to the next
    /// one they are `status_err`.
    pub fn countdown_hot(&self) -> Rgb {
        if self.dark {
            0xFF3B3B
        } else {
            0xFF1A1A
        }
    }

    /// The strip that holds a window's or dialog's buttons.
    pub fn footer_bg(&self) -> Rgb {
        if self.dark {
            0x181818
        } else {
            0xECECEC
        }
    }

    /// Global press mask (§5.3): colour and alpha laid over a pressed control.
    pub fn pressed_overlay(&self) -> (Rgb, f32) {
        if self.dark {
            (0x000000, 46.0 / 255.0)
        } else {
            (0xFFFFFF, 80.0 / 255.0)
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

    #[test]
    fn tokens_match_spec() {
        let l = Theme::new(false, Accent::default());
        let d = Theme::new(true, Accent::default());
        assert_eq!((l.win_bg, d.win_bg), (0xEEEEEE, 0x181818));
        assert_eq!((l.sidebar_bg, d.sidebar_bg), (0xEEEEEE, 0x181818));
        assert_eq!((l.card_bg, d.card_bg), (0xFCFCFC, 0x262626));
        for (t, v) in [(l, 0xFFFFFF), (d, 0x373737)] {
            assert_eq!((t.btn_bg, t.input_bg, t.sub_card_bg), (v, v, v));
        }
        assert_eq!((l.btn_hover_bg, d.btn_hover_bg), (0xF6F6F6, 0x3E3E3E));
        for (t, v) in [(l, 0xE6E6E6), (d, 0x393939)] {
            assert_eq!((t.card_border, t.btn_border, t.sub_card_border), (v, v, v));
        }
        assert_eq!((l.input_border, d.input_border), (0xE6E6E6, 0x38383C));
        assert_eq!((l.text_primary, d.text_primary), (0x1A1A1A, 0xF3F3F3));
        assert_eq!((l.text_secondary, d.text_secondary), (0x606060, 0xAFAFAF));
        assert_eq!((l.text_muted, d.text_muted), (0x606060, 0xAFAFAF));
        assert_eq!((l.text_disabled, d.text_disabled), (0xB9B9B9, 0x616161));
        assert_eq!((l.status_ok, d.status_ok), (0x0F7B0F, 0x6CCB5F));
        assert_eq!((l.status_warn, d.status_warn), (0x9D5D00, 0xFCE100));
        assert_eq!((l.status_err, d.status_err), (0xC42B1C, 0xFF99A4));
        assert_eq!((l.divider, d.divider), (0xE4E4E4, 0x141414));
    }

    #[test]
    fn accent_hover_and_press_mask() {
        let a = Accent::default(); // 0x0078D4
        assert_eq!(Theme::new(false, a).accent_hover(), 0x0064C0);
        assert_eq!(Theme::new(true, a).accent_hover(), 0x1890EC);
        let sat = Accent { base: 0x0A0AFF, ..a };
        let lo = Accent { base: 0x0A1014, ..a };
        assert_eq!(Theme::new(false, lo).accent_hover(), 0x000000);
        assert_eq!(Theme::new(true, sat).accent_hover(), 0x2222FF);
        assert_eq!(Theme::new(true, a).pressed_overlay(), (0x000000, 46.0 / 255.0));
        assert_eq!(Theme::new(false, a).pressed_overlay(), (0xFFFFFF, 80.0 / 255.0));
    }

    /// The shutdown countdown (design §3.4): the bright red of a whole second, and the
    /// footer strip of the alert window.
    #[test]
    fn countdown_tokens() {
        let a = Accent::default();
        assert_eq!(Theme::new(false, a).countdown_hot(), 0xFF1A1A);
        assert_eq!(Theme::new(true, a).countdown_hot(), 0xFF3B3B);
        assert_eq!(Theme::new(false, a).footer_bg(), 0xECECEC);
        assert_eq!(Theme::new(true, a).footer_bg(), 0x181818);
    }

    #[test]
    fn rail_alphas_match_spec() {
        let a = Accent::default();
        assert_eq!(Theme::new(true, a).rail_alphas(), (15.0 / 255.0, 10.0 / 255.0));
        assert_eq!(Theme::new(false, a).rail_alphas(), (9.0 / 255.0, 6.0 / 255.0));
    }
}
