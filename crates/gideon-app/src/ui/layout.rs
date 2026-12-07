//! Screen geometry and tap-zone math for the browse UI.
//!
//! Sized for a 1072x1448 Kobo panel (~64px rows with 28px text) but computed
//! from the actual display dimensions so smaller test displays work too.

/// Where a tap landed, in UI terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TapTarget {
    /// The title bar at the top.
    Title,
    /// Content row `n` of the current page (0-based, top to bottom). May be
    /// past the end of the actual row list; callers must bounds-check.
    Row(usize),
    /// Bottom bar: \[Back\].
    Back,
    /// Bottom bar: \[« First\] — jump to the first page.
    First,
    /// Bottom bar: \[Prev\].
    Prev,
    /// Bottom bar: \[Next\].
    Next,
    /// Bottom bar: \[Last »\] — jump to the last page.
    Last,
    /// An inert region (e.g. the empty nav bar of a single-page list).
    None,
}

/// Reader tap zones: thirds of the screen width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReaderZone {
    PrevPage,
    Back,
    NextPage,
}

/// A key on the on-screen search keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Backspace,
    Space,
    /// Toggle upper/lower case for letter keys — needed for case-sensitive
    /// input like passwords.
    Shift,
    /// Run the search with the current query.
    Search,
}

/// Character rows of the keyboard, top to bottom. The bottom row
/// (backspace / space / search) is built separately in [`keyboard_keys`].
/// Manga titles lean on punctuation ("Re:Zero", "Dr. Stone", "Frieren -"),
/// so the letter rows carry the common marks.
pub const KEYBOARD_ROWS: [&str; 4] = ["1234567890", "qwertyuiop", "asdfghjkl',", "zxcvbnm-:./"];

/// The character a key types with Shift held, US-layout style: letters
/// upper-case, and every other key its printed symbol — `1` → `!`, `/` → `?`,
/// and so on. Without this, Shift only changed letters and the symbol half of
/// the keyboard was simply untypeable, which locks you out of any password
/// with a `!` in it.
pub fn shifted_char(c: char) -> char {
    match c {
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '\'' => '"',
        ',' => '<',
        '-' => '_',
        ':' => ';',
        '.' => '>',
        '/' => '?',
        // The bottom-row email key doubles as `+` (address tags, and one more
        // password symbol) — nothing on a keyboard shifts to `@` here, since
        // the `2` key already covers it.
        '@' => '+',
        c => c.to_ascii_uppercase(),
    }
}

/// A key and its screen rectangle: `(key, x, y, w, h)`.
pub type KeyRect = (Key, u32, u32, u32, u32);

#[derive(Debug, Clone, Copy)]
pub struct UiLayout {
    pub width: u32,
    pub height: u32,
    /// Title bar height (top).
    pub title_h: u32,
    /// Navigation bar height (bottom).
    pub nav_h: u32,
    /// Height of one content row.
    pub row_h: u32,
    /// Font size for row text.
    pub text_px: f32,
    /// Horizontal padding for text.
    pub pad: u32,
    /// Laid out for the desktop window's content area, where the toolbar
    /// (and ⌘[ / Esc) is Back: no bottom bar is drawn, and its place takes
    /// no taps (see [`UiLayout::desk`]).
    pub desk: bool,
}

impl UiLayout {
    pub fn new(width: u32, height: u32) -> Self {
        // 1448px tall → 88px rows (~7.5 mm at 300 dpi — finger-sized; 64px
        // rows proved too small on the device); scale proportionally,
        // clamped to stay usable on small test displays.
        let row_h = (height * 88 / 1448).clamp(32, 132);
        let text_px = (row_h as f32 * 28.0 / 64.0).clamp(11.0, 48.0);
        Self {
            width,
            height,
            title_h: row_h,
            nav_h: row_h,
            row_h,
            text_px,
            pad: (width / 64).max(4),
            desk: false,
        }
    }

