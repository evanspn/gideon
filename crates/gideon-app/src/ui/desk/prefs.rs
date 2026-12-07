//! Preferences (⌘,): the Mac app's settings, as a preferences window over
//! the dimmed main window ("A, Library app"). A title bar, a row of toolbar
//! tabs with icons, then each tab's settings as tiles, two to a line, under
//! accent-wash section headers.
//!
//! Only what means something on a Mac is here. The Kobo settings shown are
//! the Kobo Settings screen's own: the same stored keys (so a synced
//! profile carries over), cycled by the same code
//! (`UiApp::apply_setting_action`). The ones that drive the e-ink panel, the
//! radios or the device (full refresh, rotate spreads, sleep when idle,
//! Wi-Fi, colour boost) are not shown — they stay in the settings file,
//! untouched, for the Kobo. The desktop's own choices (page layout, reading
//! direction, book columns, appearance) live in `desktop.json`
//! ([`DeskPrefs`]).

use super::*;

/// The window, in points. Its height follows the tab's contents.
const PANEL_W_PT: f32 = 760.0;
const PANEL_TOP_PT: f32 = 40.0;
const TITLE_PT: f32 = 28.0;
const TABS_PT: f32 = 52.0;
const PAD_X_PT: f32 = 20.0;
const PAD_Y_PT: f32 = 16.0;
const HEADER_PT: f32 = 32.0;
const TILE_H_PT: f32 = 62.0;
const GAP_PT: f32 = 8.0;
const SECTION_GAP_PT: f32 = 12.0;

/// The traffic light's close button, which is the only live one.
const CLOSE_RED: [u8; 3] = [0xFF, 0x5F, 0x57];
const LIGHT_OFF: [u8; 3] = [0xDD, 0xDD, 0xDD];
const TILE_RULE: [u8; 3] = [0xCC, 0xCC, 0xCC];

/// The tabs, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) enum Tab {
    Reading,
    Library,
    Appearance,
    Sources,
    Account,
    Updates,
}

pub(in crate::ui) const TABS: [Tab; 6] = [
    Tab::Reading,
    Tab::Library,
    Tab::Appearance,
    Tab::Sources,
    Tab::Account,
    Tab::Updates,
];

/// Where `tab` is in [`TABS`].
pub(in crate::ui) fn tab_index(tab: Tab) -> usize {
    TABS.iter().position(|t| *t == tab).unwrap_or(0)
}

impl Tab {
    fn label(self) -> &'static str {
        match self {
            Tab::Reading => "Reading",
            Tab::Library => "Library",
            Tab::Appearance => "Appearance",
            Tab::Sources => "Sources",
            Tab::Account => "Account",
            Tab::Updates => "Updates",
        }
    }
}

/// The Kobo settings Preferences never shows: they drive the e-ink panel,
/// the radios or the device's power. Hidden, not deleted: a Kobo sharing
/// this profile still reads and writes them.
pub(in crate::ui) const KOBO_ONLY: [SettingAction; 6] = [
    SettingAction::FullRefresh,
    SettingAction::RotateSpreads,
    SettingAction::IdleSuspend,
    SettingAction::WifiAutoConnect,
    SettingAction::OpenWifi,
    SettingAction::ColorBoost,
];

/// What a Preferences tile does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) enum PrefAction {
    /// One of the Kobo settings (same key, same cycling).
    Kobo(SettingAction),
    /// Spread or single page in the manga reader.
    PageLayout,
    /// The reading direction for series that do not say.
    Direction,
    /// One or two book columns in a wide window.
    BookColumns,
    /// A colour profile's swatch (index into `COLOR_PROFILE_STEPS`).
    Swatch(usize),
    /// The Sources screen: install, update and remove.
    BrowseSources,
    /// Switch to the profile at this index of `known_profiles`.
    SwitchProfile(usize),
    /// Name and create a new profile.
    NewProfile,
    /// Give the default profile a name of its own.
    NameDefault,
    /// Evict downloads until the library is within its storage limit.
    FreeSpace,
    /// Sign in to the sync account (email, then password).
    SignIn,
    /// Sync now, in the background.
    SyncNow,
    /// Sign out of the sync account.
    SignOut,
    /// A tile that only reports (it does nothing when clicked).
    Info,
    /// Check GitHub for a newer .dmg now.
    CheckNow,
}

/// One tile: label, value, detail, action.
pub(in crate::ui) type PrefRow = (String, String, String, PrefAction);

