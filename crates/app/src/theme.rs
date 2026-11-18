//! Colours and font faces for the palette window. The palette paints from this file only.
//!
//! The default family is Uika canon (ADR-0011, `design/uika-canonical.css`): Doloris for dark,
//! Sumimi for light. The other families are adapted from Yozora and mh-ticker, plus a Tachyon
//! family whose colours are taken from Agnes Tachyon (owner decision, 2026-11-18). Every face
//! holds 4.5:1 for text roles on every background (tested below).

use std::sync::atomic::{AtomicUsize, Ordering};

use tachyon_core::config::{ThemeFamily, ThemeSetting};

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

/// Every colour the palette window paints with. Fields keep the canon roles: `accent` is the one
/// accent (selection bar, focus ring), `accent_bright` the match highlight, `secondary` the
/// quiet second colour (scope chip, cloud tag), `lining` warnings and failures only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub name: &'static str,
    pub light: bool,
    pub ground: Rgb,
    pub panel: Rgb,
    pub panel_2: Rgb,
    pub input: Rgb,
    pub line: Rgb,
    pub line_strong: Rgb,
    pub accent: Rgb,
    pub accent_bright: Rgb,
    pub secondary: Rgb,
    pub bright: Rgb,
    pub lining: Rgb,
    pub text: Rgb,
    pub muted: Rgb,
}

impl Palette {
    pub const fn backgrounds(&self) -> [Rgb; 4] {
        [self.ground, self.panel, self.panel_2, self.input]
    }
}