    /// The layout for a Kobo screen drawn in the desktop window's content
    /// area, `scale` pixels to the point: rows, text and padding at Mac
    /// sizes (a 32-point row of 14-point text, not a finger-sized 88-pixel
    /// one), a slim strip at the top for the screen's own controls (its
    /// title is the toolbar's, and its "‹ 2/3 ›" pages), and no bottom bar
    /// of the Kobo's (Back is the toolbar's).
    pub fn desk(width: u32, height: u32, scale: f32) -> Self {
        let px = |pt: f32| ((pt * scale).round() as u32).max(1);
        Self {
            width,
            height,
            title_h: px(30.0).min(height),
            // Kept for the screens that draw a footer of their own (book
            // search results, saved words: Prev · page · Next); the shared
            // chrome draws nothing there.
            nav_h: px(32.0),
            row_h: px(32.0),
            text_px: 14.0 * scale,
            pad: px(20.0),
            desk: true,
        }
    }

    /// First content pixel row.
    pub fn content_top(&self) -> u32 {
        self.title_h
    }

    /// Height of the content area between the bars.
    pub fn content_height(&self) -> u32 {
        self.height.saturating_sub(self.title_h + self.nav_h)
    }

    /// First pixel row of the bottom navigation bar.
    pub fn nav_top(&self) -> u32 {
        self.height - self.nav_h
    }

    /// How many list rows fit on one page.
    pub fn rows_per_page(&self) -> usize {
        ((self.content_height() / self.row_h).max(1)) as usize
    }

    /// Y position of content row `i` on the current page.
    pub fn row_top(&self, i: usize) -> u32 {
        self.content_top() + i as u32 * self.row_h
    }

    /// The bottom navigation bar's buttons, left to right, as
    /// `(target, x, width)` — one source of truth for both drawing and
    /// hit-testing.
    ///
    /// A single-page list shows only `[< Back]` in the left third (the rest
    /// of the bar is inert). A multi-page list (`paged`) splits the bar into
    /// five equal zones — `[< Back][« First][‹ Prev][Next ›][Last »]` — so a
    /// 600-chapter manga is one tap from either end instead of dozens.
    pub fn nav_buttons(&self, paged: bool) -> Vec<(TapTarget, u32, u32)> {
        if !paged {
            return vec![(TapTarget::Back, 0, (self.width / 3).max(1))];
        }
        let zones = [
            TapTarget::Back,
            TapTarget::First,
            TapTarget::Prev,
            TapTarget::Next,
            TapTarget::Last,
        ];
        let n = zones.len() as u32;
        let unit = (self.width / n).max(1);
        zones
            .iter()
            .enumerate()
            .map(|(i, &t)| {
                let x = i as u32 * unit;
                // The last zone soaks up the rounding remainder.
                let w = if i as u32 == n - 1 {
                    self.width.saturating_sub(x)
                } else {
                    unit
                };
                (t, x, w)
            })
            .collect()
    }

    /// Resolve a tap into a [`TapTarget`]. `paged` says whether the current
    /// list spans more than one page, which decides the nav-bar layout (see
    /// [`Self::nav_buttons`]).
    pub fn tap_target(&self, x: u32, y: u32, paged: bool) -> TapTarget {
        if y >= self.nav_top() {
            for (target, bx, bw) in self.nav_buttons(paged) {
                if x >= bx && x < bx + bw {
                    // The desktop draws no bottom bar: nothing there to hit.
                    if self.desk {
                        return TapTarget::None;
                    }
                    return target;
                }
            }
            TapTarget::None
        } else if y >= self.content_top() {
            TapTarget::Row(((y - self.content_top()) / self.row_h) as usize)
        } else {
            TapTarget::Title
        }
    }

    /// Resolve a *rotated* reader tap: the panel coordinates are first
    /// mapped into reading orientation (see [`map_reader_tap`]), then the
    /// zone is computed against the reading-orientation width — so
    /// next/prev/back follow the direction the user is reading in, not the
    /// panel.
    pub fn reader_zone_rotated(&self, x: u32, y: u32, rotation: u32) -> ReaderZone {
        let (rx, _ry) = map_reader_tap(x, y, self.width, self.height, rotation);
        let reading_width = if rotation % 180 == 90 {
            self.height
        } else {
            self.width
        };
        reader_zone_in_width(reading_width, rx)
    }

    /// Number of pages needed to show `n` rows.
    pub fn page_count(&self, n: usize) -> usize {
        n.div_ceil(self.rows_per_page()).max(1)
    }

    /// Height of one keyboard key: taller than a list row so the targets
    /// are finger-sized on e-ink.
    pub fn key_h(&self) -> u32 {
        self.row_h * 3 / 2
    }