/// What a tab holds, top to bottom.
pub(in crate::ui) enum Block {
    /// An accent-wash section header.
    Header(&'static str),
    /// Tiles, two to a line.
    Tiles(Vec<PrefRow>),
    /// The colour profiles as a row of swatches.
    Swatches,
    /// A line of plain text (a version, an installed source).
    Note(String),
}

/// Where the window's parts are, in window pixels. Shared by drawing and
/// hit testing.
pub(in crate::ui) struct PrefsLayout {
    pub panel: Rect,
    pub close: Rect,
    pub tabs: Vec<Rect>,
    pub headers: Vec<(Rect, &'static str)>,
    pub tiles: Vec<(Rect, PrefRow)>,
    pub swatches: Vec<Rect>,
    pub notes: Vec<(Rect, String)>,
}

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    pub(in crate::ui) fn desk_prefs_open(&self) -> Option<usize> {
        self.desk.as_ref().and_then(|d| d.prefs_tab)
    }

    /// The Kobo tiles of one Settings group, less the Kobo-only ones.
    fn kobo_rows(&self, s: &gideon_core::Settings, wanted: &[SettingAction]) -> Vec<PrefRow> {
        settings_groups(s)
            .into_iter()
            .flat_map(|(_, rows)| rows)
            .filter(|(.., a)| wanted.contains(a) && !KOBO_ONLY.contains(a))
            .map(|(l, v, d, a)| {
                let d = match a {
                    // The Kobo's copy talks about its panel.
                    SettingAction::ReaderFit => "how a page is scaled to the window".to_string(),
                    SettingAction::AutoUpdate => {
                        "look for a newer .dmg when gideon opens".to_string()
                    }
                    _ => d,
                };
                (l, v, d, PrefAction::Kobo(a))
            })
            .collect()
    }

    /// Everything tab `tab` shows.
    pub(in crate::ui) fn desk_pref_blocks(&self, tab: usize) -> Vec<Block> {
        let s = self.load_settings();
        let prefs = self.desk_prefs();
        let row = |l: &str, v: &str, d: &str, a: PrefAction| {
            (l.to_string(), v.to_string(), d.to_string(), a)
        };
        match TABS[tab.min(TABS.len() - 1)] {
            Tab::Reading => {
                let mut manga = self.kobo_rows(&s, &[SettingAction::ReaderFit]);
                manga.push(row(
                    "Page layout",
                    if prefs.page_layout == "single" {
                        "single page"
                    } else {
                        "spread when wide"
                    },
                    "two pages side by side when the window is wide",
                    PrefAction::PageLayout,
                ));
                manga.push(row(
                    "Reading direction",
                    if prefs.direction == "rtl" {
                        "right to left"
                    } else {
                        "left to right"
                    },
                    "per series; this is the default",
                    PrefAction::Direction,
                ));
                vec![
                    Block::Header("Manga"),
                    Block::Tiles(manga),
                    Block::Header("Books"),
                    Block::Tiles(vec![row(
                        "Book columns",
                        if prefs.book_columns == "one" {
                            "one"
                        } else {
                            "two when wide"
                        },
                        "two columns of text when the window is wide",
                        PrefAction::BookColumns,
                    )]),
                ]
            }
            Tab::Library => vec![
                Block::Header("Library"),
                Block::Tiles(
                    self.kobo_rows(&s, &[SettingAction::LibraryView, SettingAction::StatsView]),
                ),
                Block::Header("Downloads"),
                Block::Tiles(self.kobo_rows(
                    &s,
                    &[
                        SettingAction::Predownload,
                        SettingAction::CleanupHours,
                        SettingAction::StorageLimit,
                    ],
                )),
            ]
            .into_iter()
            .chain(self.desk_storage_blocks(&s))
            .collect(),
            Tab::Appearance => {
                let mut blocks = self.desk_appearance_blocks();
                blocks.extend([Block::Header("Colour profile"), Block::Swatches]);
                blocks
            }
            Tab::Sources => {
                let mut blocks = vec![
                    Block::Header("Sources"),
                    Block::Tiles(vec![row(
                        "Browse sources",
                        "\u{203A}",
                        "install, update and remove manga sources",
                        PrefAction::BrowseSources,
                    )]),
                    Block::Header("Installed"),
                ];
                let installed = self.desk_sources();
                if installed.is_empty() {
                    blocks.push(Block::Note(
                        "None yet \u{2014} Browse sources installs one.".to_string(),
                    ));
                }
                blocks.extend(installed.into_iter().map(|src| Block::Note(src.name)));
                blocks
            }
            Tab::Account => self.desk_account_blocks(),
            Tab::Updates => vec![
                Block::Header("Updates"),
                Block::Tiles({
                    let mut rows = self.kobo_rows(&s, &[SettingAction::AutoUpdate]);
                    rows.push(row(
                        "Check for updates",
                        "\u{203A}",
                        "look for a newer release now",
                        PrefAction::CheckNow,
                    ));
                    rows
                }),
                Block::Note(format!(
                    "This is gideon v{}. Updates download as a .dmg from GitHub.",
                    env!("CARGO_PKG_VERSION")
                )),
            ],
        }
    }

