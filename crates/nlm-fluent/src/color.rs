//! Colors are `0x00RRGGBB` (as in the design doc tables).

pub type Rgb = u32;

pub fn r(c: Rgb) -> u8 {
    (c >> 16) as u8
}
pub fn g(c: Rgb) -> u8 {
    (c >> 8) as u8
}
pub fn b(c: Rgb) -> u8 {
    c as u8
}

pub fn rgb(r: u8, g: u8, b: u8) -> Rgb {
    ((r as u32) << 16) | ((g as u32) << 8) | b as u32
}

/// Linear interpolation, `t` in 0..=1.
pub fn lerp(c1: Rgb, c2: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let ch = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8;
    rgb(ch(r(c1), r(c2)), ch(g(c1), g(c2)), ch(b(c1), b(c2)))
}

pub fn mix_white(c: Rgb, t: f32) -> Rgb {
    lerp(c, 0xFFFFFF, t)
}

pub fn mix_black(c: Rgb, t: f32) -> Rgb {
    lerp(c, 0x000000, t)
}

/// YIQ brightness 0..=255 (doc §3.2: ≥ 150 → dark text on the accent).
pub fn yiq(c: Rgb) -> u32 {
    (r(c) as u32 * 299 + g(c) as u32 * 587 + b(c) as u32 * 114) / 1000
}

/// GDI COLORREF (`0x00BBGGRR`).
pub fn to_colorref(c: Rgb) -> u32 {
    ((b(c) as u32) << 16) | ((g(c) as u32) << 8) | r(c) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basics() {
        assert_eq!(lerp(0x000000, 0xFFFFFF, 0.5), 0x808080);
        assert_eq!(to_colorref(0x0078D4), 0xD47800);
        assert!(yiq(0xFFFFFF) > 250 && yiq(0x000000) == 0);
    }
}