    /// First pixel row of the on-screen keyboard. The keyboard sits at the
    /// bottom of the content area, directly above the navigation bar.
    pub fn keyboard_top(&self) -> u32 {
        let kb_h = self.key_h() * (KEYBOARD_ROWS.len() as u32 + 1);
        self.nav_top().saturating_sub(kb_h).max(self.content_top())
    }

    /// Every keyboard key with its screen rectangle, for both rendering
    /// and hit-testing (one source of truth).
    pub fn keyboard_keys(&self) -> Vec<KeyRect> {
        let key_h = self.key_h();
        let mut keys = Vec::new();
        for (i, row) in KEYBOARD_ROWS.iter().enumerate() {
            let y = self.keyboard_top() + i as u32 * key_h;
            let n = row.chars().count() as u32;
            let w = (self.width / n).max(1);
            // Center the row when keys don't fill the full width.
            let x0 = (self.width - w * n) / 2;
            for (j, c) in row.chars().enumerate() {
                keys.push((Key::Char(c), x0 + j as u32 * w, y, w, key_h));
            }
        }
        // Bottom row in tenths: [shift 2][backspace 2][@ 1][space 3][search 2].
        // Shift (case) and @ (email) live here so email + password fields are
        // actually typeable on the device.
        let y = self.keyboard_top() + KEYBOARD_ROWS.len() as u32 * key_h;
        let unit = (self.width / 10).max(1);
        keys.push((Key::Shift, 0, y, 2 * unit, key_h));
        keys.push((Key::Backspace, 2 * unit, y, 2 * unit, key_h));
        keys.push((Key::Char('@'), 4 * unit, y, unit, key_h));
        keys.push((Key::Space, 5 * unit, y, 3 * unit, key_h));
        keys.push((Key::Search, 8 * unit, y, self.width - 8 * unit, key_h));
        keys
    }

    /// The key under a tap, if any.
    pub fn key_at(&self, x: u32, y: u32) -> Option<Key> {
        self.keyboard_keys()
            .into_iter()
            .find(|&(_, kx, ky, kw, kh)| x >= kx && x < kx + kw && y >= ky && y < ky + kh)
            .map(|(key, ..)| key)
    }
}

/// Reader zone for a tap at `x` within a screen of `width` (thirds: left =
/// previous, center = back, right = next).
pub fn reader_zone_in_width(width: u32, x: u32) -> ReaderZone {
    let third = (width / 3).max(1);
    if x < third {
        ReaderZone::PrevPage
    } else if x < 2 * third {
        ReaderZone::Back
    } else {
        ReaderZone::NextPage
    }
}

/// Whether a physical page-turn button press should *advance* the reading
/// (turn to the next page) given the current reading `rotation`.
///
/// The buttons sit on one bezel edge. Held upright (0°) or in either
/// landscape (90°/270°) the forward button advances and the back button
/// goes back — the same hand still reaches the same physical key. At 180°
/// the device is upside down, so the two buttons have physically swapped
/// places: forward now goes back and vice versa. `forward` is the
/// page-forward button (`KEY_PAGE_FWD`); the return value is "advance".
pub fn page_button_advances(forward: bool, rotation: u32) -> bool {
    if rotation % 360 == 180 {
        !forward
    } else {
        forward
    }
}