    /// Storage, as the Kobo's Storage screen shows it: how full, the
    /// action that frees space, and what is biggest on disk.
    fn desk_storage_blocks(&self, s: &gideon_core::Settings) -> Vec<Block> {
        let stats = self.storage_stats();
        let limit = s.storage_size_limit;
        let pct = if limit.bytes() > 0 {
            (stats.used.saturating_mul(100) / limit.bytes()).min(100)
        } else {
            0
        };
        let mut blocks = vec![
            Block::Header("Storage"),
            Block::Tiles(vec![
                (
                    "Used".to_string(),
                    format!("{} of {limit}", human_size(stats.used)),
                    format!(
                        "{pct}% \u{B7} {} chapters \u{B7} {} series",
                        stats.chapters, stats.series
                    ),
                    PrefAction::Info,
                ),
                (
                    "Free up space now".to_string(),
                    String::new(),
                    "least recently read first, down to the limit".to_string(),
                    PrefAction::FreeSpace,
                ),
            ]),
        ];
        let biggest = self.storage_by_series();
        if !biggest.is_empty() {
            blocks.push(Block::Note("Biggest on disk:".to_string()));
            for (title, bytes, chapters) in biggest.into_iter().take(3) {
                blocks.push(Block::Note(format!(
                    "{title} \u{2014} {} \u{B7} {chapters} chapters",
                    human_size(bytes)
                )));
            }
        }
        blocks
    }

    /// The Account tab: the sync account and the profiles, each action a
    /// tile here rather than a Kobo screen.
    fn desk_account_blocks(&self) -> Vec<Block> {
        let row = |l: &str, v: &str, d: &str, a: PrefAction| {
            (l.to_string(), v.to_string(), d.to_string(), a)
        };
        let account = match self.account_email() {
            Some(email) => vec![
                row(
                    "Signed in",
                    &email,
                    &crate::sync::status_line().unwrap_or_default(),
                    PrefAction::Info,
                ),
                row(
                    "Sync now",
                    "",
                    "progress and library, in the background",
                    PrefAction::SyncNow,
                ),
                row(
                    "Sign out",
                    "",
                    "this Mac stops syncing",
                    PrefAction::SignOut,
                ),
            ],
            None => vec![row(
                "Sign in",
                "\u{203A}",
                "the email and password you set up on the web",
                PrefAction::SignIn,
            )],
        };
        let mut profiles: Vec<PrefRow> = self
            .known_profiles()
            .into_iter()
            .enumerate()
            .map(|(i, name)| {
                let (value, detail) = if name == self.active_profile {
                    ("reading", "the library and progress shown now")
                } else {
                    ("", "switch to this profile")
                };
                row(&name, value, detail, PrefAction::SwitchProfile(i))
            })
            .collect();
        profiles.push(row(
            "New profile\u{2026}",
            "\u{203A}",
            "another reader: own library, progress and taste",
            PrefAction::NewProfile,
        ));
        if self
            .known_profiles()
            .iter()
            .any(|p| p == gideon_core::DEFAULT_PROFILE)
        {
            profiles.push(row(
                "Name the default profile\u{2026}",
                "\u{203A}",
                "give it a name of its own",
                PrefAction::NameDefault,
            ));
        }
        vec![
            Block::Header("Sync account"),
            Block::Tiles(account),
            Block::Header("Profiles"),
            Block::Tiles(profiles),
        ]
    }

    /// The Appearance tab's window controls: light, dark, or as macOS is
    /// (`DeskPrefs::appearance`, cycled by `apply_setting_action`).
    fn desk_appearance_blocks(&self) -> Vec<Block> {
        let value = match self.desk_prefs().appearance.as_str() {
            "light" => "Light",
            "dark" => "Dark",
            _ => "System",
        };
        vec![
            Block::Header("Appearance"),
            Block::Tiles(vec![(
                "Appearance".to_string(),
                value.to_string(),
                "light, dark, or as macOS is".to_string(),
                PrefAction::Kobo(SettingAction::Appearance),
            )]),
        ]
    }

    /// Every tile tab `tab` offers.
    #[cfg(test)]
    pub(in crate::ui) fn desk_pref_rows(&self, tab: usize) -> Vec<PrefRow> {
        self.desk_pref_blocks(tab)
            .into_iter()
            .flat_map(|b| match b {
                Block::Tiles(rows) => rows,
                _ => Vec::new(),
            })
            .collect()
    }

