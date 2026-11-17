//! Canon colours and font faces for the palette window (ADR-0011,
//! `design/uika-canonical.css`, Doloris face). The palette paints from these constants only.

/// An sRGB colour. `colorref()` packs it for GDI (`0x00BBGGRR`); egui takes the tuple.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const fn colorref(self) -> u32 {
        (self.0 as u32) | ((self.1 as u32) << 8) | ((self.2 as u32) << 16)
    }

    fn channel(c: u8) -> f64 {
        let c = c as f64 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    /// WCAG 2.x relative luminance.
    pub fn luminance(self) -> f64 {
        0.2126 * Self::channel(self.0)
            + 0.7152 * Self::channel(self.1)
            + 0.0722 * Self::channel(self.2)
    }
}

/// WCAG 2.x contrast ratio between two colours.
pub fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (la, lb) = (a.luminance(), b.luminance());
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

pub const BG_GROUND: Rgb = Rgb(0x0b, 0x09, 0x13);
pub const BG_PANEL: Rgb = Rgb(0x14, 0x10, 0x1c);
pub const BG_PANEL_2: Rgb = Rgb(0x1a, 0x14, 0x24);
pub const BG_INPUT: Rgb = Rgb(0x0e, 0x0b, 0x16);
pub const LINE: Rgb = Rgb(0x2e, 0x24, 0x40);
pub const LINE_STRONG: Rgb = Rgb(0x3c, 0x2f, 0x52);
/// Uika gold, the one accent: selection bar, focus ring, match highlight.
pub const GOLD: Rgb = Rgb(0xbb, 0x99, 0x55);
pub const GOLD_BRIGHT: Rgb = Rgb(0xd8, 0xb8, 0x78);
pub const LAVENDER: Rgb = Rgb(0xa4, 0x97, 0xd6);
pub const PLATINUM: Rgb = Rgb(0xe9, 0xe4, 0xda);
/// Red lining: warnings and failures only.
pub const LINING: Rgb = Rgb(0xa2, 0x43, 0x4d);
pub const TEXT: Rgb = Rgb(0xd8, 0xd4, 0xce);
pub const MUTED: Rgb = Rgb(0x97, 0x90, 0x8f);

/// Canon face stacks; the first installed face wins, Windows faces are the fallbacks.
pub const FONT_BODY: &[&str] = &["Outfit", "Segoe UI"];
pub const FONT_MONO: &[&str] = &["JetBrains Mono", "Cascadia Mono", "Consolas"];

/// Theme the palette paints with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeKind {
    Dark,
}

/// Resolves the `theme` setting against the system preference (`AppsUseLightTheme`). Only the
/// dark canon tokens exist, so every input resolves to dark until canon light tokens are added to
/// this file (baseline D4). `system_light` is read so the call sites are already in place.
pub fn resolve_theme(
    _setting: tachyon_core::config::ThemeSetting,
    _system_light: Option<bool>,
) -> ThemeKind {
    ThemeKind::Dark
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_pairs_meet_wcag_aa() {
        for bg in [BG_GROUND, BG_PANEL, BG_PANEL_2, BG_INPUT] {
            assert!(contrast(TEXT, bg) >= 4.5, "text on {bg:?}");
            assert!(contrast(MUTED, bg) >= 4.5, "muted on {bg:?}");
            assert!(contrast(GOLD, bg) >= 4.5, "gold on {bg:?}");
            assert!(contrast(PLATINUM, bg) >= 7.0, "platinum on {bg:?}");
        }
    }

    #[test]
    fn every_theme_input_resolves_to_dark_until_light_tokens_exist() {
        use tachyon_core::config::ThemeSetting::{Dark, System};
        for s in [System, Dark] {
            for l in [None, Some(true), Some(false)] {
                assert_eq!(resolve_theme(s, l), ThemeKind::Dark);
            }
        }
    }

    #[test]
    fn colorref_is_bgr() {
        assert_eq!(GOLD.colorref(), 0x0055_99bb);
    }
}