/// Map a tap at panel coordinates `(x, y)` into reading-orientation
/// coordinates for a reader rotated clockwise by `rotation` degrees.
///
/// The displayed image is `rotate_page(reading_image, rotation)`, so this
/// applies the inverse rotation. For 90/270 the reading-orientation screen
/// is `panel_h x panel_w`.
pub fn map_reader_tap(x: u32, y: u32, panel_w: u32, panel_h: u32, rotation: u32) -> (u32, u32) {
    match rotation % 360 {
        90 => (y, panel_w.saturating_sub(1).saturating_sub(x)),
        180 => (
            panel_w.saturating_sub(1).saturating_sub(x),
            panel_h.saturating_sub(1).saturating_sub(y),
        ),
        270 => (panel_h.saturating_sub(1).saturating_sub(y), x),
        _ => (x, y),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kobo_sized_layout_has_finger_sized_rows() {
        let l = UiLayout::new(1072, 1448);
        assert_eq!(l.row_h, 88);
        assert_eq!(l.title_h, 88);
        assert_eq!(l.nav_h, 88);
        assert!((l.text_px - 38.5).abs() < 0.01);
        assert_eq!(l.content_top(), 88);
        assert_eq!(l.nav_top(), 1448 - 88);
        assert_eq!(l.rows_per_page(), ((1448 - 176) / 88) as usize);
    }

    #[test]
    fn tap_zones_resolve_exactly() {
        let l = UiLayout::new(1072, 1448);
        // Title bar.
        assert_eq!(l.tap_target(500, 0, true), TapTarget::Title);
        assert_eq!(l.tap_target(500, 87, true), TapTarget::Title);
        // First row starts at 88.
        assert_eq!(l.tap_target(500, 88, true), TapTarget::Row(0));
        assert_eq!(l.tap_target(500, 175, true), TapTarget::Row(0));
        assert_eq!(l.tap_target(500, 176, true), TapTarget::Row(1));
        // Last pixel above the nav bar is still a row.
        assert!(matches!(
            l.tap_target(500, nav_y(&l) - 1, true),
            TapTarget::Row(_)
        ));
    }

    fn nav_y(l: &UiLayout) -> u32 {
        l.nav_top()
    }

    #[test]
    fn single_page_nav_is_back_then_inert() {
        let l = UiLayout::new(1072, 1448);
        let y = l.nav_top();
        // Only the left third is Back; the rest of the bar does nothing.
        assert_eq!(l.tap_target(0, y, false), TapTarget::Back);
        assert_eq!(l.tap_target(356, y, false), TapTarget::Back);
        assert_eq!(l.tap_target(357, y, false), TapTarget::None);
        assert_eq!(l.tap_target(1071, y, false), TapTarget::None);
    }

    #[test]
    fn multi_page_nav_has_five_zones() {
        let l = UiLayout::new(1072, 1448);
        let y = l.nav_top();
        // width 1072 → five 214px zones (the last takes the remainder).
        assert_eq!(l.tap_target(0, y, true), TapTarget::Back);
        assert_eq!(l.tap_target(213, y, true), TapTarget::Back);
        assert_eq!(l.tap_target(214, y, true), TapTarget::First);
        assert_eq!(l.tap_target(428, y, true), TapTarget::Prev);
        assert_eq!(l.tap_target(642, y, true), TapTarget::Next);
        assert_eq!(l.tap_target(856, y, true), TapTarget::Last);
        assert_eq!(l.tap_target(1071, 1447, true), TapTarget::Last);
    }

    #[test]
    fn nav_buttons_tile_the_bar_without_gaps() {
        let l = UiLayout::new(1072, 1448);
        let buttons = l.nav_buttons(true);
        assert_eq!(buttons.len(), 5);
        assert_eq!(buttons[0].1, 0);
        // Contiguous: each button starts where the previous ends.
        for pair in buttons.windows(2) {
            assert_eq!(pair[0].1 + pair[0].2, pair[1].1);
        }
        let last = buttons.last().unwrap();
        assert_eq!(last.1 + last.2, l.width);
    }

    #[test]
    fn reader_zones_are_thirds() {
        assert_eq!(reader_zone_in_width(900, 0), ReaderZone::PrevPage);
        assert_eq!(reader_zone_in_width(900, 299), ReaderZone::PrevPage);
        assert_eq!(reader_zone_in_width(900, 300), ReaderZone::Back);
        assert_eq!(reader_zone_in_width(900, 599), ReaderZone::Back);
        assert_eq!(reader_zone_in_width(900, 600), ReaderZone::NextPage);
        assert_eq!(reader_zone_in_width(900, 899), ReaderZone::NextPage);
    }

    #[test]
    fn map_reader_tap_identity_at_rotation_0() {
        assert_eq!(map_reader_tap(5, 7, 100, 200, 0), (5, 7));
        assert_eq!(map_reader_tap(99, 199, 100, 200, 0), (99, 199));
    }

    #[test]
    fn map_reader_tap_rotation_90() {
        // Display = rotate_cw(reading, 90): reading screen is 200x100.
        // Panel top-left came from the reading bottom-left corner area.
        assert_eq!(map_reader_tap(0, 0, 100, 200, 90), (0, 99));
        assert_eq!(map_reader_tap(99, 0, 100, 200, 90), (0, 0));
        assert_eq!(map_reader_tap(99, 199, 100, 200, 90), (199, 0));
        assert_eq!(map_reader_tap(0, 199, 100, 200, 90), (199, 99));
    }

    #[test]
    fn map_reader_tap_rotation_180() {
        assert_eq!(map_reader_tap(0, 0, 100, 200, 180), (99, 199));
        assert_eq!(map_reader_tap(99, 199, 100, 200, 180), (0, 0));
        assert_eq!(map_reader_tap(5, 7, 100, 200, 180), (94, 192));
    }

    #[test]
    fn map_reader_tap_rotation_270() {
        // Display = rotate_cw(reading, 270): reading screen is 200x100.
        assert_eq!(map_reader_tap(0, 0, 100, 200, 270), (199, 0));
        assert_eq!(map_reader_tap(99, 0, 100, 200, 270), (199, 99));
        assert_eq!(map_reader_tap(0, 199, 100, 200, 270), (0, 0));
        assert_eq!(map_reader_tap(99, 199, 100, 200, 270), (0, 99));
    }

    #[test]
    fn map_reader_tap_round_trips_through_the_pixel_rotation() {
        // For every rotation, a tap on a panel pixel must map to the
        // reading-orientation pixel that rotate_page moved there.
        use gideon_render::{rotate_page, GrayPage};
        for rotation in [0u32, 90, 180, 270] {
            let (rw, rh) = if rotation % 180 == 90 { (5, 4) } else { (4, 5) };
            // Reading-orientation page with unique pixel values.
            let reading = GrayPage {
                width: rw,
                height: rh,
                pixels: (0..(rw * rh) as usize).map(|i| i as u8).collect(),
            };
            let panel = rotate_page(&reading, rotation);
            for py in 0..panel.height {
                for px in 0..panel.width {
                    let (x, y) = map_reader_tap(px, py, panel.width, panel.height, rotation);
                    assert_eq!(
                        reading.pixel(x, y),
                        panel.pixel(px, py),
                        "rotation {rotation}, panel ({px},{py}) -> reading ({x},{y})"
                    );
                }
            }
        }
    }

    #[test]
    fn rotated_reader_zones_follow_reading_orientation() {
        let l = UiLayout::new(900, 1200);

        // Rotation 0: thirds of the panel width.
        assert_eq!(l.reader_zone_rotated(0, 600, 0), ReaderZone::PrevPage);
        assert_eq!(l.reader_zone_rotated(450, 600, 0), ReaderZone::Back);
        assert_eq!(l.reader_zone_rotated(899, 600, 0), ReaderZone::NextPage);

        // Rotation 90 (clockwise): reading width is the panel height
        // (1200); reading-x = panel-y, so "next" is the bottom of the panel.
        assert_eq!(l.reader_zone_rotated(450, 0, 90), ReaderZone::PrevPage);
        assert_eq!(l.reader_zone_rotated(450, 600, 90), ReaderZone::Back);
        assert_eq!(l.reader_zone_rotated(450, 1199, 90), ReaderZone::NextPage);

        // Rotation 180: reading is upside down — "next" is the panel left.
        assert_eq!(l.reader_zone_rotated(899, 600, 180), ReaderZone::PrevPage);
        assert_eq!(l.reader_zone_rotated(450, 600, 180), ReaderZone::Back);
        assert_eq!(l.reader_zone_rotated(0, 600, 180), ReaderZone::NextPage);

        // Rotation 270: "next" is the top of the panel.
        assert_eq!(l.reader_zone_rotated(450, 1199, 270), ReaderZone::PrevPage);
        assert_eq!(l.reader_zone_rotated(450, 600, 270), ReaderZone::Back);
        assert_eq!(l.reader_zone_rotated(450, 0, 270), ReaderZone::NextPage);
    }

    #[test]
    fn page_buttons_swap_only_when_upside_down() {
        // Upright and both landscapes: forward advances, back goes back.
        for rot in [0u32, 90, 270] {
            assert!(page_button_advances(true, rot), "forward advances at {rot}");
            assert!(!page_button_advances(false, rot), "back goes back at {rot}");
        }
        // Upside down: the buttons have physically swapped places.
        assert!(!page_button_advances(true, 180), "forward goes back at 180");
        assert!(page_button_advances(false, 180), "back advances at 180");
    }

    #[test]
    fn page_count_rounds_up() {
        let l = UiLayout::new(1072, 1448);
        let per = l.rows_per_page();
        assert_eq!(l.page_count(0), 1);
        assert_eq!(l.page_count(per), 1);
        assert_eq!(l.page_count(per + 1), 2);
    }

    #[test]
    fn small_display_stays_usable() {
        let l = UiLayout::new(300, 400);
        assert!(l.row_h >= 24);
        assert!(l.rows_per_page() >= 1);
        assert!(l.content_height() > 0);
    }

    #[test]
    fn keyboard_keys_cover_all_characters_once() {
        let l = UiLayout::new(1072, 1448);
        let keys = l.keyboard_keys();
        let chars: Vec<char> = keys
            .iter()
            .filter_map(|(k, ..)| match k {
                Key::Char(c) => Some(*c),
                _ => None,
            })
            .collect();
        // The letter rows, plus the '@' key in the bottom row (for email).
        let expected: Vec<char> = KEYBOARD_ROWS
            .iter()
            .flat_map(|r| r.chars())
            .chain(['@'])
            .collect();
        assert_eq!(chars, expected);
        assert_eq!(
            keys.len(),
            expected.len() + 4,
            "shift, backspace, space, search (@ is a Char)"
        );
    }

    #[test]
    fn shift_reaches_the_common_password_symbols() {
        // Every key's shifted twin, plus the '@' key: what a password can
        // actually contain on the device. A gap here locks someone out of
        // their own account (this started with a '!').
        let typeable: Vec<char> = KEYBOARD_ROWS
            .iter()
            .flat_map(|r| r.chars())
            .chain(['@'])
            .map(shifted_char)
            .collect();
        for c in "!@#$%^&*()_+\"<>?;:".chars() {
            assert!(
                typeable.contains(&c) || KEYBOARD_ROWS.iter().any(|r| r.contains(c)),
                "{c} can't be typed"
            );
        }
        // Letters still shift to upper case, and the digits are still there
        // unshifted.
        assert_eq!(shifted_char('q'), 'Q');
        assert!(KEYBOARD_ROWS[0].contains('1'));
    }

    #[test]
    fn keyboard_fits_between_content_top_and_nav_bar() {
        for (w, h) in [(1072, 1448), (1264, 1680), (600, 800), (300, 400)] {
            let l = UiLayout::new(w, h);
            assert!(l.keyboard_top() >= l.content_top(), "{w}x{h}");
            for (key, _, y, _, kh) in l.keyboard_keys() {
                assert!(y + kh <= l.nav_top(), "{key:?} overlaps nav bar at {w}x{h}");
            }
        }
    }

    #[test]
    fn key_at_hits_centers_and_misses_outside() {
        let l = UiLayout::new(1072, 1448);
        for (key, x, y, w, h) in l.keyboard_keys() {
            assert_eq!(l.key_at(x + w / 2, y + h / 2), Some(key));
        }
        // Above the keyboard (query area) is not a key.
        assert_eq!(l.key_at(l.width / 2, l.keyboard_top() - 1), None);
        // The nav bar is not a key.
        assert_eq!(l.key_at(l.width / 2, l.nav_top()), None);
    }

    #[test]
    fn key_at_resolves_known_keys() {
        let l = UiLayout::new(1000, 1448);
        let top = l.keyboard_top();
        let key_h = l.key_h();
        // First key of the first row is '1' (10 keys of 100px each).
        assert_eq!(l.key_at(50, top + 1), Some(Key::Char('1')));
        // Second row starts with 'q'.
        assert_eq!(l.key_at(50, top + key_h), Some(Key::Char('q')));
        // Bottom row tenths: shift 0..200, backspace 200..400, @ 400..500,
        // space 500..800, search 800..
        let bottom = top + 4 * key_h;
        assert_eq!(l.key_at(100, bottom), Some(Key::Shift));
        assert_eq!(l.key_at(300, bottom), Some(Key::Backspace));
        assert_eq!(l.key_at(450, bottom), Some(Key::Char('@')));
        assert_eq!(l.key_at(650, bottom), Some(Key::Space));
        assert_eq!(l.key_at(999, bottom), Some(Key::Search));
    }
}