    pub(in crate::ui) fn desk_prefs_layout(&self, g: &Geom, tab: usize) -> PrefsLayout {
        let w = g.px(PANEL_W_PT).min(g.width.saturating_sub(g.px(40.0)));
        let x = g.width.saturating_sub(w) / 2;
        let top = g.px(PANEL_TOP_PT).min(g.height / 10);
        let close = Rect::new(
            x + g.px(12.0),
            top + g.px(TITLE_PT / 2.0 - 6.0),
            g.px(12.0),
            g.px(12.0),
        );
        // Tabs: each as wide as its label (and icon) needs, centred.
        let tab_px = g.pxf(11.5);
        let widths: Vec<u32> = TABS
            .iter()
            .map(|t| measure_text(tab_px, t.label(), true).max(g.px(20.0)) + g.px(28.0))
            .collect();
        let total: u32 = widths.iter().sum::<u32>() + g.px(4.0) * (TABS.len() as u32 - 1);
        let mut tx = x + w.saturating_sub(total) / 2;
        let ty = top + g.px(TITLE_PT);
        let tabs = widths
            .iter()
            .map(|&tw| {
                let r = Rect::new(tx, ty, tw, g.px(TABS_PT));
                tx += tw + g.px(4.0);
                r
            })
            .collect();

        let (pad_x, gap) = (g.px(PAD_X_PT), g.px(GAP_PT));
        let inner = w.saturating_sub(pad_x * 2);
        let col_w = inner.saturating_sub(gap) / 2;
        let left = x + pad_x;
        let bottom_limit = g.height.saturating_sub(g.px(20.0));
        let mut y = ty + g.px(TABS_PT) + 1 + g.px(PAD_Y_PT);
        let (mut headers, mut tiles, mut swatches, mut notes) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut first = true;
        for block in self.desk_pref_blocks(tab) {
            match block {
                Block::Header(label) => {
                    if !first {
                        y += g.px(SECTION_GAP_PT);
                    }
                    headers.push((Rect::new(left, y, inner, g.px(HEADER_PT)), label));
                    y += g.px(HEADER_PT) + gap;
                }
                Block::Tiles(rows) => {
                    let tile_h = g.px(TILE_H_PT);
                    let n = rows.len() as u32;
                    for (i, row) in rows.into_iter().enumerate() {
                        let (col, line) = ((i % 2) as u32, (i / 2) as u32);
                        let r = Rect::new(
                            left + col * (col_w + gap),
                            y + line * (tile_h + gap),
                            col_w,
                            tile_h,
                        );
                        if r.bottom() <= bottom_limit {
                            tiles.push((r, row));
                        }
                    }
                    y += n.div_ceil(2) * (tile_h + gap);
                }
                Block::Swatches => {
                    let s = g.px(26.0);
                    for i in 0..COLOR_PROFILE_STEPS.len() as u32 {
                        swatches.push(Rect::new(left + i * (s + g.px(12.0)), y, s, s));
                    }
                    y += s + g.px(6.0) + g.px(18.0) + gap;
                }
                Block::Note(line) => {
                    notes.push((Rect::new(left, y, inner, g.px(20.0)), line));
                    y += g.px(22.0);
                }
            }
            first = false;
        }
        let h = (y + g.px(PAD_Y_PT)).saturating_sub(top).max(g.px(200.0));
        let panel = Rect::new(x, top, w, h.min(g.height.saturating_sub(top)));
        PrefsLayout {
            panel,
            close,
            tabs,
            headers,
            tiles,
            swatches,
            notes,
        }
    }

    /// Dim what is behind the window and give it a short shadow. Called on
    /// the finished frame, after any dark mapping, so dimming always means
    /// darker.
    pub(in crate::ui) fn draw_desk_prefs_backdrop(
        &self,
        frame: &mut RgbPage,
        g: &Geom,
        tab: usize,
    ) {
        let p = self.desk_prefs_layout(g, tab).panel;
        for y in 0..frame.height {
            for x in 0..frame.width {
                if p.contains(x, y) {
                    continue;
                }
                let i = ((y * frame.width + x) * 3) as usize;
                for c in &mut frame.pixels[i..i + 3] {
                    *c = (u32::from(*c) * 3 / 5) as u8;
                }
            }
        }
        let sh = g.px(6.0);
        for i in 0..sh {
            let shade = [(0x20 + i * 0x40 / sh.max(1)) as u8; 3];
            fill_rect_rgb(frame, p.x + i, p.bottom() + i, p.w, 1, shade);
        }
    }

