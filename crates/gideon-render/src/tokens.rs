//! The design tokens the app's surfaces share, and the web's copy of them.
//!
//! The Kobo screens, the desktop shell and the web dashboard
//! (gideon-sync.vercel.app) all draw with one palette: a profile's
//! [`Theme`], the desktop shell's greys, and the heatmap ramp. Dark mode on
//! the desktop is not a second palette but every light colour passed
//! through one mapping, [`dark_color`]. This module holds that mapping and
//! the shell greys, so the desktop and the web both call the same code, and
//! [`css`] writes the web's `web/tokens.css` from them.
//!
//! `web/tokens.css` is committed (the site has no build step). The test
//! `web_tokens_css_is_up_to_date` regenerates it and fails when the
//! committed copy differs; refresh it with
//! `UPDATE_TOKENS=1 cargo test -p gideon-render tokens`.

use crate::heatmap::Palette;
use crate::widgets::Theme;

/// White: paper.
pub const WHITE: [u8; 3] = [0xFF, 0xFF, 0xFF];
/// Black: ink, and the structural frame (toolbar, sidebar, button borders).
pub const BLACK: [u8; 3] = [0x00, 0x00, 0x00];
/// Hairlines, field borders, the progress track.
pub const RULE: [u8; 3] = [0xCC, 0xCC, 0xCC];
/// The rule between list rows.
pub const ROW_RULE: [u8; 3] = [0xE3, 0xE3, 0xE3];
/// Secondary text.
pub const MUTED: [u8; 3] = [0x44, 0x44, 0x44];
/// Sidebar group labels and field labels.
pub const GROUP: [u8; 3] = [0x55, 0x55, 0x55];
/// A text field's placeholder.
pub const PLACEHOLDER: [u8; 3] = [0x88, 0x88, 0x88];
/// The slider's track (the reader's position bar).
pub const TRACK: [u8; 3] = [0xD8, 0xD8, 0xD8];
/// A cover with no art yet. A picture: never remapped.
pub const COVER_BLANK: [u8; 3] = [0x77, 0x77, 0x77];
/// Destructive actions and failures (the web's Remove, a failed send).
pub const DANGER: [u8; 3] = [0x9B, 0x3B, 0x2A];

/// Dark paper: the window background in dark mode.
pub const DARK_PAPER: [u8; 3] = [0x1C, 0x1C, 0x1E];
/// Dark-mode ink: what black text becomes.
pub const DARK_INK: [u8; 3] = [0xE8, 0xE8, 0xE8];

/// Mirror one pixel's lightness, keeping hue and chroma: `c + 255 - (max +
/// min)` per channel, exact in integers and its own inverse.
#[inline]
pub fn flip(p: &mut [u8]) {
    let max = p[0].max(p[1]).max(p[2]) as i32;
    let min = p[0].min(p[1]).min(p[2]) as i32;
    let shift = 255 - (max + min);
    for c in p.iter_mut() {
        // In 255-max ..= 255-min, so always a valid byte.
        *c = (*c as i32 + shift) as u8;
    }
}

/// Channel `c` of a value laid onto the dark tone range
/// ([`DARK_PAPER`]..[`DARK_INK`]).
#[inline]
pub fn tone(v: u8, c: usize) -> u8 {
    let (lo, hi) = (DARK_PAPER[c] as u32, DARK_INK[c] as u32);
    (lo + (v as u32 * (hi - lo) + 127) / 255) as u8
}

/// What a colour drawn in light terms looks like in dark mode: the
/// lightness flip, then the dark tone range.
pub fn dark_color(mut rgb: [u8; 3]) -> [u8; 3] {
    flip(&mut rgb);
    [tone(rgb[0], 0), tone(rgb[1], 1), tone(rgb[2], 2)]
}

/// `c` mixed toward white, keeping `keep_pct` percent of its distance from
/// white (the same arithmetic as [`Theme::accent_wash`], which keeps 15).
fn toward_white(c: [u8; 3], keep_pct: u32) -> [u8; 3] {
    c.map(|v| (0xFF - (0xFF - v as u32) * keep_pct / 100) as u8)
}

/// `c` darkened to `keep_pct` percent (a pressed accent button).
fn darker(c: [u8; 3], keep_pct: u32) -> [u8; 3] {
    c.map(|v| ((v as u32 * keep_pct + 50) / 100) as u8)
}

/// One colour role: its CSS name, its light value, whether dark mode maps
/// it (pictures do not), and what it is for.
struct Role {
    name: &'static str,
    light: [u8; 3],
    mapped: bool,
    note: &'static str,
}

