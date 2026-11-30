//! omadoc's design tokens: every color in the interface is one of these
//! roles, derived from the Omarchy theme's background and foreground. Mixing
//! from one toward the other works the same for dark and light themes, so the
//! window matches whichever theme is active rather than being a fixed grey.

use std::collections::HashMap;

/// Used when no theme is installed: omadoc's original dark look.
pub const DEFAULT_BACKGROUND: u32 = 0x0d0e12;
pub const DEFAULT_FOREGROUND: u32 = 0xf3f4f6;
pub const DEFAULT_ERROR: u32 = 0xef4444;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    /// The window and the area around the page.
    pub base: u32,
    /// Sidebars, the header, cards.
    pub panel: u32,
    /// Things floating above panels: menus, the search and page bars, inputs.
    pub raised: u32,
    /// The background under the pointer, and pressed or active controls.
    pub hover: u32,
    pub border: u32,
    /// Borders that must stand out, like a focused field or a floating badge.
    pub border_strong: u32,
    /// Titles and anything the reader must read.
    pub text: u32,
    /// Body text in lists.
    pub text_soft: u32,
    /// Labels and secondary information.
    pub muted: u32,
    /// Hints and placeholders.
    pub faint: u32,
    pub error: u32,
}

impl Default for Palette {
    fn default() -> Self {
        Self::new(DEFAULT_BACKGROUND, DEFAULT_FOREGROUND, DEFAULT_ERROR)
    }
}

impl Palette {
    pub fn new(background: u32, foreground: u32, error: u32) -> Self {
        let toward_text = |amount| mix(background, foreground, amount);
        Self {
            base: background,
            panel: toward_text(0.03),
            raised: toward_text(0.06),
            hover: toward_text(0.10),
            border: toward_text(0.13),
            border_strong: toward_text(0.24),
            text: foreground,
            text_soft: toward_text(0.82),
            muted: toward_text(0.62),
            faint: toward_text(0.45),
            error,
        }
    }

    /// The palette for a theme's `colors.toml`, falling back to the defaults
    /// for any color the theme leaves out.
    pub fn from_theme(colors: &HashMap<String, u32>) -> Self {
        let get = |key: &str, fallback| colors.get(key).copied().unwrap_or(fallback);
        Self::new(
            get("background", DEFAULT_BACKGROUND),
            get("foreground", DEFAULT_FOREGROUND),
            get("red", DEFAULT_ERROR),
        )
    }

    pub fn is_light(&self) -> bool {
        luminance(self.base) > 0.5
    }

    /// Paper and ink for night mode: always a dark page with light text, in
    /// the theme's own colors. On a dark theme that is the window color with
    /// the theme's text; on a light theme the two swap. The paper is a step
    /// off the darker color so the page still reads as a page.
    pub fn night_colors(&self) -> (u32, u32) {
        let (dark, light) = if self.is_light() {
            (self.text, self.base)
        } else {
            (self.base, self.text)
        };
        (mix(dark, light, 0.03), light)
    }
}