    /// Draw the window over the composed frame (in the light terms every
    /// renderer uses; dark mode maps it with the rest).
    pub(in crate::ui) fn draw_desk_prefs(&self, frame: &mut RgbPage, g: &Geom, tab: usize) {
        let t = self.desk_theme();
        let lay = self.desk_prefs_layout(g, tab);
        let p = lay.panel;
        fill_rect_rgb(frame, p.x, p.y, p.w, p.h, WHITE);
        stroke_rect_color(frame, p, 1, [0x88, 0x88, 0x88]);

        // Title bar: the traffic lights (only close is live), the tab's name.
        let title = Rect::new(p.x, p.y, p.w, g.px(TITLE_PT));
        fill_rect_rgb(frame, p.x + 1, title.bottom(), p.w - 2, 1, [0xDD; 3]);
        // The close light stays red in dark mode: drawn pre-flipped, as a
        // picture is, so the frame's flip turns it back.
        let mut red = CLOSE_RED;
        appearance::protect_rgb(&mut red, self.desk_dark());
        let lights = [red, LIGHT_OFF, LIGHT_OFF];
        for (i, color) in lights.iter().enumerate() {
            let c = lay.close;
            let cx = c.x + c.w / 2 + i as u32 * g.px(20.0);
            fill_disc(frame, cx, c.y + c.h / 2, c.w / 2, *color);
        }
        let name = TABS[tab.min(TABS.len() - 1)].label();
        centered_text(frame, title, g.pxf(13.0), name, true, BLACK);

        // The toolbar tabs: icon over label, the current one bold with an
        // accent bar under it, all over a black rule.
        let tabs_bottom = lay.tabs.first().map_or(title.bottom(), |r| r.bottom());
        fill_rect_rgb(frame, p.x + 1, tabs_bottom, p.w - 2, 1, BLACK);
        let hover = self.desk.as_ref().and_then(|d| d.hover);
        for (i, r) in lay.tabs.iter().enumerate() {
            let on = i == tab;
            if !on && hover == Some(Hot::PrefTab(i)) {
                fill_rect_rgb(
                    frame,
                    r.x,
                    r.y + g.px(2.0),
                    r.w,
                    r.h - g.px(2.0),
                    hover_tint(&t),
                );
            }
            let icon = g.px(20.0);
            let ir = Rect::new(r.x + (r.w - icon) / 2, r.y + g.px(6.0), icon, icon);
            draw_tab_icon(frame, TABS[i], ir, g);
            let label = Rect::new(r.x, ir.bottom() + g.px(3.0), r.w, g.px(14.0));
            centered_text(frame, label, g.pxf(11.5), TABS[i].label(), on, BLACK);
            if on {
                fill_rect_rgb(
                    frame,
                    r.x + g.px(8.0),
                    r.bottom().saturating_sub(g.px(4.0)),
                    r.w.saturating_sub(g.px(16.0)),
                    g.px(4.0),
                    t.accent,
                );
            }
        }

        for (r, label) in &lay.headers {
            widgets::draw_section_header(frame, r.x, r.y, r.w, r.h, label, g.pxf(15.0), &t);
        }
        for (r, row) in &lay.tiles {
            let hot = hover == Some(Hot::PrefTile(row.3));
            draw_pref_tile(frame, *r, row, hot, g, &t);
        }
        let current = self.load_settings().color_profile;
        for (i, r) in lay.swatches.iter().enumerate() {
            let name = COLOR_PROFILE_STEPS[i];
            let accent = widgets::Theme::from_setting(name).accent;
            if name == current {
                let ring = g.px(3.0);
                stroke_rect_color(
                    frame,
                    Rect::new(
                        r.x.saturating_sub(ring),
                        r.y.saturating_sub(ring),
                        r.w + ring * 2,
                        r.h + ring * 2,
                    ),
                    g.px(2.0),
                    BLACK,
                );
            }
            fill_rect_rgb(frame, r.x, r.y, r.w, r.h, accent);
        }
        if let Some(first) = lay.swatches.first() {
            let names = "Ink & Rust \u{B7} Indigo \u{B7} Sumi \u{B7} Botanical \u{B7} Mono";
            text(
                frame,
                first.x,
                first.bottom() + g.px(8.0),
                g.pxf(12.5),
                names,
                p.right().saturating_sub(first.x + g.px(PAD_X_PT)),
                false,
                BLACK,
            );
        }
        for (r, line) in &lay.notes {
            text(
                frame,
                r.x,
                r.y + g.px(2.0),
                g.pxf(12.5),
                line,
                r.w,
                false,
                MUTED,
            );
        }
    }