fn roles(t: &Theme, heat: &Palette) -> Vec<Role> {
    let r = |name, light, note| Role {
        name,
        light,
        mapped: true,
        note,
    };
    let picture = |name, light, note| Role {
        name,
        light,
        mapped: false,
        note,
    };
    let mut v = vec![
        r("paper", WHITE, "window and page background"),
        r("ink", t.ink, "all text, every size"),
        r("muted", MUTED, "secondary text"),
        r("group", GROUP, "sidebar group labels, field labels"),
        r("placeholder", PLACEHOLDER, "a field's placeholder"),
        r(
            "frame",
            BLACK,
            "structure: toolbar, sidebar, sheet top, button borders",
        ),
        r("rule", RULE, "hairlines, field border, progress track"),
        r("row-rule", ROW_RULE, "between list rows"),
        r("track", TRACK, "slider track"),
        r("accent", t.accent, "the profile's lead colour"),
        r("accent-ink", WHITE, "text on an accent fill"),
        r(
            "accent-press",
            darker(t.accent, 85),
            "hovered / pressed accent button",
        ),
        r(
            "wash",
            t.accent_wash(),
            "Theme::accent_wash(): headers, selected rows",
        ),
        r("hover", toward_white(t.accent, 7), "row hover"),
        r("star", t.star, "score marker"),
        r("status", t.status, "reading status, saturated"),
        r("status-tint", t.status_tint, "reading-status chip"),
        r("genre", t.genre, "genre, saturated"),
        r("genre-tint", t.genre_tint, "genre chip"),
        r("danger", DANGER, "destructive actions, failures"),
    ];
    for (i, step) in heat.steps.iter().enumerate() {
        v.push(Role {
            name: ["heat-0", "heat-1", "heat-2", "heat-3", "heat-4"][i],
            light: *step,
            mapped: true,
            note: "heatmap level",
        });
    }
    v.push(picture(
        "cover-ph",
        COVER_BLANK,
        "a cover with no art (a picture)",
    ));
    v.push(picture("cover-ph-ink", WHITE, "its initial (a picture)"));
    v.push(picture(
        "page",
        WHITE,
        "the reader's page ground (a picture)",
    ));
    v
}

fn hex(c: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

/// The web's colour tokens as CSS custom properties: the light values on
/// `:root`, and the dark values (each light value through [`dark_color`])
/// under `prefers-color-scheme: dark` unless the page pins light, and under
/// `[data-theme="dark"]`. Profile: Ink & Rust.
pub fn css() -> String {
    let t = Theme::INK_RUST;
    let all = roles(&t, &Palette::INK_RUST);
    let width = all.iter().map(|r| r.name.len()).max().unwrap_or(0);
    let mut out = String::from(
        "/* gideon web colour tokens. GENERATED by gideon_render::tokens::css():\n   \
         do not edit by hand. Refresh with\n     \
         UPDATE_TOKENS=1 cargo test -p gideon-render tokens\n\n   \
         Light = Theme::INK_RUST, the desktop shell's greys and the heatmap ramp.\n   \
         Dark  = each light value through tokens::dark_color() (the desktop's dark\n   \
         mapping: lightness flip keeping hue, laid onto #1C1C1E..#E8E8E8), so web\n   \
         and app agree. Pictures (covers, pages) are never remapped.\n\n   \
         This is the ONLY file in web/ allowed to hold raw colours\n   \
         (web/tests/shell.spec.js fails on one in styles.css). */\n",
    );
    out.push_str(":root {\n  color-scheme: light;\n");
    for r in &all {
        out.push_str(&format!(
            "  --{}: {};{} /* {} */\n",
            r.name,
            hex(r.light),
            " ".repeat(width - r.name.len()),
            r.note
        ));
    }
    out.push_str("  --scrim: rgba(0, 0, 0, .18);\n  --shadow: rgba(0, 0, 0, .18);\n}\n");

    let dark_block = |indent: &str| {
        let mut s = format!("{indent}color-scheme: dark;\n");
        for r in all.iter().filter(|r| r.mapped) {
            s.push_str(&format!(
                "{indent}--{}: {};\n",
                r.name,
                hex(dark_color(r.light))
            ));
        }
        s.push_str(&format!(
            "{indent}--scrim: rgba(0, 0, 0, .45);\n{indent}--shadow: rgba(0, 0, 0, .5);\n"
        ));
        s
    };
    out.push_str(
        "\n@media (prefers-color-scheme: dark) {\n  :root:not([data-theme=\"light\"]) {\n",
    );
    out.push_str(&dark_block("    "));
    out.push_str("  }\n}\n\n:root[data-theme=\"dark\"] {\n");
    out.push_str(&dark_block("  "));
    out.push_str("}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_tokens_css_is_up_to_date() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/tokens.css");
        let want = css();
        if std::env::var_os("UPDATE_TOKENS").is_some() {
            std::fs::write(&path, &want).expect("write web/tokens.css");
            return;
        }
        let have = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            have == want,
            "web/tokens.css is out of date with gideon_render::tokens; \
             run `UPDATE_TOKENS=1 cargo test -p gideon-render tokens` and commit it"
        );
    }

    #[test]
    fn dark_paper_and_ink_come_from_the_mapping() {
        assert_eq!(dark_color(WHITE), DARK_PAPER);
        assert_eq!(dark_color(BLACK), DARK_INK);
        let s = css();
        assert!(s.contains("--paper: #FFFFFF;"));
        assert!(s.contains("--paper: #1C1C1E;"));
        assert!(s.contains("--ink: #E8E8E8;"));
        // The wash is the theme's, not a copy of it.
        assert!(s.contains(&format!("--wash: {};", hex(Theme::INK_RUST.accent_wash()))));
    }

    #[test]
    fn pictures_are_not_remapped() {
        let s = css();
        let dark = &s[s.find("@media").unwrap()..];
        assert!(!dark.contains("--cover-ph"));
        assert!(!dark.contains("--page"));
    }
}
