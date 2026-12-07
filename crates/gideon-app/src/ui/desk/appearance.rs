//! The desktop's light and dark appearance.
//!
//! Every screen — the desktop shell, the Kobo screens laid out in its
//! content area, the sheets, the book reader — is drawn in one set of
//! paper-and-ink terms: white paper, black ink, the profile's accent and its
//! pale washes. Light is exactly that. Dark is the same frame passed through
//! one mapping on its way to the window ([`to_dark`]), so no renderer needs a
//! second palette and nothing drawn in "light" terms can be left behind as a
//! white box:
//!
//! 1. **Lightness flip** ([`flip_rgb`]). Each pixel's HSL lightness is
//!    mirrored while its hue and chroma are kept: white paper becomes black,
//!    black ink white, a pale accent wash a deep tint of the same hue, a
//!    mid-dark accent a lighter one (brighter, for contrast on dark paper).
//!    Per pixel it is `c + 255 - (max + min)`, which is exact in integers
//!    and its own inverse.
//! 2. **Tone range** ([`tone`]). The flipped frame is laid onto
//!    [`DARK_PAPER`]..[`DARK_INK`] — dark grey paper and soft white text,
//!    not pure black and white, which is harsh on an LCD at night.
//!
//! Pictures must not be flipped. Because the flip is its own inverse, a
//! cover or a manga page is drawn pre-flipped ([`protect_rgb`],
//! [`protect_gray`]) when dark is on, and the frame's flip turns it back to
//! its true colours; only the tone range touches it (blacks lift to the
//! paper, whites settle to the ink — a gentle dim that suits a dark room).
//!
//! The Kobo never comes here: its frames are never mapped and its e-ink
//! stays light. Settings → Appearance (System, Light, Dark; `desktop.json`)
//! picks the mode, and System follows macOS (`Window::theme`, `ThemeChanged`).

use gideon_render::RgbPage;

/// Dark paper: the window background in dark mode.
pub const DARK_PAPER: [u8; 3] = [0x1C, 0x1C, 0x1E];
/// Dark-mode ink: what black text becomes.
pub const DARK_INK: [u8; 3] = [0xE8, 0xE8, 0xE8];

/// "system" (follow macOS), "light" or "dark".
pub const APPEARANCE_STEPS: [&str; 3] = ["system", "light", "dark"];

/// The colours a text input field draws with, in the light terms every
/// renderer uses. Draw with these and dark mode follows by itself; never
/// pre-darken a colour, or the frame mapping will turn it light again. The
/// dark result of each is in the comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub struct FieldColors {
    /// White paper (dark: #1C1C1E-ish, the window paper).
    pub background: [u8; 3],
    /// A grey hairline (dark: a mid-dark grey rule).
    pub border: [u8; 3],
    /// The border of the focused field: the profile accent (dark: the
    /// accent, lightened).
    pub focus_border: [u8; 3],
    /// Black (dark: #E8E8E8).
    pub text: [u8; 3],
    /// Muted grey (dark: a muted light grey).
    pub placeholder: [u8; 3],
    /// The accent (dark: the accent, lightened).
    pub caret: [u8; 3],
    /// Selected text's band: the accent wash (dark: a deep accent tint).
    pub selection: [u8; 3],
}

#[allow(dead_code)]
impl FieldColors {
    pub fn for_theme(t: &gideon_render::widgets::Theme) -> Self {
        Self {
            background: [0xFF, 0xFF, 0xFF],
            border: [0xCC, 0xCC, 0xCC],
            focus_border: t.accent,
            text: [0x00, 0x00, 0x00],
            placeholder: [0x88, 0x88, 0x88],
            caret: t.accent,
            selection: t.accent_wash(),
        }
    }
}

/// Mirror one pixel's lightness, keeping hue and chroma. Its own inverse.
#[inline]
fn flip(p: &mut [u8]) {
    let max = p[0].max(p[1]).max(p[2]) as i32;
    let min = p[0].min(p[1]).min(p[2]) as i32;
    let shift = 255 - (max + min);
    for c in p.iter_mut() {
        // In 255-max ..= 255-min, so always a valid byte.
        *c = (*c as i32 + shift) as u8;
    }
}

/// [`flip`] every pixel of packed RGB.
pub fn flip_rgb(pixels: &mut [u8]) {
    for p in pixels.as_chunks_mut::<3>().0 {
        flip(p);
    }
}

/// Pre-flip a picture drawn into a frame that will be mapped dark, so the
/// mapping restores it. A no-op when `dark` is false.
pub fn protect_rgb(pixels: &mut [u8], dark: bool) {
    if dark {
        flip_rgb(pixels);
    }
}