    pub(in crate::ui) fn desk_open_prefs(&mut self, tab: usize) -> Result<Flow> {
        if let Some(desk) = self.desk.as_mut() {
            desk.menu = None;
            desk.prefs_tab = Some(tab.min(TABS.len() - 1));
        }
        // Over the window, which does not move: only the pane is new. A
        // tab whose window is shorter than the last reveals the dimmed
        // window behind, which is unchanged, so this stays Partial.
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }

    pub(in crate::ui) fn desk_close_prefs(&mut self) -> Result<Flow> {
        if let Some(desk) = self.desk.as_mut() {
            desk.prefs_tab = None;
        }
        // What the pane covered (and dimmed) comes back.
        self.render_current(RefreshMode::Full)?;
        Ok(Flow::Continue)
    }

    /// Step aside for a screen a tile leads to, and go there.
    fn desk_prefs_leave(&mut self) {
        if let Some(desk) = self.desk.as_mut() {
            desk.prefs_tab = None;
        }
    }

    /// What the pointer is over in the window.
    pub(in crate::ui) fn desk_prefs_hot(
        &self,
        g: &Geom,
        tab: usize,
        x: u32,
        y: u32,
    ) -> Option<Hot> {
        let lay = self.desk_prefs_layout(g, tab);
        if let Some(i) = lay.tabs.iter().position(|r| r.contains(x, y)) {
            return Some(Hot::PrefTab(i));
        }
        lay.tiles
            .iter()
            .find(|(r, _)| r.contains(x, y))
            .map(|(_, row)| row.3)
            .filter(|a| *a != PrefAction::Info)
            .map(Hot::PrefTile)
    }

    /// Everything while the window is open: it is modal.
    pub(in crate::ui) fn desk_prefs_event(
        &mut self,
        g: &Geom,
        tab: usize,
        event: UiEvent,
    ) -> Result<Flow> {
        match event {
            UiEvent::Tap { x, y } => {
                let lay = self.desk_prefs_layout(g, tab);
                if !lay.panel.contains(x, y) {
                    return self.desk_close_prefs();
                }
                let c = lay.close;
                let slop = g.px(4.0);
                if Rect::new(
                    c.x.saturating_sub(slop),
                    c.y.saturating_sub(slop),
                    c.w + slop * 2,
                    c.h + slop * 2,
                )
                .contains(x, y)
                {
                    return self.desk_close_prefs();
                }
                if let Some(i) = lay.tabs.iter().position(|r| r.contains(x, y)) {
                    return self.desk_open_prefs(i);
                }
                if let Some(i) = lay.swatches.iter().position(|r| r.contains(x, y)) {
                    return self.desk_pref_action(PrefAction::Swatch(i));
                }
                let Some((_, (.., action))) = lay.tiles.into_iter().find(|(r, _)| r.contains(x, y))
                else {
                    return Ok(Flow::Continue);
                };
                self.desk_pref_action(action)
            }
            UiEvent::Hover { x, y } => {
                let hot = self.desk_prefs_hot(g, tab, x, y);
                let before = self.desk.as_ref().and_then(|d| d.hover);
                if hot != before {
                    if let Some(desk) = self.desk.as_mut() {
                        desk.hover = hot;
                    }
                    self.render_current(RefreshMode::Partial)?;
                }
                Ok(Flow::Continue)
            }
            UiEvent::Key { key, mods } => match key {
                DeskKey::Escape => self.desk_close_prefs(),
                DeskKey::Char(',') | DeskKey::Char('w') if mods.cmd => self.desk_close_prefs(),
                DeskKey::Left => self.desk_open_prefs(tab.saturating_sub(1)),
                DeskKey::Right | DeskKey::Tab => self.desk_open_prefs((tab + 1) % TABS.len()),
                // The main window's shortcuts (⌘1–⌘4, ⌘[, …) still work, as
                // they would with a Mac preferences window in front: the
                // window steps aside first.
                _ if mods.cmd => {
                    self.desk_close_prefs()?;
                    self.desk_key(key, mods)
                }
                _ => Ok(Flow::Continue),
            },
            _ => Ok(Flow::Continue),
        }
    }