const fn hex(v: u32) -> Rgb {
    Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// Uika canon, Doloris face (`design/uika-canonical.css` `:root`).
pub const UIKA_DARK: Palette = Palette {
    name: "uika",
    light: false,
    ground: hex(0x0b0913),
    panel: hex(0x14101c),
    panel_2: hex(0x1a1424),
    input: hex(0x0e0b16),
    line: hex(0x2e2440),
    line_strong: hex(0x3c2f52),
    accent: hex(0xbb9955),
    accent_bright: hex(0xd8b878),
    secondary: hex(0xa497d6),
    bright: hex(0xe9e4da),
    lining: hex(0xd9737c),
    text: hex(0xd8d4ce),
    muted: hex(0x97908f),
};

/// Uika canon, Sumimi face (`design/uika-canonical.css` `[data-face="sumimi"]`). Canon `--gold`
/// and `--gold-bright` fall below 4.5:1 on `--bg-input`, so the accent is Yozora's sumimi
/// `--accent-strong` and the match highlight and lavender are darkened one step.
pub const UIKA_LIGHT: Palette = Palette {
    name: "uika",
    light: true,
    ground: hex(0xf7f3ea),
    panel: hex(0xfffdf8),
    panel_2: hex(0xf6f1e6),
    input: hex(0xefe9db),
    line: hex(0xd9cfae),
    line_strong: hex(0xc2b184),
    accent: hex(0x765a1b),
    accent_bright: hex(0x6a5017),
    secondary: hex(0x65569c),
    bright: hex(0x241f18),
    lining: hex(0x9c3f47),
    text: hex(0x37302a),
    muted: hex(0x6f665b),
};

/// Agnes Tachyon (Umamusume), colours only: chestnut hair for the grounds, the white lab coat for
/// text, the chartreuse glow of her test tubes for the accent, her red eyes for the second colour.
pub const TACHYON_DARK: Palette = Palette {
    name: "tachyon",
    light: false,
    ground: hex(0x110c0a),
    panel: hex(0x1a1310),
    panel_2: hex(0x231a15),
    input: hex(0x0d0908),
    line: hex(0x3b2b22),
    line_strong: hex(0x5a4232),
    accent: hex(0xb5dc3c),
    accent_bright: hex(0xd3f07a),
    secondary: hex(0xec7d88),
    bright: hex(0xf4f0e8),
    lining: hex(0xf08a6c),
    text: hex(0xe6dfd4),
    muted: hex(0xa8998a),
};

/// The light face of the same palette: lab-coat white grounds, chestnut text, a deep potion green
/// for the accent so it holds 4.5:1 on white.
pub const TACHYON_LIGHT: Palette = Palette {
    name: "tachyon",
    light: true,
    ground: hex(0xf6f3ec),
    panel: hex(0xfffdf9),
    panel_2: hex(0xf0ebe1),
    input: hex(0xece6da),
    line: hex(0xddd3c2),
    line_strong: hex(0xb9a88f),
    accent: hex(0x4c6a0e),
    accent_bright: hex(0x3e5709),
    secondary: hex(0xa3303f),
    bright: hex(0x2a1a12),
    lining: hex(0xa8321f),
    text: hex(0x3a2a20),
    muted: hex(0x6b5a4c),
};

/// Yozora `astra` (`internal/server/ui.html`).
pub const ASTRA_DARK: Palette = Palette {
    name: "astra",
    light: false,
    ground: hex(0x0e1014),
    panel: hex(0x15181e),
    panel_2: hex(0x1b1f26),
    input: hex(0x0b0d10),
    line: hex(0x2a2f38),
    line_strong: hex(0x454c58),
    accent: hex(0x8fb0ec),
    accent_bright: hex(0xa9c3f2),
    secondary: hex(0x6cc394),
    bright: hex(0xf4f5f7),
    lining: hex(0xf08a7e),
    text: hex(0xe6e8ec),
    muted: hex(0xb4b9c3),
};

/// Yozora `astra-light`.
pub const ASTRA_LIGHT: Palette = Palette {
    name: "astra",
    light: true,
    ground: hex(0xf3f2ee),
    panel: hex(0xfbfaf7),
    panel_2: hex(0xebe9e3),
    input: hex(0xe9e7e1),
    line: hex(0xd6d3ca),
    line_strong: hex(0xa9a59a),
    accent: hex(0x214c96),
    accent_bright: hex(0x1a3d7a),
    secondary: hex(0x1d6b45),
    bright: hex(0x15171c),
    lining: hex(0xa8261b),
    text: hex(0x15171c),
    muted: hex(0x454a54),
};

/// Yozora `pine`.
pub const PINE_DARK: Palette = Palette {
    name: "pine",
    light: false,
    ground: hex(0x07100d),
    panel: hex(0x0d1a15),
    panel_2: hex(0x13241e),
    input: hex(0x050c0a),
    line: hex(0x1f332a),
    line_strong: hex(0x5f7a72),
    accent: hex(0xc6a15b),
    accent_bright: hex(0xd4b372),
    secondary: hex(0x6ecbd0),
    bright: hex(0xf3f5ee),
    lining: hex(0xdd8173),
    text: hex(0xe7eadf),
    muted: hex(0xafc0b5),
};

/// Yozora `ledger`, the light partner of `pine`.
pub const PINE_LIGHT: Palette = Palette {
    name: "pine",
    light: true,
    ground: hex(0xfbf8f3),
    panel: hex(0xf7f3ec),
    panel_2: hex(0xf0eadf),
    input: hex(0xece5d6),
    line: hex(0xd9d0bf),
    line_strong: hex(0x5f7a72),
    accent: hex(0x1f4d3f),
    accent_bright: hex(0x2c6553),
    secondary: hex(0x1f6b70),
    bright: hex(0x1d1a16),
    lining: hex(0x9a3a33),
    text: hex(0x1d1a16),
    muted: hex(0x4a443c),
};

/// mh-ticker `midnight` (`src/theme.rs`).
pub const MIDNIGHT_DARK: Palette = Palette {
    name: "midnight",
    light: false,
    ground: hex(0x121418),
    panel: hex(0x1c1f25),
    panel_2: hex(0x23272e),
    input: hex(0x0f1115),
    line: hex(0x343840),
    line_strong: hex(0x4a505b),
    accent: hex(0x9678ff),
    accent_bright: hex(0xb39dff),
    secondary: hex(0xf0b43c),
    bright: hex(0xebeef2),
    lining: hex(0xf06c6c),
    text: hex(0xd8dce2),
    muted: hex(0x9aa1ac),
};

/// mh-ticker `paper`, the light partner of `midnight`.
pub const MIDNIGHT_LIGHT: Palette = Palette {
    name: "midnight",
    light: true,
    ground: hex(0xf7f5f0),
    panel: hex(0xfffffc),
    panel_2: hex(0xf1eee7),
    input: hex(0xfaf9f5),
    line: hex(0xd2cec6),
    line_strong: hex(0xb0aba1),
    accent: hex(0x3456c4),
    accent_bright: hex(0x2a46a0),
    secondary: hex(0x8a5f06),
    bright: hex(0x18181a),
    lining: hex(0xba2e2e),
    text: hex(0x18181a),
    muted: hex(0x5c5c58),
};

/// Every palette, dark then light per family.
pub const ALL: [Palette; 10] = [
    UIKA_DARK,
    UIKA_LIGHT,
    TACHYON_DARK,
    TACHYON_LIGHT,
    ASTRA_DARK,
    ASTRA_LIGHT,
    PINE_DARK,
    PINE_LIGHT,
    MIDNIGHT_DARK,
    MIDNIGHT_LIGHT,
];

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// The palette the window paints with now. Set by [`activate`] when the palette opens.
pub fn active() -> &'static Palette {
    &ALL[ACTIVE.load(Ordering::Relaxed).min(ALL.len() - 1)]
}