/// [`protect_rgb`] for grayscale pixels (a grey's flip is `255 - v`).
pub fn protect_gray(pixels: &mut [u8], dark: bool) {
    if dark {
        for v in pixels.iter_mut() {
            *v = 255 - *v;
        }
    }
}

/// Channel `c` of a value laid onto the dark tone range.
#[inline]
pub fn tone(v: u8, c: usize) -> u8 {
    let (lo, hi) = (DARK_PAPER[c] as u32, DARK_INK[c] as u32);
    (lo + (v as u32 * (hi - lo) + 127) / 255) as u8
}

/// What a colour drawn in light terms looks like in dark mode.
#[allow(dead_code)]
pub fn dark_color(mut rgb: [u8; 3]) -> [u8; 3] {
    flip(&mut rgb);
    [tone(rgb[0], 0), tone(rgb[1], 1), tone(rgb[2], 2)]
}

/// Map a finished light frame to dark, in place.
pub fn to_dark(page: &mut RgbPage) {
    let lut: [[u8; 256]; 3] = std::array::from_fn(|c| std::array::from_fn(|v| tone(v as u8, c)));
    for p in page.pixels.as_chunks_mut::<3>().0 {
        flip(p);
        p[0] = lut[0][p[0] as usize];
        p[1] = lut[1][p[1] as usize];
        p[2] = lut[2][p[2] as usize];
    }
}

/// The next value of the Appearance setting.
pub fn next_appearance(current: &str) -> &'static str {
    let at = APPEARANCE_STEPS
        .iter()
        .position(|s| *s == current)
        .map_or(0, |i| (i + 1) % APPEARANCE_STEPS.len());
    APPEARANCE_STEPS[at]
}

/// Whether `setting` comes out dark when macOS is `system_dark`.
pub fn is_dark(setting: &str, system_dark: bool) -> bool {
    match setting {
        "dark" => true,
        "light" => false,
        _ => system_dark,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gideon_render::widgets::Theme;

    /// WCAG relative luminance.
    fn luminance(c: [u8; 3]) -> f64 {
        let lin = |v: u8| {
            let s = v as f64 / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
    }

    fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn the_flip_is_its_own_inverse_for_every_colour() {
        // Sampled densely: every value of every channel, against a spread
        // of the other two. Pictures rely on this being exact.
        for r in 0..=255u8 {
            for g in (0..=255u8).step_by(17) {
                for b in (0..=255u8).step_by(15) {
                    let mut p = [r, g, b];
                    flip(&mut p);
                    flip(&mut p);
                    assert_eq!(p, [r, g, b]);
                }
            }
        }
    }

    #[test]
    fn paper_ink_and_hue_land_where_dark_mode_wants_them() {
        assert_eq!(dark_color([0xFF; 3]), DARK_PAPER);
        assert_eq!(dark_color([0x00; 3]), DARK_INK);
        // The accent keeps its hue (rust stays red-led) and gets lighter.
        let rust = Theme::INK_RUST.accent;
        let d = dark_color(rust);
        assert!(d[0] > d[1] && d[1] > d[2], "{d:?} kept the hue order");
        assert!(luminance(d) > luminance(rust));
    }

    #[test]
    fn dark_text_and_the_default_accent_meet_wcag_aa() {
        assert!(contrast(DARK_INK, DARK_PAPER) >= 7.0);
        // Muted secondary text (the desk's MUTED grey) and the accent.
        assert!(contrast(dark_color([0x44; 3]), DARK_PAPER) >= 4.5);
        assert!(contrast(dark_color(Theme::INK_RUST.accent), DARK_PAPER) >= 4.5);
        // Ink on an accent wash (a selected row) and on a chip tint.
        let t = Theme::INK_RUST;
        assert!(contrast(DARK_INK, dark_color(t.accent_wash())) >= 4.5);
        assert!(contrast(DARK_INK, dark_color(t.status_tint)) >= 4.5);
    }

    #[test]
    fn a_protected_picture_survives_the_dark_mapping() {
        let mut page = RgbPage::new_white(2, 1);
        page.pixels = vec![0xC0, 0x30, 0x20, 0x10, 0x80, 0xF0];
        let original = page.pixels.clone();
        protect_rgb(&mut page.pixels, true);
        to_dark(&mut page);
        for (i, (&got, &want)) in page.pixels.iter().zip(&original).enumerate() {
            assert_eq!(got, tone(want, i % 3), "channel {i}: hue not inverted");
        }
    }

    #[test]
    fn appearance_cycles_and_resolves() {
        assert_eq!(next_appearance("system"), "light");
        assert_eq!(next_appearance("light"), "dark");
        assert_eq!(next_appearance("dark"), "system");
        assert_eq!(next_appearance("bogus"), "system");
        assert!(is_dark("system", true));
        assert!(!is_dark("system", false));
        assert!(is_dark("dark", false));
        assert!(!is_dark("light", true));
    }
}