    fn desk_pref_action(&mut self, action: PrefAction) -> Result<Flow> {
        let mut prefs = self.desk_prefs();
        match action {
            PrefAction::Kobo(a @ (SettingAction::OpenStorage | SettingAction::OpenAccount)) => {
                // These lead to a screen: the window steps aside for it.
                self.desk_prefs_leave();
                self.apply_setting_action(a)?;
                return Ok(Flow::Continue);
            }
            PrefAction::Kobo(a) => {
                self.apply_setting_action(a)?;
                return Ok(Flow::Continue);
            }
            PrefAction::Swatch(i) => {
                let mut s = self.load_settings();
                s.color_profile = COLOR_PROFILE_STEPS[i.min(COLOR_PROFILE_STEPS.len() - 1)].into();
                self.save_settings(&s);
                // The accent is everywhere: the whole window repaints.
                self.render_current(RefreshMode::Full)?;
                return Ok(Flow::Continue);
            }
            PrefAction::BrowseSources => {
                self.desk_prefs_leave();
                self.stack.truncate(1);
                self.stack[0] = Screen::Home;
                self.open_sources()?;
                return Ok(Flow::Continue);
            }
            PrefAction::SwitchProfile(i) => {
                let Some(name) = self.known_profiles().into_iter().nth(i) else {
                    return Ok(Flow::Continue);
                };
                if name != self.active_profile {
                    self.desk_prefs_leave();
                    self.switch_profile(&name)?;
                }
                return Ok(Flow::Continue);
            }
            PrefAction::NewProfile | PrefAction::NameDefault | PrefAction::SignIn => {
                // These are typed: the window steps aside for the field.
                self.desk_prefs_leave();
                self.keyboard_paints = 0;
                self.keyboard_shift = false;
                self.push(match action {
                    PrefAction::NewProfile => Screen::NewProfile {
                        name: String::new(),
                    },
                    PrefAction::NameDefault => Screen::ConvertDefault {
                        name: String::new(),
                    },
                    _ => Screen::AccountEmail {
                        email: String::new(),
                    },
                })?;
                return Ok(Flow::Continue);
            }
            PrefAction::Info => return Ok(Flow::Continue),
            PrefAction::FreeSpace => {
                let freed = self.enforce_storage_limit();
                self.desk_notice(if freed > 0 {
                    format!("Freed {}", gideon_core::StorageSize(freed))
                } else {
                    "Already within the storage limit".to_string()
                });
                self.render_current(RefreshMode::Partial)?;
                return Ok(Flow::Continue);
            }
            PrefAction::SyncNow => {
                self.trigger_sync();
                self.desk_notice("Syncing in the background".to_string());
                self.render_current(RefreshMode::Partial)?;
                return Ok(Flow::Continue);
            }
            PrefAction::SignOut => {
                if let Some(account) = self.account() {
                    let _ = account.sign_out();
                }
                self.render_current(RefreshMode::Partial)?;
                return Ok(Flow::Continue);
            }
            PrefAction::CheckNow => {
                self.desk_prefs_leave();
                self.check_updates()?;
                return Ok(Flow::Continue);
            }
            PrefAction::PageLayout => {
                prefs.page_layout = if prefs.page_layout == "single" {
                    "spread"
                } else {
                    "single"
                }
                .to_string();
            }
            PrefAction::Direction => {
                prefs.direction = if prefs.direction == "rtl" {
                    "ltr"
                } else {
                    "rtl"
                }
                .to_string();
            }
            PrefAction::BookColumns => {
                prefs.book_columns = if prefs.book_columns == "one" {
                    "two"
                } else {
                    "one"
                }
                .to_string();
                if let Some(desk) = self.desk.as_ref() {
                    desk.book_two.set(None);
                }
            }
        }
        prefs.save(self.settings_dir.as_deref());
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }
}

/// One tile, as the mockup draws it: an accent bar down the left, a
/// hairline frame, the name bold, the value, and a line of detail; a
/// chevron instead of a value when it leads somewhere.
fn draw_pref_tile(
    frame: &mut RgbPage,
    r: Rect,
    (label, value, detail, _): &PrefRow,
    hot: bool,
    g: &Geom,
    t: &widgets::Theme,
) {
    fill_rect_rgb(
        frame,
        r.x,
        r.y,
        r.w,
        r.h,
        if hot { hover_tint(t) } else { WHITE },
    );
    stroke_rect_color(frame, r, 1, TILE_RULE);
    let bar = g.px(8.0);
    fill_rect_rgb(frame, r.x, r.y, bar, r.h, t.accent);
    let tx = r.x + bar + g.px(12.0);
    let room = r.right().saturating_sub(tx + g.px(28.0));
    let navigates = value == "\u{203A}";
    let mut lines: Vec<(&str, f32, bool, [u8; 3])> = vec![(label.as_str(), 13.5, true, BLACK)];
    if !navigates && !value.is_empty() {
        lines.push((value.as_str(), 13.0, false, BLACK));
    }
    if !detail.is_empty() {
        lines.push((detail.as_str(), 11.0, false, [0x22, 0x22, 0x22]));
    }
    let heights: Vec<u32> = lines.iter().map(|l| g.px(l.1 + 4.0)).collect();
    let total: u32 = heights.iter().sum();
    let mut y = r.y + r.h.saturating_sub(total) / 2;
    for ((s, pt, bold, color), h) in lines.into_iter().zip(heights) {
        text(frame, tx, y, g.pxf(pt), s, room, bold, color);
        y += h;
    }
    if navigates {
        let cx = r.right().saturating_sub(g.px(16.0)) as i32;
        let cy = (r.y + r.h / 2) as i32;
        let s = g.px(4.0) as i32;
        stroke_line(frame, cx - s / 2, cy - s, cx + s / 2, cy, g, MUTED);
        stroke_line(frame, cx + s / 2, cy, cx - s / 2, cy + s, g, MUTED);
    }
}

/// A filled circle (the traffic lights).
fn fill_disc(frame: &mut RgbPage, cx: u32, cy: u32, r: u32, color: [u8; 3]) {
    let r2 = (r * r) as i64;
    for dy in -(r as i64)..=(r as i64) {
        for dx in -(r as i64)..=(r as i64) {
            if dx * dx + dy * dy <= r2 {
                let (x, y) = (cx as i64 + dx, cy as i64 + dy);
                if x >= 0 && y >= 0 {
                    fill_rect_rgb(frame, x as u32, y as u32, 1, 1, color);
                }
            }
        }
    }
}

/// The tabs' line icons, in an `r`-sized square.
fn draw_tab_icon(frame: &mut RgbPage, tab: Tab, r: Rect, g: &Geom) {
    let s = r.w as i32;
    let (x, y) = (r.x as i32, r.y as i32);
    let line = |f: &mut RgbPage, x0: i32, y0: i32, x1: i32, y1: i32| {
        stroke_line(
            f,
            x + x0 * s / 16,
            y + y0 * s / 16,
            x + x1 * s / 16,
            y + y1 * s / 16,
            g,
            BLACK,
        )
    };
    match tab {
        Tab::Reading => {
            // An open book.
            line(frame, 8, 4, 8, 14);
            line(frame, 1, 3, 8, 4);
            line(frame, 8, 4, 15, 3);
            line(frame, 1, 3, 1, 13);
            line(frame, 15, 3, 15, 13);
            line(frame, 1, 13, 8, 14);
            line(frame, 8, 14, 15, 13);
        }
        Tab::Library => {
            // Three spines and a leaning fourth.
            for bx in [2, 5, 8] {
                stroke_rect(
                    frame,
                    Rect::new(
                        (x + bx * s / 16) as u32,
                        (y + 2 * s / 16) as u32,
                        (2 * s / 16) as u32,
                        (12 * s / 16) as u32,
                    ),
                    g,
                    BLACK,
                );
            }
            line(frame, 11, 3, 14, 14);
            line(frame, 12, 2, 15, 13);
        }
        Tab::Appearance => {
            // A circle, half filled.
            let c = r.w / 2;
            stroke_circle(frame, r.x + c, r.y + c, c.saturating_sub(1), g, BLACK);
            for dy in 0..r.h {
                let fy = dy as f32 - c as f32;
                let half = ((c as f32 - 1.0).powi(2) - fy * fy).max(0.0).sqrt() as u32;
                fill_rect_rgb(frame, r.x + c, r.y + dy, half, 1, BLACK);
            }
        }
        Tab::Sources => {
            // A globe.
            let c = r.w / 2;
            stroke_circle(frame, r.x + c, r.y + c, c.saturating_sub(1), g, BLACK);
            line(frame, 1, 8, 15, 8);
            line(frame, 8, 1, 8, 15);
            stroke_circle(frame, r.x + c, r.y + c, c / 2, g, BLACK);
        }
        Tab::Account => {
            // A head and shoulders.
            let c = r.w / 2;
            stroke_circle(frame, r.x + c, r.y + r.w * 5 / 16, r.w * 3 / 16, g, BLACK);
            line(frame, 2, 15, 4, 10);
            line(frame, 4, 10, 12, 10);
            line(frame, 12, 10, 14, 15);
        }
        Tab::Updates => {
            // An arrow down into a tray.
            line(frame, 8, 1, 8, 10);
            line(frame, 4, 6, 8, 10);
            line(frame, 12, 6, 8, 10);
            line(frame, 1, 10, 1, 15);
            line(frame, 1, 15, 15, 15);
            line(frame, 15, 15, 15, 10);
        }
    }
}