/// Blends `a` toward `b` by `amount` (0 is `a`, 1 is `b`), per channel.
pub fn mix(a: u32, b: u32, amount: f32) -> u32 {
    let t = amount.clamp(0.0, 1.0);
    let channel = |shift: u32| {
        let ca = ((a >> shift) & 0xff) as f32;
        let cb = ((b >> shift) & 0xff) as f32;
        ((ca + (cb - ca) * t).round() as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

/// Relative luminance (0 black to 1 white), as WCAG defines it.
pub fn luminance(rgb: u32) -> f64 {
    let lin = |c: u32| {
        let c = c as f64 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin((rgb >> 16) & 0xff) + 0.7152 * lin((rgb >> 8) & 0xff) + 0.0722 * lin(rgb & 0xff)
}

/// Night mode for a rendered page in BGRA order: white paper becomes `paper`
/// and black ink becomes `ink`, channel by channel. With black paper and
/// white ink this is a plain inversion; with a theme's colors the page sits
/// in the theme instead of glowing as pure black and white.
pub fn tint_night(bgra: &mut [u8], paper: u32, ink: u32) {
    let ends = |shift: u32| (((paper >> shift) & 0xff) as i32, ((ink >> shift) & 0xff) as i32);
    // BGRA: byte 0 is blue, 1 green, 2 red.
    let lut: [[u8; 256]; 3] = [0, 8, 16].map(|shift| {
        let (p, i) = ends(shift);
        let mut table = [0u8; 256];
        for (value, out) in table.iter_mut().enumerate() {
            // Full intensity (paper white) maps to paper, zero (ink) to ink.
            *out = (i + (p - i) * value as i32 / 255) as u8;
        }
        table
    });
    for px in bgra.chunks_exact_mut(4) {
        px[0] = lut[0][px[0] as usize];
        px[1] = lut[1][px[1] as usize];
        px[2] = lut[2][px[2] as usize];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_step_from_background_toward_foreground() {
        let dark = Palette::new(0x000000, 0xffffff, 0xff0000);
        assert_eq!(dark.base, 0x000000);
        assert_eq!(dark.text, 0xffffff);
        assert!(luminance(dark.panel) < luminance(dark.raised));
        assert!(luminance(dark.raised) < luminance(dark.hover));
        assert!(luminance(dark.faint) < luminance(dark.muted));
        assert!(luminance(dark.muted) < luminance(dark.text_soft));
        assert!(!dark.is_light());

        // A light theme steps the other way, toward dark text.
        let light = Palette::new(0xffffff, 0x000000, 0xff0000);
        assert!(luminance(light.panel) < luminance(light.base));
        assert!(luminance(light.border) < luminance(light.panel));
        assert!(light.is_light());
    }

    #[test]
    fn missing_theme_colors_fall_back() {
        let mut colors = HashMap::new();
        colors.insert("background".to_string(), 0x1a1b26);
        let pal = Palette::from_theme(&colors);
        assert_eq!(pal.base, 0x1a1b26);
        assert_eq!(pal.text, DEFAULT_FOREGROUND);
        assert_eq!(pal.error, DEFAULT_ERROR);
        assert_eq!(Palette::from_theme(&HashMap::new()), Palette::default());
    }

    #[test]
    fn night_mode_is_dark_on_light_themes_too() {
        let (paper, ink) = Palette::new(0x101010, 0xf0f0f0, 0).night_colors();
        assert!(luminance(paper) < luminance(ink));
        let (paper, ink) = Palette::new(0xfafafa, 0x202020, 0).night_colors();
        assert!(luminance(paper) < 0.05 && luminance(ink) > 0.9);
    }

    #[test]
    fn mixing_is_per_channel_and_clamped() {
        assert_eq!(mix(0x000000, 0xffffff, 0.5), 0x808080);
        assert_eq!(mix(0x102030, 0x102030, 0.7), 0x102030);
        assert_eq!(mix(0xff0000, 0x0000ff, 2.0), 0x0000ff);
    }

    #[test]
    fn night_mode_maps_paper_and_ink_to_the_theme() {
        // BGRA: a white pixel, a black pixel, and a pure red one.
        let mut px = vec![255, 255, 255, 255, 0, 0, 0, 255, 0, 0, 255, 255];
        tint_night(&mut px, 0x101820, 0xe0d0c0);
        assert_eq!(&px[0..4], &[0x20, 0x18, 0x10, 255], "white paper becomes the paper color");
        assert_eq!(&px[4..8], &[0xc0, 0xd0, 0xe0, 255], "black ink becomes the ink color");
        assert_eq!(px[11], 255, "alpha is untouched");

        // Black paper and white ink is exactly the old inversion.
        let mut inv = vec![200, 100, 0, 255];
        tint_night(&mut inv, 0x000000, 0xffffff);
        assert_eq!(inv, vec![55, 155, 255, 255]);
    }
}