/// Picks the palette for `family` and `mode`. `System` follows `AppsUseLightTheme`; when the
/// system value cannot be read the dark face is used.
pub fn resolve(family: ThemeFamily, mode: ThemeSetting, system_light: Option<bool>) -> Palette {
    let light = match mode {
        ThemeSetting::Dark => false,
        ThemeSetting::Light => true,
        ThemeSetting::System => system_light.unwrap_or(false),
    };
    let base = match family {
        ThemeFamily::Uika => 0,
        ThemeFamily::Tachyon => 2,
        ThemeFamily::Astra => 4,
        ThemeFamily::Pine => 6,
        ThemeFamily::Midnight => 8,
    };
    ALL[base + usize::from(light)]
}

/// Resolves and makes the result the [`active`] palette.
pub fn activate(family: ThemeFamily, mode: ThemeSetting, system_light: Option<bool>) -> Palette {
    let p = resolve(family, mode, system_light);
    if let Some(i) = ALL.iter().position(|x| *x == p) {
        ACTIVE.store(i, Ordering::Relaxed);
    }
    p
}

/// Canon face stacks; the first installed face wins, Windows faces are the fallbacks.
pub const FONT_BODY: &[&str] = &["Outfit", "Segoe UI"];
pub const FONT_MONO: &[&str] = &["JetBrains Mono", "Cascadia Mono", "Consolas"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_palette_meets_wcag_aa_for_text() {
        for p in ALL {
            for bg in p.backgrounds() {
                for (role, fg, min) in [
                    ("text", p.text, 4.5),
                    ("muted", p.muted, 4.5),
                    ("accent", p.accent, 4.5),
                    ("accent_bright", p.accent_bright, 4.5),
                    ("secondary", p.secondary, 4.5),
                    ("lining", p.lining, 4.5),
                    ("bright", p.bright, 7.0),
                ] {
                    let r = contrast(fg, bg);
                    assert!(
                        r >= min,
                        "{} {} {role} {fg:?} on {bg:?}: {r:.2}",
                        p.name,
                        if p.light { "light" } else { "dark" }
                    );
                }
            }
        }
    }

    #[test]
    fn faces_follow_the_mode_and_the_system() {
        use ThemeSetting::{Dark, Light, System};
        assert!(!resolve(ThemeFamily::Uika, Dark, Some(true)).light);
        assert!(resolve(ThemeFamily::Uika, Light, Some(false)).light);
        assert!(resolve(ThemeFamily::Tachyon, System, Some(true)).light);
        assert!(!resolve(ThemeFamily::Tachyon, System, None).light);
        assert_eq!(resolve(ThemeFamily::Uika, System, Some(false)), UIKA_DARK);
        for f in [
            ThemeFamily::Uika,
            ThemeFamily::Tachyon,
            ThemeFamily::Astra,
            ThemeFamily::Pine,
            ThemeFamily::Midnight,
        ] {
            for m in [Dark, Light] {
                let p = resolve(f, m, None);
                assert_eq!(p.name, f.name());
                assert_eq!(p.light, m == Light);
            }
        }
    }

    #[test]
    fn activate_switches_the_active_palette() {
        activate(ThemeFamily::Pine, ThemeSetting::Light, None);
        assert_eq!(*active(), PINE_LIGHT);
        activate(ThemeFamily::Uika, ThemeSetting::Dark, None);
        assert_eq!(*active(), UIKA_DARK);
    }

    #[test]
    fn colorref_is_bgr() {
        assert_eq!(UIKA_DARK.accent.colorref(), 0x0055_99bb);
    }
}
