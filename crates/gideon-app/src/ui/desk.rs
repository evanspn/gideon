//! The desktop layout: "A, Library app" (the approved design).
//!
//! A Mac library manager built from the Kobo's own widgets. A toolbar runs
//! across the top, a source-list sidebar down the left (Today, Manga, Books,
//! Discover, the installed sources, Settings and the profile), and the rest of
//! the window is content. The Library becomes a dense list or a cover grid
//! with an inspector pane for the selected series or book; every other screen
//! is the Kobo's, laid out at the content area's size. Rows, chips, progress
//! bars, section headers, sheets and the accent palette are the same
//! components the Kobo draws (`gideon_render::widgets`); only the arrangement
//! is new.
//!
//! Only the desktop build turns it on ([`UiApp::with_desktop_layout`]). With
//! it off — always, on a Kobo — `UiApp::desk` is `None` and none of this runs:
//! the hooks in `mod.rs` are each a single `if self.desk.is_some()`.
//!
//! The screen is a full-colour LCD, so this layout repaints with
//! `RefreshMode::Partial` whenever only part of it changes (a selection, a
//! hover, a scroll) — still through the same `Display` trait as everything
//! else, so `--eink` previews it honestly.
//!
//! Geometry is in points times the window's scale factor (2 on Retina), so
//! the layout is the same size on every screen. Phase 2 (the reader taking
//! over the window, a Preferences window, the remaining screens) plugs in at
//! [`Dest`] and `compose_desk_content`.

use std::time::{Duration, Instant};

use gideon_device::{DeskKey, Mods};
use gideon_render::text::{draw_text, measure_text};

use super::*;
use chrome::SENDS_MENU;

pub(super) mod appearance;
mod book;
mod chrome;
pub(super) mod cloud;
pub(super) mod covers;
pub(super) mod dialog;
pub(super) mod extras;
pub(super) mod field;
pub(super) mod prefs;
pub(super) mod reader;
pub(super) mod scroll;
pub(super) mod sheets;
pub(super) mod today;
pub(super) mod update;
pub(super) mod window;

/// The modifiers the menu bar's "Check for Updates…" sends with `u`: every
/// one, so no typed chord collides with it.
pub(crate) const CHECK_UPDATES_MODS: Mods = Mods {
    cmd: true,
    shift: true,
    alt: true,
    ctrl: true,
};

/// Toolbar height, in points.
const TOOLBAR_PT: f32 = 44.0;
/// Full sidebar width.
const SIDEBAR_PT: f32 = 210.0;
/// Icon-rail sidebar width (below [`FULL_SIDEBAR_MIN_PT`]).
const RAIL_PT: f32 = 56.0;
/// Narrower windows get the icon rail instead of the full sidebar, and the
/// inspector slides over the list instead of pushing it aside.
const FULL_SIDEBAR_MIN_PT: f32 = 980.0;
/// Narrower windows hide the sidebar (⌘⌥S shows it).
const RAIL_MIN_PT: f32 = 640.0;
/// Inspector width; [`INSPECTOR_NARROW_PT`] at or below 1100 points.
const INSPECTOR_PT: f32 = 330.0;
const INSPECTOR_NARROW_PT: f32 = 290.0;
/// One list row.
const LIST_ROW_PT: f32 = 80.0;
/// The list gains a column for every this many points of width.
const LIST_COLUMN_MIN_PT: f32 = 520.0;
/// Smallest grid cell (cover width).
const GRID_CELL_MIN_PT: f32 = 130.0;
/// Two clicks on the same item this close together open it.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

// The shell's greys are shared design tokens: the web dashboard's
// `web/tokens.css` is generated from the same constants.
use gideon_render::tokens::{BLACK, COVER_BLANK, GROUP, MUTED, ROW_RULE, RULE, WHITE};

/// An axis-aligned rectangle in frame (or, where said, content) pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub const fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, x: u32, y: u32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    pub fn right(&self) -> u32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> u32 {
        self.y + self.h
    }

    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }
}

/// How the sidebar is shown at the current width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SidebarMode {
    /// Labels, counts, group headings and sources.
    Full,
    /// Icons only.
    Rail,
    /// Not shown (too narrow, or hidden with ⌘⌥S).
    Hidden,
}

/// A sidebar destination: one per root screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dest {
    Today,
    Manga,
    Books,
    Discover,
    Settings,
}

impl Dest {
    pub(super) fn label(self) -> &'static str {
        match self {
            Dest::Today => "Today",
            Dest::Manga => "Manga",
            Dest::Books => "Books",
            Dest::Discover => "Discover",
            Dest::Settings => "Preferences",
        }
    }

    /// ⌘1–⌘4 in sidebar order; Settings is ⌘, (the Mac's own shortcut).
    fn from_shortcut(c: char) -> Option<Dest> {
        Some(match c {
            '1' => Dest::Today,
            '2' => Dest::Manga,
            '3' => Dest::Books,
            '4' => Dest::Discover,
            ',' => Dest::Settings,
            _ => return None,
        })
    }
}

/// Where the window's parts are: the toolbar across the top, the sidebar
/// down the left under it, and the content area that is left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Geom {
    pub width: u32,
    pub height: u32,
    /// Pixels per point.
    pub scale: f32,
    pub mode: SidebarMode,
    pub toolbar: Rect,
    pub sidebar: Rect,
    pub content: Rect,
    /// Reading a book: the pages side by side (1 or 2), 0 otherwise. The
    /// content area is then the first page's column.
    pub columns: u32,
    /// Between two columns.
    pub gap: u32,
}

impl Geom {
    pub fn new(width: u32, height: u32, scale: f32, sidebar_hidden: bool) -> Self {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let px = |pt: f32| (pt * scale).round() as u32;
        let points = width as f32 / scale;
        let mode = if sidebar_hidden || points < RAIL_MIN_PT {
            SidebarMode::Hidden
        } else if points < FULL_SIDEBAR_MIN_PT {
            SidebarMode::Rail
        } else {
            SidebarMode::Full
        };
        let toolbar_h = px(TOOLBAR_PT).min(height);
        let sidebar_w = match mode {
            SidebarMode::Full => px(SIDEBAR_PT),
            SidebarMode::Rail => px(RAIL_PT),
            SidebarMode::Hidden => 0,
        }
        .min(width);
        // The toolbar's bottom rule and the sidebar's right rule are a pixel
        // each, and belong to them, not to the content.
        let content_x = if sidebar_w > 0 {
            (sidebar_w + 1).min(width)
        } else {
            0
        };
        let content_y = (toolbar_h + 1).min(height);
        Self {
            width,
            height,
            scale,
            mode,
            toolbar: Rect::new(0, 0, width, toolbar_h),
            sidebar: Rect::new(0, content_y, sidebar_w, height - content_y),
            content: Rect::new(content_x, content_y, width - content_x, height - content_y),
            columns: 0,
            gap: 0,
        }
    }

    pub fn px(&self, pt: f32) -> u32 {
        (pt * self.scale).round() as u32
    }

    fn pxf(&self, pt: f32) -> f32 {
        pt * self.scale
    }

    /// The Library's list (or grid) area and its inspector, in content
    /// coordinates. At full-sidebar widths the inspector is docked at the
    /// right and the list narrows; below them it slides over the list.
    pub fn library(&self, inspector: bool) -> LibraryGeom {
        let c = Rect::new(0, 0, self.content.w, self.content.h);
        if !inspector {
            return LibraryGeom {
                list: c,
                inspector: None,
                overlay: false,
            };
        }
        let points = self.width as f32 / self.scale;
        let iw = self
            .px(if points > 1100.0 {
                INSPECTOR_PT
            } else {
                INSPECTOR_NARROW_PT
            })
            .min(c.w);
        let inspector = Rect::new(c.w - iw, 0, iw, c.h);
        if self.mode == SidebarMode::Full {
            LibraryGeom {
                list: Rect::new(0, 0, c.w.saturating_sub(iw + 1), c.h),
                inspector: Some(inspector),
                overlay: false,
            }
        } else {
            LibraryGeom {
                list: c,
                inspector: Some(inspector),
                overlay: true,
            }
        }
    }
}

/// The Library's two panes, in content coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct LibraryGeom {
    pub list: Rect,
    pub inspector: Option<Rect>,
    /// The inspector lies over the list rather than beside it.
    pub overlay: bool,
}

/// List or cover grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum View {
    List,
    Grid,
}

/// The Library's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum SortKey {
    /// Most recently read first (the Kobo's order).
    #[default]
    Recent,
    Title,
    /// Furthest read first.
    Progress,
}

impl SortKey {
    fn next(self) -> Self {
        match self {
            SortKey::Recent => SortKey::Title,
            SortKey::Title => SortKey::Progress,
            SortKey::Progress => SortKey::Recent,
        }
    }

    fn label(self) -> &'static str {
        match self {
            SortKey::Recent => "Recent",
            SortKey::Title => "Title",
            SortKey::Progress => "Progress",
        }
    }
}

/// Where the items of a list or grid sit inside its area, before scrolling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Items {
    pub view: View,
    pub area: Rect,
    pub cols: u32,
    pub cell_w: u32,
    pub cell_h: u32,
    pub pad_x: u32,
    pub pad_y: u32,
    pub gap_x: u32,
    pub gap_y: u32,
    pub count: usize,
}

impl Items {
    pub fn new(view: View, area: Rect, count: usize, g: &Geom) -> Self {
        match view {
            View::List => {
                let cols = ((area.w as f32 / g.pxf(LIST_COLUMN_MIN_PT)) as u32).max(1);
                Self {
                    view,
                    area,
                    cols,
                    cell_w: area.w / cols,
                    cell_h: g.px(LIST_ROW_PT),
                    pad_x: 0,
                    pad_y: 0,
                    gap_x: 0,
                    gap_y: 0,
                    count,
                }
            }
            View::Grid => {
                let (pad_x, pad_y) = (g.px(22.0), g.px(18.0));
                let (gap_x, gap_y) = (g.px(16.0), g.px(18.0));
                let inner = area.w.saturating_sub(pad_x * 2);
                let cols = ((inner + gap_x) / (g.px(GRID_CELL_MIN_PT) + gap_x)).max(1);
                let cell_w = inner.saturating_sub(gap_x * (cols - 1)) / cols;
                Self {
                    view,
                    area,
                    cols,
                    cell_w,
                    // Cover at 2:3, then the title and a progress bar.
                    cell_h: cell_w * 3 / 2 + g.px(30.0),
                    pad_x,
                    pad_y,
                    gap_x,
                    gap_y,
                    count,
                }
            }
        }
    }

    fn rows(&self) -> u32 {
        (self.count as u32).div_ceil(self.cols)
    }

    /// The height of everything, scrolled or not.
    pub fn content_height(&self) -> u32 {
        let rows = self.rows();
        if rows == 0 {
            return 0;
        }
        self.pad_y * 2 + rows * self.cell_h + (rows - 1) * self.gap_y
    }

    /// The furthest the view can scroll.
    pub fn max_scroll(&self) -> u32 {
        self.content_height().saturating_sub(self.area.h)
    }

    /// Item `i`'s cell, unscrolled, in the area's coordinate space (the
    /// area's own origin included).
    pub fn cell(&self, i: usize) -> Rect {
        let i = i as u32;
        let (col, row) = (i % self.cols, i / self.cols);
        Rect::new(
            self.area.x + self.pad_x + col * (self.cell_w + self.gap_x),
            self.area.y + self.pad_y + row * (self.cell_h + self.gap_y),
            self.cell_w,
            self.cell_h,
        )
    }

    /// The item under (`x`, `y`) with the view scrolled down by `scroll`.
    pub fn hit(&self, x: u32, y: u32, scroll: u32) -> Option<usize> {
        if !self.area.contains(x, y) {
            return None;
        }
        let y = y + scroll;
        (0..self.count).find(|&i| self.cell(i).contains(x, y))
    }

    /// The scroll that brings item `i` fully into view, moving as little as
    /// possible from `scroll`.
    pub fn reveal(&self, i: usize, scroll: u32) -> u32 {
        let cell = self.cell(i);
        let top = cell.y.saturating_sub(self.area.y + self.pad_y);
        let bottom = (cell.bottom() + self.pad_y).saturating_sub(self.area.y);
        let scroll = if top < scroll {
            top
        } else if bottom > scroll + self.area.h {
            bottom - self.area.h
        } else {
            scroll
        };
        scroll.min(self.max_scroll())
    }
}

/// One thing in the Library: a manga series or a book.
#[derive(Debug, Clone)]
pub(super) enum Entry {
    Series(SeriesCard),
    Book(BookCard),
}

impl Entry {
    /// What the selection remembers: survives re-sorting and rescans.
    pub(super) fn key(&self) -> String {
        match self {
            Entry::Series(card) => card
                .series
                .clone()
                .unwrap_or_else(|| card.chapters[0].relative_path.clone()),
            Entry::Book(card) => card
                .books
                .first()
                .map(|b| b.relative_path.clone())
                .unwrap_or_default(),
        }
    }

    pub(super) fn title(&self) -> String {
        match self {
            Entry::Series(card) => card.title(),
            Entry::Book(card) => card.title.clone(),
        }
    }
}

/// What a context-menu row does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MenuAction {
    /// Open the series or book (what a double-click does).
    Open,
    /// One of the Kobo long-press sheet's rows (`tap_book_sheet` index):
    /// 0 all chapters, 1 mark as unread, 2 delete chapter, 3 delete series.
    SeriesSheet(usize),
    /// One of a book sheet's rows, by its label (`book_file_action`).
    Book(String),
    /// Select the series folder or book file in Finder.
    ShowInFinder,
    /// Finish every chapter of the series.
    MarkSeriesRead,
    /// Fetch the next N chapters past the furthest one downloaded.
    DownloadNext(usize),
    /// The profile menu: switch to the profile at this index of
    /// `known_profiles`.
    Profile(usize),
    /// The profile menu: name and create a new profile.
    NewProfile,
    /// The profile menu: give the default profile a name.
    NameDefault,
    /// The queue the web sent: find this one (index into `cached_sends`).
    Send(usize),
    /// Row `i` of the Kobo sheet the menu stands in for (`tap_sheet_row`).
    SheetRow(usize),
    /// Choice `i` of the highlight menu (`highlight_pick`).
    Highlight(usize),
    /// Open the book's file in the Mac's default app for it (a PDF).
    OpenFile,
    /// Row `i` of the Kobo menu screen the menu stands in for (a chapter's
    /// ⋮ menu, its "download from here" picker): `activate` on it.
    ScreenRow(usize),
}

/// An open context menu: the Kobo long-press sheet's actions at the
/// pointer, drawn as a floating sheet.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Menu {
    /// The item it acts on ([`Entry::key`]).
    pub key: String,
    pub title: String,
    pub rows: Vec<(String, String, MenuAction)>,
    /// Where it sits, in frame pixels.
    pub rect: Rect,
    /// The row under the pointer or picked with the arrow keys.
    pub hot: Option<usize>,
}

/// Something the pointer can be over, for hover tints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hot {
    /// A typed screen's sheet: its Cancel button.
    DialogCancel,
    /// A catalogue search's sheet: recent search `i`.
    DialogRecent(usize),
    Dest(Dest),
    Source(usize),
    Profile,
    Tool(Tool),
    Item(usize),
    Button(usize),
    Chapter(usize),
    MenuRow(usize),
    /// Something on the desktop Today.
    Today(today::TodayHit),
    /// A Preferences tab.
    PrefTab(usize),
    /// A Preferences tile.
    PrefTile(prefs::PrefAction),
}

/// A toolbar control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tool {
    ToggleSidebar,
    Back,
    /// The book's text settings ("Aa").
    TextSettings,
    List,
    Grid,
    Sort,
    /// A chapter list's order (Source, 1 → N, N → 1).
    ChapterSort,
    /// What the web queued to send here, with a count badge.
    Sends,
    Search,
}

/// What the inspector's buttons do.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Button {
    Continue,
    AllChapters,
    BookAction(String),
}

/// The desktop layout's own state. Everything else (the screen stack, the
/// sheets, settings) is the app's, shared with the Kobo layout.
pub(super) struct DeskState {
    /// Pixels per point when no probe is installed (headless renders).
    scale: f32,
    /// The window's live scale factor (it changes when the window moves to
    /// another screen).
    scale_probe: Option<Box<dyn Fn() -> f32>>,
    /// ⌘⌥S: the user hid the sidebar.
    pub sidebar_hidden: bool,
    /// ⌘I: the inspector is shown (docked widths).
    pub inspector: bool,
    /// At overlay widths the inspector opens over the list on a click and
    /// closes with Esc, so the list is not hidden by default.
    pub overlay_open: bool,
    pub sort: SortKey,
    /// The Library filter (⌘F), and whether keys type into it.
    pub filter: String,
    pub searching: bool,
    /// The selected series and book ([`Entry::key`]).
    pub manga_sel: Option<String>,
    pub book_sel: Option<String>,
    /// How far each Library view is scrolled, in pixels.
    pub manga_scroll: u32,
    pub book_scroll: u32,
    pub hover: Option<Hot>,
    pub menu: Option<Menu>,
    last_click: Option<(Instant, String)>,
    /// Scroll travel not yet turned into a page flip on a paged Kobo list.
    scroll_carry: i32,
    /// How far each scrolling Kobo list is scrolled, in pixels, by its
    /// depth in the stack (see `scroll`).
    pub list_scroll: Vec<u32>,
    /// Where the last click (or the end of a drag) was, in frame pixels:
    /// a menu standing in for a Kobo sheet opens there.
    pub last_press: Option<(u32, u32)>,
    /// The Kobo sheet a menu stands in for (`sheets`), restored for the
    /// row the menu runs.
    pub menu_sheet: Option<Sheet>,
    /// The Kobo menu screen a menu stands in for (`sheets`), pushed back
    /// for the row the menu runs.
    pub menu_screen: Option<Screen>,
    /// A menu screen's row is running: what it pushes stays a screen until
    /// it is done.
    pub running_screen_menu: bool,
    /// Covers being fetched for the source lists (`covers`).
    pub covers: covers::CoverFetch,
    /// The update being downloaded behind its progress sheet (`update`).
    pub update: Option<update::UpdateDownload>,
    /// How far Discover is scrolled, in pixels.
    pub discover_scroll: u32,
    /// Manga series and books, for the sidebar counts.
    counts: (usize, usize),
    /// A ⌘ shortcut that ended a reading session, to be handled by the
    /// window once the Library is back.
    pub pending_key: Option<(DeskKey, Mods)>,
    /// A book is being opened: lay it out for the reading columns.
    pub opening_book: bool,
    /// Screens Back left, newest last: ⌘] returns to them. Any other way of
    /// going somewhere clears it, as a browser does.
    pub forward: Vec<Screen>,
    /// The next push is ⌘] itself, which must not clear `forward`.
    pub going_forward: bool,
    /// A one-line note at the foot of the window (what an action did),
    /// until the next click or key.
    pub notice: Option<String>,
    /// Preferences is open, on this tab.
    pub prefs_tab: Option<usize>,
    /// `DeskPrefs::book_columns == "two"`, read once.
    pub book_two: std::cell::Cell<Option<bool>>,
    /// macOS is in dark mode (the window's theme; false headless).
    pub system_dark: bool,
    /// Whether frames are drawn dark, from Appearance and `system_dark`;
    /// cleared whenever either changes.
    pub dark: std::cell::Cell<Option<bool>>,
    /// The caret of the field that last had the keyboard.
    pub field: Option<(field::FieldOwner, field::Caret)>,
    /// ⌘C / ⌘X / ⌘V's pasteboard.
    pub clipboard: Box<dyn field::Clipboard>,
    /// The window, when there is one (see [`window::DeskWindow`]).
    pub window: Option<Box<dyn window::DeskWindow>>,
    /// The pointer shape last asked for.
    pub cursor: Option<window::DeskCursor>,
    /// How many sends the web has queued (`sync::cached_sends`), read once
    /// a frame for the toolbar's badge.
    pub sends: std::cell::Cell<usize>,
    /// The pointer is hidden (full screen reading, the mouse at rest).
    pub cursor_hidden: bool,
    /// Where the pointer last hovered.
    pub pointer: Option<(u32, u32)>,
    /// This session's reader was last left full screen: the next chapter
    /// opens full screen too.
    pub reader_fullscreen: bool,
    /// The reader put the window in full screen, so leaving the reader
    /// takes it out again.
    pub reader_owns_fullscreen: bool,
}

impl DeskState {
    fn new() -> Self {
        Self {
            scale: 1.0,
            scale_probe: None,
            sidebar_hidden: false,
            inspector: true,
            overlay_open: false,
            sort: SortKey::Recent,
            filter: String::new(),
            searching: false,
            manga_sel: None,
            book_sel: None,
            manga_scroll: 0,
            book_scroll: 0,
            hover: None,
            menu: None,
            last_click: None,
            scroll_carry: 0,
            list_scroll: Vec::new(),
            last_press: None,
            menu_sheet: None,
            menu_screen: None,
            running_screen_menu: false,
            covers: covers::CoverFetch::default(),
            update: None,
            discover_scroll: 0,
            counts: (0, 0),
            pending_key: None,
            opening_book: false,
            forward: Vec::new(),
            going_forward: false,
            notice: None,
            prefs_tab: None,
            book_two: std::cell::Cell::new(None),
            system_dark: false,
            dark: std::cell::Cell::new(None),
            field: None,
            clipboard: Box::new(field::SystemClipboard),
            window: None,
            cursor: None,
            cursor_hidden: false,
            sends: std::cell::Cell::new(0),
            pointer: None,
            reader_fullscreen: false,
            reader_owns_fullscreen: false,
        }
    }

    pub(super) fn scale(&self) -> f32 {
        self.scale_probe
            .as_ref()
            .map_or(self.scale, |probe| probe())
    }
}

/// The desktop layout's own preferences, beside `settings.json` in
/// `desktop.json`: things only a Mac window has (a spread, a reading
/// direction chosen per series, book columns). The Kobo never reads it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct DeskPrefs {
    /// "spread" (two pages when the window is wide) or "single".
    pub page_layout: String,
    /// The reading direction for a series whose chapters do not say:
    /// "ltr" or "rtl".
    pub direction: String,
    /// Series set to a direction of their own (series key → right to left).
    pub rtl_series: std::collections::BTreeMap<String, bool>,
    /// Books: "two" columns when the window is wide, or "one".
    pub book_columns: String,
    /// "system" (follow macOS), "light" or "dark".
    pub appearance: String,
}

impl Default for DeskPrefs {
    fn default() -> Self {
        Self {
            page_layout: "spread".to_string(),
            direction: "ltr".to_string(),
            rtl_series: Default::default(),
            book_columns: "two".to_string(),
            appearance: "system".to_string(),
        }
    }
}

impl DeskPrefs {
    const FILE: &'static str = "desktop.json";

    pub fn load(dir: Option<&Path>) -> Self {
        dir.and_then(|d| std::fs::read_to_string(d.join(Self::FILE)).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, dir: Option<&Path>) {
        let Some(dir) = dir else {
            return;
        };
        let result = std::fs::create_dir_all(dir).and_then(|_| {
            std::fs::write(
                dir.join(Self::FILE),
                serde_json::to_string_pretty(self).unwrap_or_default(),
            )
        });
        if let Err(e) = result {
            eprintln!("gideon: couldn't save the desktop preferences: {e}");
        }
    }

    /// Right to left for `series`: its own setting, else what its chapter
    /// says (`manga_rtl`, from ComicInfo), else the default.
    pub fn rtl_for(&self, series: &str, manga_rtl: bool) -> bool {
        self.rtl_series
            .get(series)
            .copied()
            .unwrap_or(manga_rtl || self.direction == "rtl")
    }
}

thread_local! {
    /// The title the Kobo screen in the content area gave its chrome, for
    /// the toolbar: in the desktop window a pushed screen's title is the
    /// toolbar's, not a bar of its own (`compose_chrome_paged`).
    static SCREEN_TITLE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Called by the Kobo chrome when it is laid out for the content area.
pub(super) fn set_screen_title(title: &str) {
    SCREEN_TITLE.with(|t| *t.borrow_mut() = Some(title.to_string()));
}

fn screen_title() -> Option<String> {
    SCREEN_TITLE.with(|t| t.borrow().clone())
}

fn clear_screen_title() {
    SCREEN_TITLE.with(|t| *t.borrow_mut() = None);
}

/// What the desktop layout did with an event.
pub(super) enum Routed {
    /// Handled (by the shell or the desktop Library).
    Done(Result<Flow>),
    /// For the screen in the content area, in its coordinates.
    Pass(UiEvent),
}

/// The inspector's layout for one entry, shared by drawing and hit testing.
struct InspectorLayout {
    cover: Rect,
    text_x: u32,
    buttons: Vec<(Rect, String, bool, Button)>,
    /// Where the chapter (or file) section starts.
    section_y: u32,
    rows_y: u32,
    row_h: u32,
    /// Downloaded chapters shown, newest first: (label, state, current).
    chapters: Vec<(String, String, bool, usize)>,
}

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// Use the desktop layout ("A, Library app"). Only the desktop build
    /// calls this; the Kobo layout is the default and is left untouched.
    /// Menus are never rotated here: a Mac window has no gyro.
    #[cfg_attr(not(all(feature = "desktop", target_os = "macos")), allow(dead_code))]
    pub fn with_desktop_layout(mut self, on: bool) -> Self {
        self.desk = on.then(DeskState::new);
        if on {
            self.reader_rotation = 0;
            self.desk_refresh_counts();
        }
        self.rebuild_layout();
        self
    }

    /// The window's scale factor (points to pixels), read whenever the
    /// layout is rebuilt. Without one the layout assumes 1.
    #[cfg_attr(not(all(feature = "desktop", target_os = "macos")), allow(dead_code))]
    pub fn with_desktop_scale(mut self, probe: Box<dyn Fn() -> f32>) -> Self {
        if let Some(desk) = self.desk.as_mut() {
            desk.scale_probe = Some(probe);
        }
        self.rebuild_layout();
        self
    }

    /// A fixed scale factor (headless renders and tests).
    #[cfg(test)]
    pub(super) fn with_desktop_scale_factor(mut self, scale: f32) -> Self {
        if let Some(desk) = self.desk.as_mut() {
            desk.scale = scale;
        }
        self.rebuild_layout();
        self
    }

    pub(super) fn desk_geom(&self) -> Option<Geom> {
        let desk = self.desk.as_ref()?;
        if self.desk_reading_book() {
            return Some(Geom::reading(
                self.display.width(),
                self.display.height(),
                desk.scale(),
                self.desk_book_two_columns(),
            ));
        }
        Some(Geom::new(
            self.display.width(),
            self.display.height(),
            desk.scale(),
            desk.sidebar_hidden,
        ))
    }

    /// The content area's size, which every Kobo screen is laid out for.
    pub(super) fn desk_content_size(&self) -> Option<(u32, u32)> {
        let g = self.desk_geom()?;
        Some((g.content.w.max(1), g.content.h.max(1)))
    }

    /// The destination the root of the stack is.
    pub(super) fn desk_dest(&self) -> Option<Dest> {
        Some(match self.stack.first()? {
            Screen::Stats => Dest::Today,
            Screen::Library { .. } => Dest::Manga,
            Screen::BookShelf { .. } => Dest::Books,
            Screen::Home => Dest::Discover,
            Screen::Settings => Dest::Settings,
            _ => return None,
        })
    }

    /// Whether the desktop Library is on screen (rather than a Kobo screen
    /// in the content area).
    pub(super) fn desk_library_active(&self) -> bool {
        self.desk.is_some()
            && self.stack.len() == 1
            && matches!(
                self.stack.first(),
                Some(Screen::Library { .. } | Screen::BookShelf { .. })
            )
    }

    pub(super) fn desk_view(&self) -> View {
        if self.load_settings().library_view == "list" {
            View::List
        } else {
            View::Grid
        }
    }

    fn desk_refresh_counts(&mut self) {
        let manga = self.scan_library_items().map(|i| i.len()).unwrap_or(0);
        let books = gideon_core::books::scan(&self.books_dir)
            .map(|b| b.len())
            .unwrap_or(0);
        if let Some(desk) = self.desk.as_mut() {
            desk.counts = (manga, books);
        }
    }

    /// The Library's items, filtered and sorted as shown.
    pub(super) fn desk_entries(&self) -> Vec<Entry> {
        let Some(desk) = self.desk.as_ref() else {
            return Vec::new();
        };
        let needle = desk.filter.trim().to_lowercase();
        let mut entries: Vec<(Entry, f32, u64)> = match self.stack.first() {
            Some(Screen::Library { items, .. }) => self.with_progress(|_, store| {
                items
                    .iter()
                    .map(|card| {
                        let done = card
                            .chapters
                            .iter()
                            .filter(|c| {
                                store.get(&c.relative_path).is_some_and(|p| p.is_finished())
                            })
                            .count();
                        let pct = done as f32 / card.chapters.len().max(1) as f32
                            + card.progress(store).unwrap_or(0.0) * 1e-3;
                        (Entry::Series(card.clone()), pct, card.latest_read_at(store))
                    })
                    .collect()
            }),
            Some(Screen::BookShelf { books, .. }) => self
                .book_cards(books)
                .into_iter()
                .map(|card| {
                    let (pct, at) = (card.progress.unwrap_or(0.0), card.last_read);
                    (Entry::Book(card), pct, at)
                })
                .collect(),
            _ => Vec::new(),
        };
        if !needle.is_empty() {
            entries.retain(|(e, ..)| {
                let author = match e {
                    Entry::Book(card) => card.author.clone().unwrap_or_default(),
                    Entry::Series(_) => String::new(),
                };
                e.title().to_lowercase().contains(&needle)
                    || author.to_lowercase().contains(&needle)
            });
        }
        match desk.sort {
            // Both shelves arrive most recent first already.
            SortKey::Recent => entries.sort_by_key(|(_, _, at)| std::cmp::Reverse(*at)),
            SortKey::Title => entries.sort_by_key(|(e, ..)| e.title().to_lowercase()),
            SortKey::Progress => entries.sort_by(|a, b| b.1.total_cmp(&a.1)),
        }
        entries.into_iter().map(|(e, ..)| e).collect()
    }

    fn desk_selected_key(&self) -> Option<String> {
        let desk = self.desk.as_ref()?;
        match self.stack.first() {
            Some(Screen::Library { .. }) => desk.manga_sel.clone(),
            Some(Screen::BookShelf { .. }) => desk.book_sel.clone(),
            _ => None,
        }
    }

    /// The selected item's index in `entries`: the remembered one, or the
    /// first when nothing (or something since deleted) was selected.
    pub(super) fn desk_selected_index(&self, entries: &[Entry]) -> Option<usize> {
        if entries.is_empty() {
            return None;
        }
        let key = self.desk_selected_key();
        Some(
            key.and_then(|k| entries.iter().position(|e| e.key() == k))
                .unwrap_or(0),
        )
    }

    fn desk_set_selected(&mut self, key: Option<String>) {
        let books = matches!(self.stack.first(), Some(Screen::BookShelf { .. }));
        if let Some(desk) = self.desk.as_mut() {
            if books {
                desk.book_sel = key;
            } else {
                desk.manga_sel = key;
            }
        }
    }

    pub(super) fn desk_scroll(&self) -> u32 {
        let Some(desk) = self.desk.as_ref() else {
            return 0;
        };
        match self.stack.first() {
            Some(Screen::BookShelf { .. }) => desk.book_scroll,
            _ => desk.manga_scroll,
        }
    }

    fn desk_set_scroll(&mut self, scroll: u32) {
        let books = matches!(self.stack.first(), Some(Screen::BookShelf { .. }));
        if let Some(desk) = self.desk.as_mut() {
            if books {
                desk.book_scroll = scroll;
            } else {
                desk.manga_scroll = scroll;
            }
        }
    }

    /// Whether the inspector is showing, and so where the list may draw.
    fn desk_library_geom(&self, g: &Geom) -> LibraryGeom {
        let Some(desk) = self.desk.as_ref() else {
            return g.library(false);
        };
        let docked = g.mode == SidebarMode::Full;
        let shown = if docked {
            desk.inspector
        } else {
            desk.overlay_open
        };
        g.library(shown)
    }

    /// The list or grid layout for the Library's current items.
    pub(super) fn desk_items(&self, g: &Geom, count: usize) -> Items {
        let lib = self.desk_library_geom(g);
        Items::new(self.desk_view(), lib.list, count, g)
    }

    // --- painting -------------------------------------------------------

    pub(super) fn render_desk(&mut self, mode: RefreshMode) -> Result<()> {
        self.desk_sync_layout();
        self.desk_sheet_to_menu();
        // A menu screen becomes a menu over a window that has not moved.
        let mode = if self.desk_screen_to_menu() {
            RefreshMode::Partial
        } else {
            mode
        };
        if let Some(desk) = self.desk.as_ref() {
            desk.sends
                .set(crate::sync::cached_sends(&self.library_dir).len());
        }
        let content = self.compose_desk_content()?;
        self.present_desk_content(Some(content), mode)
    }

    /// Put the shell (toolbar, sidebar, any context menu) around `content`
    /// and flush. `None` leaves the content area white.
    pub(super) fn present_desk_content(
        &mut self,
        content: Option<RgbPage>,
        mode: RefreshMode,
    ) -> Result<()> {
        let Some(g) = self.desk_geom() else {
            return Ok(());
        };
        let mut frame = RgbPage::new_white(g.width, g.height);
        if g.columns > 0 && self.load_settings().book_night {
            fill_rect_rgb(&mut frame, 0, 0, g.width, g.height, BLACK);
        }
        if let Some(content) = content {
            copy_into_rgb(&mut frame, &content, g.content.x, g.content.y);
        }
        // Under a typed screen's sheet, the window's chrome is that of the
        // screen it covers.
        let dialog = self.desk_covered().then(|| self.stack.pop()).flatten();
        self.draw_desk_toolbar(&mut frame, &g);
        self.draw_desk_sidebar(&mut frame, &g);
        if let Some(top) = dialog {
            self.stack.push(top);
        }
        self.draw_desk_notice(&mut frame, &g);
        self.draw_desk_text_popover(&mut frame, &g);
        self.draw_desk_sheet_popover(&mut frame, &g);
        if let Some(menu) = self.desk.as_ref().and_then(|d| d.menu.clone()) {
            self.draw_desk_menu(&mut frame, &g, &menu);
        }
        if let Some(tab) = self.desk_prefs_open() {
            self.draw_desk_prefs(&mut frame, &g, tab);
        }
        self.draw_desk_dialog(&mut frame, &g);
        if self.desk_dark() {
            appearance::to_dark(&mut frame);
        }
        if let Some(tab) = self.desk_prefs_open() {
            self.draw_desk_prefs_backdrop(&mut frame, &g, tab);
        }
        self.draw_desk_dialog_backdrop(&mut frame, &g);
        self.display.blit_rgb(&frame, 0)?;
        self.display.flush(mode)?;
        Ok(())
    }

    /// The content area: the desktop Library, or the Kobo screen on top of
    /// the stack laid out at the content's size (`self.layout`), with any
    /// open sheet over either.
    fn compose_desk_content(&mut self) -> Result<RgbPage> {
        // A typed screen is a sheet over the window that was showing: that
        // is what is composed under it.
        if self.desk_covered() {
            let top = self.stack.pop().expect("a dialog is on top");
            let under = self.compose_desk_content();
            self.stack.push(top);
            return under;
        }
        clear_screen_title();
        if matches!(self.stack.last(), Some(Screen::Home)) {
            self.home_offline = !self.is_online();
        }
        if self.desk_library_active() {
            self.request_cloud_covers();
            let mut canvas = self.compose_desk_library();
            if self.sheet.is_some() {
                self.overlay_sheet(&mut canvas);
            }
            return Ok(canvas);
        }
        if self.desk_today_active() {
            let mut canvas = self.compose_desk_today();
            if self.sheet.is_some() {
                self.overlay_sheet(&mut canvas);
            }
            return Ok(canvas);
        }
        if let Some(spread) = self.compose_desk_book_spread()? {
            return Ok(spread);
        }
        if let Some(list) = self.compose_desk_list()? {
            return Ok(list);
        }
        if let Some(discover) = self.compose_desk_discover() {
            return Ok(discover);
        }
        let mut canvas = match self.compose_final() {
            Ok(canvas) => canvas,
            // As on the Kobo: a screen that cannot be composed becomes an
            // error screen rather than a crash.
            Err(e) => {
                *self.stack.last_mut().expect("stack never empty") = Screen::Message {
                    title: "Error".to_string(),
                    body: format!("{e:#}"),
                };
                // The error is an alert over the screen under it.
                if self.desk_dialog_open() {
                    return self.compose_desk_content();
                }
                self.compose_final()?
            }
        };
        // The sidebar is the navigation here: the Kobo nav bar's strip at the
        // bottom of a root screen stays empty (and its taps are ignored).
        if self.screen_has_nav() && self.sheet.is_none() {
            let l = &self.layout;
            fill_rect_rgb(&mut canvas, 0, l.nav_top(), l.width, l.nav_h, WHITE);
        }
        Ok(canvas)
    }

    /// Whether the desktop draws dark now: Appearance, or macOS's own
    /// appearance under "system". Never on a Kobo (`desk` is `None`).
    pub(super) fn desk_dark(&self) -> bool {
        let Some(desk) = self.desk.as_ref() else {
            return false;
        };
        if let Some(dark) = desk.dark.get() {
            return dark;
        }
        let dark = appearance::is_dark(&self.desk_prefs().appearance, desk.system_dark);
        desk.dark.set(Some(dark));
        dark
    }

    /// macOS changed appearance (or the window just opened): repaint at
    /// once if that changes what the window shows.
    pub(super) fn desk_system_appearance(&mut self, dark: bool) -> Result<Flow> {
        let before = self.desk_dark();
        if let Some(desk) = self.desk.as_mut() {
            desk.system_dark = dark;
            desk.dark.set(None);
        }
        if self.desk_dark() != before {
            self.render_current(RefreshMode::Full)?;
        }
        Ok(Flow::Continue)
    }

    /// Settings → Appearance: System → Light → Dark, saved to
    /// `desktop.json`, and the window repainted in it.
    pub(super) fn desk_cycle_appearance(&mut self) {
        let mut prefs = self.desk_prefs();
        prefs.appearance = appearance::next_appearance(&prefs.appearance).to_string();
        prefs.save(self.settings_dir.as_deref());
        if let Some(desk) = self.desk.as_ref() {
            desk.dark.set(None);
        }
    }

    fn desk_theme(&self) -> widgets::Theme {
        widgets::Theme::from_setting(&self.load_settings().color_profile)
    }

    fn draw_desk_toolbar(&self, frame: &mut RgbPage, g: &Geom) {
        let t = self.desk_theme();
        let bar = g.toolbar;
        fill_rect_rgb(frame, bar.x, bar.y, bar.w, bar.h, WHITE);
        fill_rect_rgb(frame, 0, bar.bottom(), g.width, 1, BLACK);
        let hover = self.desk.as_ref().and_then(|d| d.hover);
        for (tool, r) in self.desk_toolbar_layout(g) {
            let hot = hover == Some(Hot::Tool(tool));
            match tool {
                Tool::ToggleSidebar => {
                    if hot {
                        fill_rect_rgb(frame, r.x, r.y, r.w, r.h, t.accent_wash());
                    }
                    let s = g.px(16.0);
                    let (x, y) = (r.x + (r.w - s) / 2, r.y + (r.h - s) / 2);
                    stroke_rect(
                        frame,
                        Rect::new(x, y + g.px(2.0), s, s - g.px(4.0)),
                        g,
                        BLACK,
                    );
                    fill_rect_rgb(
                        frame,
                        x + s * 3 / 8,
                        y + g.px(2.0),
                        stroke(g),
                        s - g.px(4.0),
                        BLACK,
                    );
                }
                Tool::Back => {
                    if hot {
                        fill_rect_rgb(frame, r.x, r.y, r.w, r.h, t.accent_wash());
                    }
                    let enabled = self.stack.len() > 1;
                    let color = if enabled { BLACK } else { [0xBB, 0xBB, 0xBB] };
                    let s = g.px(10.0) as i32;
                    let (cx, cy) = ((r.x + r.w / 2) as i32, (r.y + r.h / 2) as i32);
                    stroke_line(frame, cx + s / 4, cy - s / 2, cx - s / 4, cy, g, color);
                    stroke_line(frame, cx - s / 4, cy, cx + s / 4, cy + s / 2, g, color);
                }
                Tool::TextSettings => {
                    let open =
                        matches!(self.sheet, Some(Sheet::BookText { .. } | Sheet::BookFonts));
                    let fill = if open {
                        BLACK
                    } else if hot {
                        t.accent_wash()
                    } else {
                        WHITE
                    };
                    fill_rect_rgb(frame, r.x, r.y, r.w, r.h, fill);
                    stroke_rect(frame, r, g, BLACK);
                    centered_text(
                        frame,
                        r,
                        g.pxf(13.0),
                        "Aa",
                        true,
                        if open { WHITE } else { BLACK },
                    );
                }
                Tool::List | Tool::Grid => {
                    let on = (tool == Tool::List) == (self.desk_view() == View::List);
                    let fill = if on {
                        BLACK
                    } else if hot {
                        t.accent_wash()
                    } else {
                        WHITE
                    };
                    fill_rect_rgb(frame, r.x, r.y, r.w, r.h, fill);
                    stroke_rect(frame, r, g, BLACK);
                    let label = if tool == Tool::List { "List" } else { "Grid" };
                    centered_text(
                        frame,
                        r,
                        g.pxf(12.0),
                        label,
                        on,
                        if on { WHITE } else { BLACK },
                    );
                }
                Tool::Sort => {
                    let fill = if hot { t.accent_wash() } else { WHITE };
                    fill_rect_rgb(frame, r.x, r.y, r.w, r.h, fill);
                    stroke_rect(frame, r, g, BLACK);
                    let sort = self.desk.as_ref().map(|d| d.sort).unwrap_or_default();
                    centered_text(
                        frame,
                        r,
                        g.pxf(12.0),
                        &format!("Sort: {} \u{25BE}", sort.label()),
                        true,
                        BLACK,
                    );
                }
                Tool::ChapterSort => {
                    let fill = if hot { t.accent_wash() } else { WHITE };
                    fill_rect_rgb(frame, r.x, r.y, r.w, r.h, fill);
                    stroke_rect(frame, r, g, BLACK);
                    centered_text(
                        frame,
                        r,
                        g.pxf(12.0),
                        &format!("Sort: {} \u{25BE}", self.desk_chapter_sort_label()),
                        true,
                        BLACK,
                    );
                }
                Tool::Sends => {
                    let open = self
                        .desk
                        .as_ref()
                        .and_then(|d| d.menu.as_ref())
                        .is_some_and(|m| m.key == SENDS_MENU);
                    if hot || open {
                        fill_rect_rgb(frame, r.x, r.y, r.w, r.h, t.accent_wash());
                    }
                    draw_bell(frame, r, g);
                    let n = self.desk.as_ref().map_or(0, |d| d.sends.get());
                    let label = if n > 9 {
                        "9+".to_string()
                    } else {
                        n.to_string()
                    };
                    let bpx = g.pxf(10.0);
                    let bw = (measure_text(bpx, &label, true) + g.px(8.0)).max(g.px(15.0));
                    let badge = Rect::new(
                        r.right().saturating_sub(bw.min(r.w)),
                        r.y,
                        bw.min(r.w),
                        g.px(15.0),
                    );
                    fill_rect_rgb(frame, badge.x, badge.y, badge.w, badge.h, t.accent);
                    centered_text(frame, badge, bpx, &label, true, WHITE);
                }
                Tool::Search => {
                    let searching = self.desk.as_ref().is_some_and(|d| d.searching);
                    fill_rect_rgb(frame, r.x, r.y, r.w, r.h, WHITE);
                    let border = if searching { t.accent } else { RULE };
                    stroke_rect_color(frame, r, if searching { g.px(2.0) } else { 1 }, border);
                    let filter = self
                        .desk
                        .as_ref()
                        .map(|d| d.filter.clone())
                        .unwrap_or_default();
                    let px = g.pxf(12.0);
                    let tx = r.x + g.px(8.0);
                    let ty = r.y + (r.h.saturating_sub(px as u32)) / 2;
                    let what = match self.desk_dest() {
                        Some(Dest::Books) => "books",
                        Some(Dest::Manga) => "manga",
                        _ => "library",
                    };
                    let kbd = "\u{2318}F";
                    let kw = measure_text(g.pxf(11.0), kbd, false);
                    let room = r.w.saturating_sub(g.px(24.0) + kw);
                    // A magnifier, then the filter or the placeholder.
                    let m = g.px(9.0);
                    stroke_circle(frame, tx + m / 2, r.y + r.h / 2 - 1, m / 2, g, MUTED);
                    stroke_line(
                        frame,
                        (tx + m - 1) as i32,
                        (r.y + r.h / 2 + m / 2 - 2) as i32,
                        (tx + m + g.px(2.0)) as i32,
                        (r.y + r.h / 2 + m / 2 + 1) as i32,
                        g,
                        MUTED,
                    );
                    let lx = tx + m + g.px(7.0);
                    if filter.is_empty() {
                        text(
                            frame,
                            lx,
                            ty,
                            px,
                            &format!("Search {what}"),
                            room,
                            false,
                            MUTED,
                        );
                    } else {
                        let caret = self.desk_caret(field::FieldOwner::Filter, &filter);
                        let view = field::filter_view(px, &filter, caret, room);
                        if let Some((a, b)) = view.selection.filter(|_| searching) {
                            let wash = t.accent_wash();
                            fill_rect_rgb(frame, lx + a, ty, b - a, px as u32 + 2, wash);
                        }
                        text(frame, lx, ty, px, &view.shown, room + 2, false, BLACK);
                    }
                    let caret_shown = searching
                        && self
                            .desk_caret(field::FieldOwner::Filter, &filter)
                            .selection()
                            .is_none();
                    if caret_shown {
                        let caret = self.desk_caret(field::FieldOwner::Filter, &filter);
                        let at = field::filter_view(px, &filter, caret, room).caret_x;
                        fill_rect_rgb(frame, lx + at, ty, stroke(g), px as u32 + 2, BLACK);
                    }
                    text(
                        frame,
                        r.right().saturating_sub(g.px(8.0) + kw),
                        ty + g.px(1.0),
                        g.pxf(11.0),
                        kbd,
                        kw,
                        false,
                        [0x77, 0x77, 0x77],
                    );
                }
            }
        }
        // The title, after the icons, and how many things it holds.
        let title_x = self
            .desk_toolbar_layout(g)
            .iter()
            .filter(|(t, _)| matches!(t, Tool::ToggleSidebar | Tool::Back))
            .map(|(_, r)| r.right())
            .max()
            .unwrap_or(0)
            + g.px(10.0);
        let right = self
            .desk_toolbar_layout(g)
            .iter()
            .filter(|(t, _)| !matches!(t, Tool::ToggleSidebar | Tool::Back))
            .map(|(_, r)| r.x)
            .min()
            .unwrap_or(g.width)
            .saturating_sub(g.px(10.0));
        if g.columns > 0 {
            self.draw_desk_book_title(frame, g, title_x, right);
            return;
        }
        let title = self.desk_title();
        let px = g.pxf(14.0);
        let ty = bar.y + (bar.h.saturating_sub(px as u32)) / 2;
        let w = text(
            frame,
            title_x,
            ty,
            px,
            &title,
            right.saturating_sub(title_x),
            true,
            BLACK,
        );
        if let Some(count) = self.desk_count_label() {
            let cx = title_x + w + g.px(10.0);
            text(
                frame,
                cx,
                ty + g.px(2.0),
                g.pxf(12.0),
                &count,
                right.saturating_sub(cx),
                false,
                MUTED,
            );
        }
    }

    pub(super) fn desk_title(&self) -> String {
        if self.stack.len() > 1 {
            if let Some(title) = screen_title().filter(|t| !t.is_empty()) {
                return title;
            }
        }
        self.desk_dest()
            .map(|d| d.label().to_string())
            .unwrap_or_else(|| "gideon".to_string())
    }

    fn desk_count_label(&self) -> Option<String> {
        if !self.desk_library_active() {
            return None;
        }
        let n = self.desk_entries().len();
        Some(match self.desk_dest()? {
            Dest::Manga if n == 1 => "1 series".to_string(),
            Dest::Manga => format!("{n} series"),
            Dest::Books if n == 1 => "1 book".to_string(),
            Dest::Books => format!("{n} books"),
            _ => return None,
        })
    }

    /// The toolbar's controls and where they sit, left to right then right
    /// to left. Shared by drawing and hit testing.
    pub(super) fn desk_toolbar_layout(&self, g: &Geom) -> Vec<(Tool, Rect)> {
        let bar = g.toolbar;
        let icon = g.px(26.0);
        let iy = bar.y + bar.h.saturating_sub(icon) / 2;
        if g.columns > 0 {
            // Reading: back, and the text settings at the right.
            let aa = g.px(34.0);
            return vec![
                (Tool::Back, Rect::new(g.px(10.0), iy, icon, icon)),
                (
                    Tool::TextSettings,
                    Rect::new(g.width.saturating_sub(aa + g.px(12.0)), iy, aa, icon),
                ),
            ];
        }
        let mut out = vec![
            (Tool::ToggleSidebar, Rect::new(g.px(10.0), iy, icon, icon)),
            (
                Tool::Back,
                Rect::new(g.px(10.0) + icon + g.px(4.0), iy, icon, icon),
            ),
        ];
        let points = g.width as f32 / g.scale;
        let search_w = g.px(if points < FULL_SIDEBAR_MIN_PT {
            170.0
        } else {
            240.0
        });
        let h = g.px(26.0);
        let y = bar.y + bar.h.saturating_sub(h) / 2;
        let mut right = g.width.saturating_sub(g.px(12.0));
        // The bell, when the web has queued something to send here.
        if self.desk.as_ref().is_some_and(|d| d.sends.get() > 0) {
            let bell = Rect::new(
                right.saturating_sub(icon + g.px(10.0)),
                iy,
                icon + g.px(10.0),
                icon,
            );
            out.push((Tool::Sends, bell));
            right = bell.x.saturating_sub(g.px(10.0));
        }
        let search = Rect::new(right.saturating_sub(search_w), y, search_w, h);
        if self.screen_has_sort() && self.sheet.is_none() {
            let w = measure_text(g.pxf(12.0), "Sort: Chapter 1 first \u{25BE}", true) + g.px(20.0);
            out.push((
                Tool::ChapterSort,
                Rect::new(right.saturating_sub(w), y + g.px(2.0), w, h - g.px(4.0)),
            ));
        }
        if self.desk_library_active() {
            out.push((Tool::Search, search));
            right = search.x.saturating_sub(g.px(10.0));
            let sort_w = measure_text(g.pxf(12.0), "Sort: Progress \u{25BE}", true) + g.px(20.0);
            let sort = Rect::new(
                right.saturating_sub(sort_w),
                y + g.px(2.0),
                sort_w,
                h - g.px(4.0),
            );
            out.push((Tool::Sort, sort));
            right = sort.x.saturating_sub(g.px(10.0));
            let seg_w = g.px(44.0);
            let grid = Rect::new(
                right.saturating_sub(seg_w),
                y + g.px(3.0),
                seg_w,
                h - g.px(6.0),
            );
            let list = Rect::new(grid.x.saturating_sub(seg_w - 1), grid.y, seg_w, grid.h);
            out.push((Tool::Grid, grid));
            out.push((Tool::List, list));
        }
        out
    }

    /// The sidebar's items and where they sit. Shared by drawing and hit
    /// testing.
    pub(super) fn desk_sidebar_layout(&self, g: &Geom) -> Vec<(Hot, Rect)> {
        let sb = g.sidebar;
        if g.mode == SidebarMode::Hidden || sb.is_empty() {
            return Vec::new();
        }
        let full = g.mode == SidebarMode::Full;
        let item_h = g.px(if full { 32.0 } else { 40.0 });
        let group_h = if full { g.px(26.0) } else { g.px(6.0) };
        let mut out = Vec::new();
        let mut y = sb.y + g.px(10.0);
        y += group_h;
        for dest in [Dest::Today, Dest::Manga, Dest::Books] {
            out.push((Hot::Dest(dest), Rect::new(sb.x, y, sb.w, item_h)));
            y += item_h;
        }
        y += group_h;
        out.push((Hot::Dest(Dest::Discover), Rect::new(sb.x, y, sb.w, item_h)));
        y += item_h;
        if full {
            y += group_h;
            let line = g.px(24.0);
            let profile_top = sb.bottom().saturating_sub(g.px(44.0) + item_h);
            for i in 0..self.desk_sources().len() {
                if y + line > profile_top {
                    break;
                }
                out.push((Hot::Source(i), Rect::new(sb.x, y, sb.w, line)));
                y += line;
            }
        }
        let profile_h = g.px(44.0);
        let profile = Rect::new(sb.x, sb.bottom().saturating_sub(profile_h), sb.w, profile_h);
        let settings = Rect::new(sb.x, profile.y.saturating_sub(item_h), sb.w, item_h);
        if settings.y > y {
            out.push((Hot::Dest(Dest::Settings), settings));
            out.push((Hot::Profile, profile));
        }
        out
    }

    fn desk_sources(&self) -> Vec<SourceEntry> {
        self.gateway.installed_sources().unwrap_or_default()
    }

    fn draw_desk_sidebar(&self, frame: &mut RgbPage, g: &Geom) {
        let sb = g.sidebar;
        if g.mode == SidebarMode::Hidden || sb.is_empty() {
            return;
        }
        let t = self.desk_theme();
        let full = g.mode == SidebarMode::Full;
        fill_rect_rgb(frame, sb.x, sb.y, sb.w, sb.h, WHITE);
        fill_rect_rgb(frame, sb.right(), sb.y, 1, sb.h, BLACK);
        let here = self.desk_dest();
        let hover = self.desk.as_ref().and_then(|d| d.hover);
        let counts = self.desk.as_ref().map(|d| d.counts).unwrap_or_default();
        let (manga_n, books_n) = match self.stack.first() {
            // On a Library destination the stack already holds the scan.
            Some(Screen::Library { items, .. }) => (items.len(), counts.1),
            Some(Screen::BookShelf { books, .. }) => (counts.0, books.len()),
            _ => counts,
        };
        let layout = self.desk_sidebar_layout(g);
        let pad = g.px(16.0);
        // Group headings sit just above the first item of each group.
        if full {
            let heading = |frame: &mut RgbPage, label: &str, item_y: u32| {
                let px = g.pxf(10.5);
                text(
                    frame,
                    sb.x + pad,
                    item_y.saturating_sub(g.px(4.0) + px as u32 + 2),
                    px,
                    label,
                    sb.w.saturating_sub(pad * 2),
                    true,
                    GROUP,
                );
            };
            let first = |want: Hot| layout.iter().find(|(h, _)| *h == want).map(|(_, r)| r.y);
            if let Some(y) = first(Hot::Dest(Dest::Today)) {
                heading(frame, "READ", y);
            }
            if let Some(y) = first(Hot::Dest(Dest::Discover)) {
                heading(frame, "FIND", y);
            }
            if let Some(y) = first(Hot::Source(0)) {
                heading(frame, "SOURCES", y);
            }
        }
        let sources = self.desk_sources();
        for (hot, r) in &layout {
            let is_hover = hover == Some(*hot);
            match *hot {
                Hot::Dest(dest) => {
                    let active = here == Some(dest);
                    if active {
                        fill_rect_rgb(frame, r.x, r.y, r.w, r.h, t.accent_wash());
                        fill_rect_rgb(frame, r.x, r.y, g.px(5.0), r.h, t.accent);
                    } else if is_hover {
                        fill_rect_rgb(frame, r.x, r.y, r.w, r.h, hover_tint(&t));
                    }
                    let icon = g.px(15.0);
                    let ix = if full {
                        r.x + pad
                    } else {
                        r.x + (r.w - icon) / 2
                    };
                    let iy = r.y + (r.h - icon) / 2;
                    draw_dest_icon(frame, dest, Rect::new(ix, iy, icon, icon), g);
                    if full {
                        let px = g.pxf(13.5);
                        let lx = ix + icon + g.px(9.0);
                        let count = match dest {
                            Dest::Manga => Some(manga_n),
                            Dest::Books => Some(books_n),
                            _ => None,
                        };
                        let mut right = r.right().saturating_sub(pad);
                        if let Some(n) = count {
                            let label = n.to_string();
                            let cpx = g.pxf(11.0);
                            let cw = measure_text(cpx, &label, false);
                            text(
                                frame,
                                right.saturating_sub(cw),
                                r.y + (r.h.saturating_sub(cpx as u32)) / 2,
                                cpx,
                                &label,
                                cw,
                                false,
                                MUTED,
                            );
                            right = right.saturating_sub(cw + g.px(6.0));
                        }
                        text(
                            frame,
                            lx,
                            r.y + (r.h.saturating_sub(px as u32)) / 2,
                            px,
                            dest.label(),
                            right.saturating_sub(lx),
                            active,
                            BLACK,
                        );
                    }
                }
                Hot::Source(i) => {
                    if is_hover {
                        fill_rect_rgb(frame, r.x, r.y, r.w, r.h, hover_tint(&t));
                    }
                    if let Some(source) = sources.get(i) {
                        let px = g.pxf(12.5);
                        let lx = r.x + g.px(40.0);
                        text(
                            frame,
                            lx,
                            r.y + (r.h.saturating_sub(px as u32)) / 2,
                            px,
                            &source.name,
                            r.right().saturating_sub(lx + pad),
                            false,
                            BLACK,
                        );
                    }
                }
                Hot::Profile => {
                    fill_rect_rgb(frame, r.x, r.y, r.w, 1, ROW_RULE);
                    if is_hover {
                        fill_rect_rgb(frame, r.x, r.y + 1, r.w, r.h - 1, hover_tint(&t));
                    }
                    let av = g.px(22.0);
                    let ax = if full {
                        r.x + pad
                    } else {
                        r.x + (r.w - av) / 2
                    };
                    let ay = r.y + (r.h - av) / 2;
                    fill_rect_rgb(frame, ax, ay, av, av, t.accent);
                    let initial: String = self
                        .active_profile
                        .chars()
                        .next()
                        .map(|c| c.to_lowercase().collect())
                        .unwrap_or_default();
                    centered_text(
                        frame,
                        Rect::new(ax, ay, av, av),
                        g.pxf(12.0),
                        &initial,
                        true,
                        WHITE,
                    );
                    if full {
                        let px = g.pxf(13.0);
                        let lx = ax + av + g.px(8.0);
                        let caret = "\u{25BE}";
                        let cw = measure_text(px, caret, false);
                        text(
                            frame,
                            lx,
                            r.y + (r.h.saturating_sub(px as u32)) / 2,
                            px,
                            &self.active_profile,
                            r.right().saturating_sub(lx + pad + cw + g.px(6.0)),
                            false,
                            BLACK,
                        );
                        text(
                            frame,
                            r.right().saturating_sub(pad + cw),
                            r.y + (r.h.saturating_sub(px as u32)) / 2,
                            px,
                            caret,
                            cw,
                            false,
                            BLACK,
                        );
                    }
                }
                _ => {}
            }
        }
    }

    /// The Library at the content area's size: the list or grid, scrolled,
    /// and the inspector for the selection.
    fn compose_desk_library(&self) -> RgbPage {
        let g = self.desk_geom().expect("desktop layout");
        let mut canvas = RgbPage::new_white(g.content.w.max(1), g.content.h.max(1));
        let t = self.desk_theme();
        let entries = self.desk_entries();
        let lib = self.desk_library_geom(&g);
        let items = Items::new(self.desk_view(), lib.list, entries.len(), &g);
        let scroll = self.desk_scroll().min(items.max_scroll());
        let selected = self.desk_selected_index(&entries);
        let hover = self.desk.as_ref().and_then(|d| d.hover);
        let capacity = (items.cols as usize) * ((lib.list.h / items.cell_h.max(1)) as usize + 2);

        if entries.is_empty() {
            let px = g.pxf(14.0);
            let filtered = self.desk.as_ref().is_some_and(|d| !d.filter.is_empty());
            let lines: Vec<String> = if filtered {
                vec!["Nothing matches the search.".to_string()]
            } else if matches!(self.stack.first(), Some(Screen::BookShelf { .. })) {
                vec![
                    "No books yet — download one via Discover › Books,".to_string(),
                    "or send an EPUB or PDF from the phone app.".to_string(),
                ]
            } else {
                vec![
                    "No manga yet — find some in Discover,".to_string(),
                    self.empty_library_hint(),
                ]
            };
            for (i, line) in lines.iter().enumerate() {
                text(
                    &mut canvas,
                    lib.list.x + g.px(22.0),
                    lib.list.y + g.px(22.0) + i as u32 * (px * 1.6) as u32,
                    px,
                    line,
                    lib.list.w.saturating_sub(g.px(44.0)),
                    false,
                    MUTED,
                );
            }
        }

        let index = gideon_core::SeriesIndex::load(&self.library_dir);
        let places = gideon_core::BookPlaces::load(&self.books_dir);
        // The list draws into its own page so a row can never paint over
        // the inspector or past the visible area.
        let mut list = RgbPage::new_white(lib.list.w.max(1), lib.list.h.max(1));
        let local = Items {
            area: Rect::new(0, 0, lib.list.w, lib.list.h),
            ..items
        };
        self.with_progress(|app, store| {
            for (i, entry) in entries.iter().enumerate() {
                let cell = local.cell(i);
                if cell.bottom() <= scroll || cell.y >= scroll + local.area.h {
                    continue;
                }
                let y = cell.y as i64 - scroll as i64;
                let is_sel = selected == Some(i);
                let is_hover = hover == Some(Hot::Item(i));
                // Draw the cell on its own page, then copy the visible part.
                let mut page = RgbPage::new_white(cell.w.max(1), cell.h.max(1));
                match local.view {
                    View::List => app.draw_desk_row(
                        &mut page, entry, store, &index, &places, is_sel, is_hover, &g, &t,
                        capacity,
                    ),
                    View::Grid => app.draw_desk_cell(
                        &mut page, entry, store, is_sel, is_hover, &g, &t, capacity,
                    ),
                }
                blit_clipped(&mut list, &page, cell.x as i64, y);
            }
        });
        copy_into_rgb(&mut canvas, &list, lib.list.x, lib.list.y);

        // A scroll bar when there is more than fits: a thin block, as the
        // reader's page indicator is.
        let total = items.content_height();
        if total > lib.list.h && lib.list.h > 0 {
            let track = lib.list.h;
            let thumb = (track as u64 * track as u64 / total as u64).max(g.px(24.0) as u64) as u32;
            let top = ((track - thumb.min(track)) as u64 * scroll as u64
                / items.max_scroll().max(1) as u64) as u32;
            let w = g.px(4.0);
            fill_rect_rgb(
                &mut canvas,
                lib.list.right().saturating_sub(w + g.px(2.0)),
                lib.list.y + top,
                w,
                thumb.min(track),
                [0xB0, 0xB0, 0xB0],
            );
        }

        if let (Some(pane), Some(sel)) = (lib.inspector, selected) {
            if lib.overlay {
                // A soft edge so the pane reads as lying over the list.
                for i in 0..g.px(10.0) {
                    let v = 0xFF - (0x26 * (g.px(10.0) - i) / g.px(10.0).max(1)) as u8;
                    fill_rect_rgb(
                        &mut canvas,
                        pane.x.saturating_sub(i + 1),
                        pane.y,
                        1,
                        pane.h,
                        [v, v, v],
                    );
                }
            }
            fill_rect_rgb(
                &mut canvas,
                pane.x.saturating_sub(1),
                pane.y,
                1,
                pane.h,
                BLACK,
            );
            self.draw_desk_inspector(&mut canvas, pane, &entries[sel], &g, &t);
        } else if let Some(pane) = lib.inspector {
            fill_rect_rgb(
                &mut canvas,
                pane.x.saturating_sub(1),
                pane.y,
                1,
                pane.h,
                BLACK,
            );
        }
        canvas
    }

    /// One list row: the Kobo library row, with the cover beside it, the
    /// selection's accent bar and wash, and the hover tint.
    #[allow(clippy::too_many_arguments)]
    fn draw_desk_row(
        &self,
        page: &mut RgbPage,
        entry: &Entry,
        store: &ProgressStore,
        index: &gideon_core::SeriesIndex,
        places: &gideon_core::BookPlaces,
        selected: bool,
        hover: bool,
        g: &Geom,
        t: &widgets::Theme,
        capacity: usize,
    ) {
        let (w, h) = (page.width, page.height);
        if selected {
            fill_rect_rgb(page, 0, 0, w, h, t.accent_wash());
            fill_rect_rgb(page, 0, 0, g.px(4.0), h, t.accent);
        } else if hover {
            fill_rect_rgb(page, 0, 0, w, h, hover_tint(t));
        }
        fill_rect_rgb(page, 0, h - 1, w, 1, ROW_RULE);
        let cover = Rect::new(g.px(10.0), g.px(9.0), g.px(44.0), g.px(62.0));
        self.draw_desk_cover(page, entry, cover, capacity);
        let text_x = cover.right() + g.px(6.0);
        let row_text;
        let book_text;
        let row = match entry {
            Entry::Series(card) => {
                row_text = self.series_row_text(card, store, index);
                row_text.row()
            }
            Entry::Book(card) => {
                book_text = book_row_text(card, places);
                book_text.row()
            }
        };
        widgets::draw_library_row(
            page,
            text_x,
            g.px(4.0),
            w.saturating_sub(text_x + g.px(6.0)),
            h.saturating_sub(g.px(8.0)),
            &row,
            g.pxf(17.0),
            t,
        );
    }

    /// One grid cell: the cover, the title under it and a progress bar.
    #[allow(clippy::too_many_arguments)]
    fn draw_desk_cell(
        &self,
        page: &mut RgbPage,
        entry: &Entry,
        store: &ProgressStore,
        selected: bool,
        hover: bool,
        g: &Geom,
        t: &widgets::Theme,
        capacity: usize,
    ) {
        let w = page.width;
        let ring = g.px(3.0);
        let gap = g.px(2.0);
        let inset = ring + gap;
        let cover_h = w * 3 / 2;
        let cover = Rect::new(
            inset,
            inset,
            w.saturating_sub(inset * 2),
            cover_h.saturating_sub(inset * 2),
        );
        if selected || hover {
            let color = if selected { t.accent } else { t.accent_wash() };
            let outer = Rect::new(0, 0, w, cover_h);
            stroke_rect_color(page, outer, ring, color);
        }
        self.draw_desk_cover(page, entry, cover, capacity);
        let px = g.pxf(12.0);
        let ty = cover_h + g.px(6.0);
        text(page, 0, ty, px, &entry.title(), w, true, BLACK);
        let pct = match entry {
            Entry::Series(card) => card.progress(store).unwrap_or(0.0),
            Entry::Book(card) => card.progress.unwrap_or(0.0),
        };
        let by = ty + (px * 1.4) as u32 + g.px(4.0);
        let bh = g.px(4.0).max(2);
        fill_rect_rgb(page, 0, by, w, bh, RULE);
        fill_rect_rgb(
            page,
            0,
            by,
            (w as f32 * pct.clamp(0.0, 1.0)) as u32,
            bh,
            t.bar,
        );
    }

    /// A cover, filling `r` (cropped to its aspect), or, when there is
    /// none, a placeholder: a muted block in a colour of its own with the
    /// title on it, so a shelf of cover-less series is still told apart.
    fn draw_desk_cover(&self, page: &mut RgbPage, entry: &Entry, r: Rect, capacity: usize) {
        if r.is_empty() {
            return;
        }
        let image = match entry {
            Entry::Series(card) => match self.cloud_cover_file(card) {
                Some(file) => self.cover_file_thumb(file, (r.w, r.h), capacity),
                None => self.shelf_cover(card.cover_entry(), (r.w, r.h), capacity),
            },
            Entry::Book(card) => self.book_cover(card, (r.w, r.h), capacity),
        };
        // The shelf's own placeholder is a tiny grey card; a first page of
        // one flat colour (a blank or a solid test page) is no cover either.
        if image.width() > 4 && !is_flat(&image) {
            fill_rect_rgb(page, r.x, r.y, r.w, r.h, COVER_BLANK);
            blit_fill(page, &image, r, self.desk_dark());
        } else {
            draw_cover_placeholder(page, r, &entry.title());
        }
    }

    /// The inspector's layout for `entry` inside `pane` (content coordinates).
    fn desk_inspector_layout(&self, pane: Rect, entry: &Entry, g: &Geom) -> InspectorLayout {
        let pad_x = g.px(18.0);
        let pad_y = g.px(16.0);
        let cover = Rect::new(pane.x + pad_x, pane.y + pad_y, g.px(120.0), g.px(170.0));
        let text_x = cover.right() + g.px(14.0);
        let mut buttons = Vec::new();
        let by = cover.bottom() + g.px(14.0);
        let bh = g.px(28.0);
        let mut bx = pane.x + pad_x;
        let bpx = g.pxf(12.5);
        let mut push = |label: String, accent: bool, action: Button| {
            let bw = measure_text(bpx, &label, true) + g.px(24.0);
            let max = pane.right().saturating_sub(pad_x);
            if bx + bw <= max {
                buttons.push((Rect::new(bx, by, bw, bh), label, accent, action));
                bx += bw + g.px(8.0);
            }
        };
        let mut chapters = Vec::new();
        match entry {
            Entry::Series(card) => {
                let (resume, current_key) = self.with_progress(|_, store| {
                    let resume = card.resume_chapter(store).clone();
                    let current = store
                        .get(&resume.relative_path)
                        .map(|_| resume.relative_path.clone());
                    for (i, c) in card.chapters.iter().enumerate().rev() {
                        let state = match store.get(&c.relative_path) {
                            Some(p) if p.is_finished() => "read".to_string(),
                            Some(p) if p.total_pages > 0 => {
                                format!("page {} / {}", p.current_page + 1, p.total_pages)
                            }
                            Some(_) => "opened".to_string(),
                            None => "downloaded".to_string(),
                        };
                        chapters.push((chapter_label(&c.relative_path), state, false, i));
                    }
                    (resume, current)
                });
                for c in &mut chapters {
                    if Some(&card.chapters[c.3].relative_path) == current_key.as_ref() {
                        c.2 = true;
                    }
                }
                let label = if current_key.is_some() {
                    format!("Continue {}", chapter_label(&resume.relative_path))
                } else {
                    "Start reading".to_string()
                };
                push(label, true, Button::Continue);
                push("All chapters".to_string(), false, Button::AllChapters);
            }
            Entry::Book(card) => {
                if let Some(book) = card.books.first() {
                    for (label, _, dismiss) in book_file_rows(book, self.book_finished(book)) {
                        if dismiss {
                            continue;
                        }
                        let accent = label == "Read";
                        let shown = if label == "Delete this book" {
                            "Delete\u{2026}".to_string()
                        } else {
                            label.clone()
                        };
                        push(shown, accent, Button::BookAction(label));
                    }
                }
            }
        }
        let section_y = by + bh + g.px(18.0);
        let rows_y = section_y + g.px(32.0);
        InspectorLayout {
            cover,
            text_x,
            buttons,
            section_y,
            rows_y,
            row_h: g.px(28.0),
            chapters,
        }
    }

    fn draw_desk_inspector(
        &self,
        canvas: &mut RgbPage,
        pane: Rect,
        entry: &Entry,
        g: &Geom,
        t: &widgets::Theme,
    ) {
        fill_rect_rgb(canvas, pane.x, pane.y, pane.w, pane.h, WHITE);
        let lay = self.desk_inspector_layout(pane, entry, g);
        let capacity = 4;
        self.draw_desk_cover(canvas, entry, lay.cover, capacity);
        let tw = pane.right().saturating_sub(lay.text_x + g.px(12.0));
        let mut y = lay.cover.y;
        // The title, wrapped to two lines.
        let tpx = g.pxf(17.0);
        for line in wrap_text(tpx, &entry.title(), tw).iter().take(3) {
            text(canvas, lay.text_x, y, tpx, line, tw, true, BLACK);
            y += (tpx * 1.25) as u32;
        }
        y += g.px(4.0);
        let hover = self.desk.as_ref().and_then(|d| d.hover);
        let small = g.pxf(12.5);
        match entry {
            Entry::Series(card) => {
                let index = gideon_core::SeriesIndex::load(&self.library_dir);
                let origin = card.series.as_deref().and_then(|d| index.get(d));
                if let Some(origin) = origin {
                    text(
                        canvas,
                        lay.text_x,
                        y,
                        small,
                        &format!("via {}", origin.source_name),
                        tw,
                        false,
                        MUTED,
                    );
                    y += (small * 1.5) as u32;
                }
                if let Some(meta) = origin.and_then(|o| o.meta.as_ref()) {
                    widgets::draw_meta_block(
                        canvas,
                        lay.text_x.saturating_sub(g.px(4.0)),
                        y,
                        tw + g.px(4.0),
                        lay.cover.bottom().saturating_sub(y),
                        meta.score,
                        meta.rank,
                        meta.status.as_deref(),
                        &meta.genres,
                        g.pxf(16.0),
                        t,
                    );
                }
            }
            Entry::Book(card) => {
                if let Some(author) = &card.author {
                    for line in wrap_text(small, author, tw).iter().take(2) {
                        text(canvas, lay.text_x, y, small, line, tw, false, MUTED);
                        y += (small * 1.4) as u32;
                    }
                }
                if let Some(book) = card.books.first() {
                    let format = book.format.to_uppercase();
                    let chip = Rect::new(
                        lay.text_x,
                        y + g.px(4.0),
                        measure_text(g.pxf(11.0), &format, true) + g.px(12.0),
                        g.px(17.0),
                    );
                    fill_rect_rgb(canvas, chip.x, chip.y, chip.w, chip.h, t.status_tint);
                    centered_text(canvas, chip, g.pxf(11.0), &format, true, BLACK);
                }
            }
        }

        for (i, (r, label, accent, _)) in lay.buttons.iter().enumerate() {
            let hot = hover == Some(Hot::Button(i));
            let (fill, ink) = match (accent, hot) {
                (true, _) => (if hot { darken(t.accent) } else { t.accent }, WHITE),
                (false, true) => (t.accent_wash(), BLACK),
                (false, false) => (WHITE, BLACK),
            };
            fill_rect_rgb(canvas, r.x, r.y, r.w, r.h, fill);
            if *accent {
                stroke_rect_color(canvas, *r, g.px(1.5).max(1), fill);
            } else {
                stroke_rect_color(canvas, *r, g.px(1.5).max(1), BLACK);
            }
            centered_text(canvas, *r, g.pxf(12.5), label, true, ink);
        }

        // The chapters (or, for a book, the file) under a section header.
        let inner = Rect::new(
            pane.x + g.px(18.0),
            lay.section_y,
            pane.w.saturating_sub(g.px(36.0)),
            g.px(32.0),
        );
        match entry {
            Entry::Series(card) => {
                widgets::draw_section_header(
                    canvas,
                    inner.x,
                    inner.y,
                    inner.w,
                    inner.h,
                    "Chapters",
                    g.pxf(15.0),
                    t,
                );
                let read = lay.chapters.iter().filter(|c| c.1 == "read").count();
                let summary = format!("{} \u{00B7} {} read", card.chapters.len(), read);
                let spx = g.pxf(12.0);
                let sw = measure_text(spx, &summary, false);
                text(
                    canvas,
                    inner.right().saturating_sub(sw + g.px(10.0)),
                    inner.y + (inner.h.saturating_sub(spx as u32)) / 2,
                    spx,
                    &summary,
                    sw,
                    false,
                    BLACK,
                );
                let room = pane.bottom().saturating_sub(lay.rows_y);
                let fits = (room / lay.row_h.max(1)) as usize;
                let shown = if lay.chapters.len() > fits {
                    fits.saturating_sub(1)
                } else {
                    lay.chapters.len()
                };
                for (i, (label, state, current, _)) in lay.chapters.iter().take(shown).enumerate() {
                    let r = Rect::new(
                        inner.x,
                        lay.rows_y + i as u32 * lay.row_h,
                        inner.w,
                        lay.row_h,
                    );
                    if hover == Some(Hot::Chapter(i)) {
                        fill_rect_rgb(canvas, r.x, r.y, r.w, r.h - 1, hover_tint(t));
                    }
                    fill_rect_rgb(canvas, r.x, r.bottom() - 1, r.w, 1, [0xE6, 0xE6, 0xE6]);
                    let px = g.pxf(12.5);
                    let ty = r.y + (r.h.saturating_sub(px as u32)) / 2;
                    let ink = if state == "read" {
                        [0x66, 0x66, 0x66]
                    } else {
                        BLACK
                    };
                    let mut lx = r.x;
                    if *current {
                        fill_rect_rgb(canvas, lx, ty + g.px(1.0), g.px(6.0), g.px(12.0), t.accent);
                        lx += g.px(12.0);
                    }
                    let sw = measure_text(px, state, *current);
                    text(
                        canvas,
                        r.right().saturating_sub(sw),
                        ty,
                        px,
                        state,
                        sw,
                        *current,
                        ink,
                    );
                    text(
                        canvas,
                        lx,
                        ty,
                        px,
                        label,
                        r.right().saturating_sub(lx + sw + g.px(8.0)),
                        *current,
                        ink,
                    );
                }
                if shown < lay.chapters.len() {
                    let px = g.pxf(12.0);
                    text(
                        canvas,
                        inner.x,
                        lay.rows_y + shown as u32 * lay.row_h + g.px(6.0),
                        px,
                        &format!("and {} more", lay.chapters.len() - shown),
                        inner.w,
                        false,
                        MUTED,
                    );
                }
            }
            Entry::Book(card) => {
                widgets::draw_section_header(
                    canvas,
                    inner.x,
                    inner.y,
                    inner.w,
                    inner.h,
                    "File",
                    g.pxf(15.0),
                    t,
                );
                let places = gideon_core::BookPlaces::load(&self.books_dir);
                let Some(book) = card.books.first() else {
                    return;
                };
                let progress = match places.get(&book.relative_path) {
                    Some(p) if p.is_finished() => "finished".to_string(),
                    Some(p) if p.chapters > 0 => format!(
                        "chapter {} of {}",
                        (p.chapter + 1).min(p.chapters),
                        p.chapters
                    ),
                    Some(_) => "opened".to_string(),
                    None => "not started".to_string(),
                };
                let rows = [
                    ("Progress", progress),
                    ("Format", book.format.to_uppercase()),
                    ("Size", human_size(book.size)),
                    ("File", book.relative_path.clone()),
                ];
                for (i, (k, v)) in rows.iter().enumerate() {
                    let r = Rect::new(
                        inner.x,
                        lay.rows_y + i as u32 * lay.row_h,
                        inner.w,
                        lay.row_h,
                    );
                    fill_rect_rgb(canvas, r.x, r.bottom() - 1, r.w, 1, [0xE6, 0xE6, 0xE6]);
                    let px = g.pxf(12.5);
                    let ty = r.y + (r.h.saturating_sub(px as u32)) / 2;
                    let kw = measure_text(px, k, true);
                    text(canvas, r.x, ty, px, k, kw, true, BLACK);
                    let vx = r.x + kw + g.px(12.0);
                    let vw = measure_text(px, v, false).min(r.right().saturating_sub(vx));
                    text(
                        canvas,
                        r.right().saturating_sub(vw),
                        ty,
                        px,
                        v,
                        vw,
                        false,
                        BLACK,
                    );
                }
            }
        }
    }

    /// The context menu: the Kobo long-press sheet, floating at the pointer.
    fn draw_desk_menu(&self, frame: &mut RgbPage, g: &Geom, menu: &Menu) {
        let t = self.desk_theme();
        let r = menu.rect;
        // A short drop shadow, so it reads as lying over the window.
        for i in 1..=g.px(6.0) {
            let v = 0xFF - (0x30 * (g.px(6.0) + 1 - i) / (g.px(6.0) + 1)) as u8;
            let dim = |p: [u8; 3]| p.map(|c| (c as u32 * v as u32 / 255) as u8);
            for (x, y, w, h) in [
                (r.x + i, r.bottom() + i - 1, r.w, 1),
                (r.right() + i - 1, r.y + i, 1, r.h),
            ] {
                for yy in y..(y + h).min(frame.height) {
                    for xx in x..(x + w).min(frame.width) {
                        let idx = ((yy * frame.width + xx) * 3) as usize;
                        let p = [
                            frame.pixels[idx],
                            frame.pixels[idx + 1],
                            frame.pixels[idx + 2],
                        ];
                        frame.pixels[idx..idx + 3].copy_from_slice(&dim(p));
                    }
                }
            }
        }
        let rows: Vec<widgets::SheetRow> = menu
            .rows
            .iter()
            .map(|(label, value, _)| widgets::SheetRow {
                label,
                value,
                dismiss: false,
            })
            .collect();
        let px = menu_text_px(g);
        widgets::draw_sheet(frame, r.x, r.y, r.w, r.h, &menu.title, &rows, px, &t);
        stroke_rect_color(frame, r, 1, BLACK);
        if let Some(hot) = menu.hot {
            let row = menu_row_rect(menu, g, hot);
            fill_rect_rgb(frame, row.x, row.y, row.w, row.h, t.accent_wash());
            fill_rect_rgb(frame, row.x, row.y, g.px(4.0), row.h, t.accent);
            let pad = (px * 0.5) as u32;
            let (label, value, _) = &menu.rows[hot];
            let ty = row.y + (row.h.saturating_sub(px as u32)) / 2;
            text(
                frame,
                row.x + pad,
                ty,
                px * 0.85,
                label,
                row.w.saturating_sub(pad * 2),
                true,
                BLACK,
            );
            if !value.is_empty() {
                let vw = measure_text(px * 0.85, value, false);
                text(
                    frame,
                    row.right().saturating_sub(pad + vw),
                    ty,
                    px * 0.85,
                    value,
                    vw,
                    false,
                    BLACK,
                );
            }
        }
    }

    // --- input ----------------------------------------------------------

    /// Route one event: the shell's own parts and the desktop Library are
    /// handled here; anything for a Kobo screen in the content area is
    /// passed on in its coordinates.
    pub(super) fn desk_event(&mut self, event: UiEvent) -> Routed {
        let Some(g) = self.desk_geom() else {
            return Routed::Pass(event);
        };
        if matches!(
            event,
            UiEvent::Tap { .. } | UiEvent::Key { .. } | UiEvent::ContextClick { .. }
        ) {
            if let Some(desk) = self.desk.as_mut() {
                desk.notice = None;
            }
        }
        // Where a menu standing in for a Kobo sheet will open.
        let pressed = match event {
            UiEvent::Tap { x, y }
            | UiEvent::LongPress { x, y }
            | UiEvent::ContextClick { x, y }
            | UiEvent::Swipe { x1: x, y1: y, .. } => Some((x, y)),
            _ => None,
        };
        if let (Some(at), Some(desk)) = (pressed, self.desk.as_mut()) {
            desk.last_press = Some(at);
        }
        let local = |x: u32, y: u32| -> Option<(u32, u32)> {
            g.content
                .contains(x, y)
                .then(|| (x - g.content.x, y - g.content.y))
        };
        if let Some(tab) = self.desk_prefs_open() {
            if let UiEvent::Resize { .. } = event {
                return Routed::Pass(event);
            }
            return Routed::Done(self.desk_prefs_event(&g, tab, event));
        }
        if self.desk_dialog_open() {
            if let UiEvent::Resize { .. } = event {
                return Routed::Pass(event);
            }
            return Routed::Done(self.desk_dialog_event(&g, event));
        }
        let clamp = |x: u32, y: u32| -> (u32, u32) {
            (
                x.clamp(g.content.x, g.content.right().saturating_sub(1)) - g.content.x,
                y.clamp(g.content.y, g.content.bottom().saturating_sub(1)) - g.content.y,
            )
        };
        match event {
            UiEvent::Tap { x, y } => {
                if self.desk.as_ref().is_some_and(|d| d.menu.is_some()) {
                    return Routed::Done(self.desk_tap_menu(x, y));
                }
                // A click anywhere but the toolbar takes the keyboard away
                // from the Library search (the toolbar decides for itself).
                if !g.toolbar.contains(x, y) && self.desk.as_ref().is_some_and(|d| d.searching) {
                    if let Some(desk) = self.desk.as_mut() {
                        desk.searching = false;
                    }
                    if let Err(e) = self.render_current(RefreshMode::Partial) {
                        return Routed::Done(Err(e));
                    }
                }
                if g.toolbar.contains(x, y) {
                    return Routed::Done(self.desk_tap_toolbar(&g, x, y));
                }
                if let Some(r) = self.desk_text_popover_rect(&g) {
                    return Routed::Done(self.desk_tap_text_popover(r, x, y));
                }
                if let Some(result) = self.desk_tap_sheet_popover(&g, x, y) {
                    return Routed::Done(result);
                }
                if g.sidebar.contains(x, y) {
                    return Routed::Done(self.desk_tap_sidebar(&g, x, y));
                }
                if g.columns > 0
                    && self.sheet.is_none()
                    && matches!(self.stack.last(), Some(Screen::BookReader { .. }))
                {
                    return Routed::Done(self.desk_book_tap(&g, x));
                }
                let Some((lx, ly)) = local(x, y) else {
                    return Routed::Done(Ok(Flow::Continue));
                };
                if self.desk_library_active() && self.sheet.is_none() {
                    return Routed::Done(self.desk_tap_library(&g, lx, ly));
                }
                if self.desk_today_active() && self.sheet.is_none() {
                    return Routed::Done(self.desk_tap_today(&g, lx, ly));
                }
                if self.sheet.is_none() {
                    if let Some(routed) = self.desk_discover_tap(lx, ly) {
                        return routed;
                    }
                }
                if self.sheet.is_none() && self.screen_has_nav() && ly >= self.layout.nav_top() {
                    return Routed::Done(Ok(Flow::Continue));
                }
                if self.sheet.is_none() {
                    if let Some(result) = self.desk_tap_entry(lx, ly) {
                        return Routed::Done(result);
                    }
                    // A scrolling list: the row under the pointer, on its page.
                    return match self.desk_list_point(lx, ly) {
                        Some((x, y)) => Routed::Pass(UiEvent::Tap { x, y }),
                        None => Routed::Done(Ok(Flow::Continue)),
                    };
                }
                Routed::Pass(UiEvent::Tap { x: lx, y: ly })
            }
            // A long press is a right-click in the Library (the Kobo's own
            // gesture for the same menu); elsewhere it goes to the screen.
            UiEvent::LongPress { x, y } => {
                if self.desk_library_active() && self.sheet.is_none() {
                    return Routed::Done(self.desk_context(&g, x, y));
                }
                self.desk_list_press(local(x, y))
            }
            UiEvent::Hold { x, y } => match local(x, y) {
                Some((lx, ly)) if !self.desk_library_active() => {
                    Routed::Pass(UiEvent::Hold { x: lx, y: ly })
                }
                _ => Routed::Done(Ok(Flow::Continue)),
            },
            UiEvent::Drag { x0, y0, x1, y1 } | UiEvent::Swipe { x0, y0, x1, y1 } => {
                if let Some(r) = self.desk_text_popover_rect(&g) {
                    let released = matches!(event, UiEvent::Swipe { .. });
                    return Routed::Done(self.desk_drag_text_popover(r, x0, y0, x1, released));
                }
                if local(x0, y0).is_none() || self.desk_library_active() {
                    return Routed::Done(Ok(Flow::Continue));
                }
                let (a, b) = clamp(x0, y0);
                let (c, d) = clamp(x1, y1);
                Routed::Pass(match event {
                    UiEvent::Drag { .. } => UiEvent::Drag {
                        x0: a,
                        y0: b,
                        x1: c,
                        y1: d,
                    },
                    _ => UiEvent::Swipe {
                        x0: a,
                        y0: b,
                        x1: c,
                        y1: d,
                    },
                })
            }
            UiEvent::ContextClick { x, y } => {
                if self.desk.as_ref().is_some_and(|d| d.menu.is_some()) {
                    return Routed::Done(self.desk_close_menu());
                }
                if self.desk_library_active() && self.sheet.is_none() {
                    return Routed::Done(self.desk_context(&g, x, y));
                }
                // On a Kobo screen a right-click is its long press.
                self.desk_list_press(local(x, y))
            }
            UiEvent::Hover { x, y } => Routed::Done(self.desk_hover(&g, x, y)),
            UiEvent::Appearance { dark } => Routed::Done(self.desk_system_appearance(dark)),
            UiEvent::Scroll { x, y, dy } => Routed::Done(self.desk_scroll_by(&g, x, y, dy)),
            UiEvent::Key { key, mods } => Routed::Done(self.desk_key(key, mods)),
            UiEvent::Text { ch } => Routed::Done(self.desk_text(ch)),
            UiEvent::Imported { manga, books } => Routed::Done(self.desk_imported(manga, books)),
            other => Routed::Pass(other),
        }
    }

    /// Go to a sidebar destination.
    pub(super) fn desk_goto(&mut self, dest: Dest) -> Result<Flow> {
        if let Some(desk) = self.desk.as_mut() {
            desk.menu = None;
            desk.searching = false;
            desk.filter.clear();
            desk.hover = None;
        }
        self.sheet = None;
        match dest {
            Dest::Today => self.goto_root(Screen::Stats)?,
            Dest::Manga => self.open_library_tab(LibraryTab::Manga)?,
            Dest::Books => self.open_library_tab(LibraryTab::Books)?,
            Dest::Discover => self.goto_root(Screen::Home)?,
            // Settings are the Preferences pane here, over whatever is open.
            Dest::Settings => return self.desk_open_prefs(0),
        }
        // The counts stay current without a scan per repaint.
        let before = self.desk.as_ref().map(|d| d.counts);
        self.desk_refresh_counts();
        if self.desk.as_ref().map(|d| d.counts) != before {
            self.render_current(RefreshMode::Partial)?;
        }
        Ok(Flow::Continue)
    }

    fn desk_tap_sidebar(&mut self, g: &Geom, x: u32, y: u32) -> Result<Flow> {
        let hit = self
            .desk_sidebar_layout(g)
            .into_iter()
            .find(|(_, r)| r.contains(x, y))
            .map(|(h, _)| h);
        match hit {
            Some(Hot::Dest(dest)) => self.desk_goto(dest),
            Some(Hot::Source(i)) => {
                let Some(source) = self.desk_sources().get(i).cloned() else {
                    return Ok(Flow::Continue);
                };
                // A source's listings, as Discover's source strip opens them.
                self.sheet = None;
                self.stack.truncate(1);
                self.stack[0] = Screen::Home;
                self.push(Screen::Listings { source })?;
                Ok(Flow::Continue)
            }
            Some(Hot::Profile) => self.desk_open_profiles(g),
            _ => Ok(Flow::Continue),
        }
    }

    fn desk_tap_toolbar(&mut self, g: &Geom, x: u32, y: u32) -> Result<Flow> {
        let hit = self
            .desk_toolbar_layout(g)
            .into_iter()
            .find(|(_, r)| r.contains(x, y))
            .map(|(t, _)| t);
        let Some(tool) = hit else {
            // Anywhere else on the bar ends typing into the search.
            if self.desk.as_ref().is_some_and(|d| d.searching) {
                if let Some(desk) = self.desk.as_mut() {
                    desk.searching = false;
                }
                self.render_current(RefreshMode::Partial)?;
            }
            return Ok(Flow::Continue);
        };
        match tool {
            Tool::ToggleSidebar => self.desk_toggle_sidebar(),
            Tool::Back => self.desk_back(),
            Tool::TextSettings => self.desk_book_text_settings(),
            Tool::List => self.desk_set_view(View::List),
            Tool::Grid => self.desk_set_view(View::Grid),
            Tool::Sort => {
                if let Some(desk) = self.desk.as_mut() {
                    desk.sort = desk.sort.next();
                    desk.manga_scroll = 0;
                    desk.book_scroll = 0;
                }
                self.render_current(RefreshMode::Partial)?;
                Ok(Flow::Continue)
            }
            Tool::ChapterSort => {
                self.cycle_chapter_sort_quiet();
                self.desk_set_list_scroll(0);
                self.render_current(RefreshMode::Partial)?;
                Ok(Flow::Continue)
            }
            Tool::Sends => self.desk_open_sends(g),
            Tool::Search => {
                // The caret goes where the click was, as in any Mac field.
                if let Some((_, r)) = self
                    .desk_toolbar_layout(g)
                    .into_iter()
                    .find(|(t, _)| *t == Tool::Search)
                {
                    let px = g.pxf(12.0);
                    let lx = r.x + g.px(8.0) + g.px(9.0) + g.px(7.0);
                    let kw = measure_text(g.pxf(11.0), "\u{2318}F", false);
                    let room = r.w.saturating_sub(g.px(24.0) + kw);
                    self.desk_click_filter(px, room, x.saturating_sub(lx));
                }
                self.render_current(RefreshMode::Partial)?;
                Ok(Flow::Continue)
            }
        }
    }

    fn desk_toggle_sidebar(&mut self) -> Result<Flow> {
        if let Some(desk) = self.desk.as_mut() {
            desk.sidebar_hidden = !desk.sidebar_hidden;
        }
        // The content area changed size: every screen lays out again.
        self.rebuild_layout();
        for index in 0..self.stack.len() {
            self.reflow_book_pages(index);
        }
        self.render_current(RefreshMode::Full)?;
        Ok(Flow::Continue)
    }

    fn desk_set_view(&mut self, view: View) -> Result<Flow> {
        if self.desk_view() != view {
            let mut settings = self.load_settings();
            settings.library_view = match view {
                View::List => "list",
                View::Grid => "shelf",
            }
            .to_string();
            self.save_settings(&settings);
            self.desk_reveal_selection();
            self.render_current(RefreshMode::Full)?;
        }
        Ok(Flow::Continue)
    }

    fn desk_toggle_inspector(&mut self) -> Result<Flow> {
        let Some(g) = self.desk_geom() else {
            return Ok(Flow::Continue);
        };
        if let Some(desk) = self.desk.as_mut() {
            if g.mode == SidebarMode::Full {
                desk.inspector = !desk.inspector;
            } else {
                desk.overlay_open = !desk.overlay_open;
            }
        }
        self.desk_reveal_selection();
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }

    /// Back: close the menu, the sheet, the search, the overlaid inspector,
    /// or the pushed screen, in that order. Never quits.
    pub(super) fn desk_back(&mut self) -> Result<Flow> {
        if self.desk.as_ref().is_some_and(|d| d.menu.is_some()) {
            return self.desk_close_menu();
        }
        if self.sheet.is_some() {
            self.sheet = None;
            self.selection = None;
            self.render_current(RefreshMode::Partial)?;
            return Ok(Flow::Continue);
        }
        let library = self.desk_library_active();
        let overlay = self
            .desk_geom()
            .is_some_and(|g| g.mode != SidebarMode::Full);
        if let Some(desk) = self.desk.as_mut() {
            if library && (desk.searching || !desk.filter.is_empty()) {
                desk.searching = false;
                desk.filter.clear();
                return self
                    .render_current(RefreshMode::Partial)
                    .map(|_| Flow::Continue);
            }
            if library && overlay && desk.overlay_open {
                desk.overlay_open = false;
                return self
                    .render_current(RefreshMode::Partial)
                    .map(|_| Flow::Continue);
            }
        }
        if matches!(self.screen(), Screen::BookReader { .. }) {
            return self.close_book();
        }
        if self.stack.len() > 1 {
            let left = self.screen().clone();
            if let Some(desk) = self.desk.as_mut() {
                desk.forward.push(left);
            }
        }
        self.pop()
    }

    /// ⌘]: back to the screen Back just left.
    pub(super) fn desk_forward(&mut self) -> Result<Flow> {
        let Some(screen) = self.desk.as_mut().and_then(|d| d.forward.pop()) else {
            return Ok(Flow::Continue);
        };
        if let Some(desk) = self.desk.as_mut() {
            desk.going_forward = true;
        }
        let pushed = self.push(screen);
        if let Some(desk) = self.desk.as_mut() {
            desk.going_forward = false;
        }
        pushed?;
        Ok(Flow::Continue)
    }

    fn desk_tap_library(&mut self, g: &Geom, x: u32, y: u32) -> Result<Flow> {
        let entries = self.desk_entries();
        let lib = self.desk_library_geom(g);
        if let Some(pane) = lib.inspector {
            if pane.contains(x, y) {
                return self.desk_tap_inspector(g, pane, &entries, x, y);
            }
        }
        let items = Items::new(self.desk_view(), lib.list, entries.len(), g);
        let scroll = self.desk_scroll().min(items.max_scroll());
        let Some(i) = items.hit(x, y, scroll) else {
            return Ok(Flow::Continue);
        };
        let key = entries[i].key();
        let now = Instant::now();
        let double = self.desk.as_ref().is_some_and(|d| {
            d.last_click
                .as_ref()
                .is_some_and(|(at, k)| *k == key && now.duration_since(*at) < DOUBLE_CLICK)
        });
        if let Some(desk) = self.desk.as_mut() {
            desk.last_click = if double {
                None
            } else {
                Some((now, key.clone()))
            };
            desk.searching = false;
            desk.overlay_open = true;
        }
        self.desk_set_selected(Some(key));
        if double {
            return self.desk_open(&entries[i]);
        }
        self.desk_reveal_selection();
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }

    fn desk_tap_inspector(
        &mut self,
        g: &Geom,
        pane: Rect,
        entries: &[Entry],
        x: u32,
        y: u32,
    ) -> Result<Flow> {
        let Some(sel) = self.desk_selected_index(entries) else {
            return Ok(Flow::Continue);
        };
        let entry = entries[sel].clone();
        let lay = self.desk_inspector_layout(pane, &entry, g);
        if let Some((_, _, _, action)) = lay.buttons.iter().find(|(r, ..)| r.contains(x, y)) {
            return match (action.clone(), &entry) {
                (Button::Continue, _) => self.desk_open(&entry),
                (Button::AllChapters, Entry::Series(card)) => self.desk_open_chapters(card),
                (Button::BookAction(label), Entry::Book(card)) => match card.books.first() {
                    Some(book) => self.book_file_action(book.clone(), Some(&label)),
                    None => Ok(Flow::Continue),
                },
                _ => Ok(Flow::Continue),
            };
        }
        // A chapter row reads that chapter (and on, as the Kobo's chapter
        // list does).
        if let Entry::Series(card) = &entry {
            if y >= lay.rows_y {
                let row = ((y - lay.rows_y) / lay.row_h.max(1)) as usize;
                if let Some((.., index)) = lay.chapters.get(row) {
                    let room = pane.bottom().saturating_sub(lay.rows_y);
                    let fits = (room / lay.row_h.max(1)) as usize;
                    let shown = if lay.chapters.len() > fits {
                        fits.saturating_sub(1)
                    } else {
                        lay.chapters.len()
                    };
                    if row < shown {
                        let chapter = &card.chapters[*index];
                        if !chapter.path.exists() {
                            return self.read_cloud_chapter(&chapter.relative_path);
                        }
                        return self.read_downloaded_chain(&card.chapters, *index);
                    }
                }
            }
        }
        Ok(Flow::Continue)
    }

    /// Open an entry: a series resumes in the reader; an EPUB opens in the
    /// book reader; anything else raises its sheet.
    fn desk_open(&mut self, entry: &Entry) -> Result<Flow> {
        if let Some(desk) = self.desk.as_mut() {
            desk.menu = None;
            desk.hover = None;
        }
        match entry {
            Entry::Series(card) => self.open_series_card(card),
            Entry::Book(card) => {
                let Some(book) = card.books.first().cloned() else {
                    return Ok(Flow::Continue);
                };
                if book.format == "epub" {
                    self.book_file_action(book, Some("Read"))
                } else {
                    // gideon does not read it: a menu at the item, led by
                    // opening it in the Mac's own app.
                    self.desk_open_book_file(entry)
                }
            }
        }
    }

    /// A series' chapter list (the long-press sheet's first row).
    pub(super) fn desk_open_chapters(&mut self, card: &SeriesCard) -> Result<Flow> {
        if self.is_cloud_card(card) {
            return self.open_cloud_chapters(card);
        }
        let (sheet_entry, series_dir, read_key) = self.series_sheet_parts(card);
        self.tap_book_sheet(0, sheet_entry, series_dir, read_key)
    }

    /// What the Kobo's long-press sheet acts on for a series: the chapter a
    /// tap would open, its series directory, and the most recently read
    /// chapter (for "mark as unread").
    fn series_sheet_parts(&self, card: &SeriesCard) -> (LibraryEntry, String, Option<String>) {
        let (entry, read_key) = self.with_progress(|_, store| {
            (
                card.resume_chapter(store).clone(),
                card.latest_read(store).map(|c| c.relative_path.clone()),
            )
        });
        let series_dir = entry
            .relative_path
            .split('/')
            .next()
            .unwrap_or(&entry.relative_path)
            .to_string();
        (entry, series_dir, read_key)
    }

    /// The context menu's rows for an entry: Open, then exactly the rows of
    /// the Kobo long-press sheet (less its Close: the menu closes by itself).
    pub(super) fn desk_menu_rows(&self, entry: &Entry) -> Vec<(String, String, MenuAction)> {
        let mut rows = vec![("Open".to_string(), "\u{21B5}".to_string(), MenuAction::Open)];
        match entry {
            Entry::Series(card) => {
                // The Kobo sheet's own rows, from the Kobo sheet's own code.
                let (_, _, read_key) = self.series_sheet_parts(card);
                for (i, (label, value, dismiss)) in
                    book_sheet_rows(read_key.as_deref()).into_iter().enumerate()
                {
                    // Past the first two, the rows delete files.
                    let applies = i < 2 || !self.is_cloud_card(card);
                    if !dismiss && applies {
                        rows.push((label, value, MenuAction::SeriesSheet(i)));
                    }
                }
            }
            Entry::Book(card) => {
                if let Some(book) = card.books.first() {
                    for (label, value, dismiss) in book_file_rows(book, self.book_finished(book)) {
                        // "Read" is Open for a book.
                        if dismiss || label == "Read" {
                            continue;
                        }
                        rows.push((label.clone(), value, MenuAction::Book(label)));
                    }
                }
            }
        }
        rows.extend(self.desk_extra_rows(entry));
        rows
    }

    /// A right-click (or long press) on the Library: select the item under
    /// the pointer and open its menu there.
    fn desk_context(&mut self, g: &Geom, x: u32, y: u32) -> Result<Flow> {
        let Some((lx, ly)) = g
            .content
            .contains(x, y)
            .then(|| (x - g.content.x, y - g.content.y))
        else {
            return Ok(Flow::Continue);
        };
        let entries = self.desk_entries();
        let lib = self.desk_library_geom(g);
        if lib.inspector.is_some_and(|p| p.contains(lx, ly)) {
            return Ok(Flow::Continue);
        }
        let items = Items::new(self.desk_view(), lib.list, entries.len(), g);
        let scroll = self.desk_scroll().min(items.max_scroll());
        let Some(i) = items.hit(lx, ly, scroll) else {
            return Ok(Flow::Continue);
        };
        let entry = entries[i].clone();
        self.desk_set_selected(Some(entry.key()));
        let rows = self.desk_menu_rows(&entry);
        let rect = menu_rect(g, x, y, &entry.title(), &rows);
        if let Some(desk) = self.desk.as_mut() {
            desk.menu = Some(Menu {
                key: entry.key(),
                title: entry.title(),
                rows,
                rect,
                hot: None,
            });
            desk.searching = false;
        }
        // The menu lies over a list that has not moved.
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }

    fn desk_close_menu(&mut self) -> Result<Flow> {
        if let Some(desk) = self.desk.as_mut() {
            desk.menu = None;
        }
        let selected = self.selection.is_some();
        self.desk_menu_dismissed();
        // A selection the menu was about is cleared from the page under it.
        let mode = if selected && self.selection.is_none() {
            RefreshMode::Full
        } else {
            RefreshMode::Partial
        };
        self.render_current(mode)?;
        Ok(Flow::Continue)
    }

    fn desk_tap_menu(&mut self, x: u32, y: u32) -> Result<Flow> {
        let Some(menu) = self.desk.as_ref().and_then(|d| d.menu.clone()) else {
            return Ok(Flow::Continue);
        };
        let Some(g) = self.desk_geom() else {
            return Ok(Flow::Continue);
        };
        let row = (0..menu.rows.len()).find(|&i| menu_row_rect(&menu, &g, i).contains(x, y));
        match row {
            Some(i) => self.desk_menu_activate(&menu, i),
            // A click outside closes it, and does nothing else.
            None => self.desk_close_menu(),
        }
    }

    /// Carry out menu row `i`, through the same code the Kobo sheet runs.
    pub(super) fn desk_menu_activate(&mut self, menu: &Menu, i: usize) -> Result<Flow> {
        // What the row leads to (a delete to confirm) opens at the row.
        let row = self.desk_geom().map(|g| menu_row_rect(menu, &g, i));
        if let Some(desk) = self.desk.as_mut() {
            desk.menu = None;
            if let Some(row) = row.filter(|r| !r.is_empty()) {
                desk.last_press = Some((row.x, row.y));
            }
        }
        let Some((_, _, action)) = menu.rows.get(i).cloned() else {
            return self
                .render_current(RefreshMode::Partial)
                .map(|_| Flow::Continue);
        };
        if let Some(result) = self.desk_window_menu_action(&action) {
            return result;
        }
        if let Some(result) = self.desk_sheet_menu_action(&action) {
            return result;
        }
        let Some(entry) = self
            .desk_entries()
            .into_iter()
            .find(|e| e.key() == menu.key)
        else {
            return self
                .render_current(RefreshMode::Partial)
                .map(|_| Flow::Continue);
        };
        match (action, &entry) {
            (MenuAction::Open, _) => self.desk_open(&entry),
            (MenuAction::SeriesSheet(0), Entry::Series(card)) => self.desk_open_chapters(card),
            (MenuAction::SeriesSheet(index), Entry::Series(card)) => {
                let (sheet_entry, series_dir, read_key) = self.series_sheet_parts(card);
                self.tap_book_sheet(index, sheet_entry, series_dir, read_key)
            }
            (MenuAction::Book(label), Entry::Book(card)) => match card.books.first() {
                Some(book) => self.book_file_action(book.clone(), Some(&label)),
                None => Ok(Flow::Continue),
            },
            (MenuAction::ShowInFinder, _) => self.desk_show_in_finder(&entry),
            (MenuAction::OpenFile, _) => self.desk_open_file(&entry),
            (MenuAction::MarkSeriesRead, Entry::Series(card)) => self.desk_mark_series_read(card),
            (MenuAction::DownloadNext(n), Entry::Series(card)) => self.desk_download_next(card, n),
            _ => self
                .render_current(RefreshMode::Partial)
                .map(|_| Flow::Continue),
        }
    }

    /// What is under the pointer, for the hover tint.
    fn desk_hot_at(&self, g: &Geom, x: u32, y: u32) -> Option<Hot> {
        if let Some(menu) = self.desk.as_ref().and_then(|d| d.menu.as_ref()) {
            return (0..menu.rows.len())
                .find(|&i| menu_row_rect(menu, g, i).contains(x, y))
                .map(Hot::MenuRow);
        }
        if g.toolbar.contains(x, y) {
            return self
                .desk_toolbar_layout(g)
                .into_iter()
                .find(|(_, r)| r.contains(x, y))
                .map(|(t, _)| Hot::Tool(t));
        }
        if g.sidebar.contains(x, y) {
            return self
                .desk_sidebar_layout(g)
                .into_iter()
                .find(|(_, r)| r.contains(x, y))
                .map(|(h, _)| h);
        }
        if self.desk_today_active() && self.sheet.is_none() && g.content.contains(x, y) {
            return self
                .desk_today_hit(g, x - g.content.x, y - g.content.y)
                .map(Hot::Today);
        }
        if !self.desk_library_active() || self.sheet.is_some() || !g.content.contains(x, y) {
            return None;
        }
        let (lx, ly) = (x - g.content.x, y - g.content.y);
        let entries = self.desk_entries();
        let lib = self.desk_library_geom(g);
        if let Some(pane) = lib.inspector {
            if pane.contains(lx, ly) {
                let sel = self.desk_selected_index(&entries)?;
                let lay = self.desk_inspector_layout(pane, &entries[sel], g);
                if let Some(i) = lay.buttons.iter().position(|(r, ..)| r.contains(lx, ly)) {
                    return Some(Hot::Button(i));
                }
                if matches!(entries[sel], Entry::Series(_)) && ly >= lay.rows_y {
                    let row = ((ly - lay.rows_y) / lay.row_h.max(1)) as usize;
                    let room = pane.bottom().saturating_sub(lay.rows_y);
                    let fits = (room / lay.row_h.max(1)) as usize;
                    let shown = if lay.chapters.len() > fits {
                        fits.saturating_sub(1)
                    } else {
                        lay.chapters.len()
                    };
                    return (row < shown).then_some(Hot::Chapter(row));
                }
                return None;
            }
        }
        let items = Items::new(self.desk_view(), lib.list, entries.len(), g);
        let scroll = self.desk_scroll().min(items.max_scroll());
        items.hit(lx, ly, scroll).map(Hot::Item)
    }

    fn desk_hover(&mut self, g: &Geom, x: u32, y: u32) -> Result<Flow> {
        let hot = self.desk_hot_at(g, x, y);
        let cursor = self.desk_cursor_at(g, x, y);
        self.desk_set_cursor(cursor);
        let changed = if let Some(desk) = self.desk.as_mut() {
            desk.pointer = Some((x, y));
            let was = desk.hover;
            desk.hover = hot;
            if let (Some(menu), Some(Hot::MenuRow(i))) = (desk.menu.as_mut(), hot) {
                menu.hot = Some(i);
            }
            was != hot
        } else {
            false
        };
        if changed {
            self.render_current(RefreshMode::Partial)?;
        }
        Ok(Flow::Continue)
    }

    fn desk_scroll_by(&mut self, g: &Geom, x: u32, y: u32, dy: i32) -> Result<Flow> {
        if self.desk.as_ref().is_some_and(|d| d.menu.is_some()) {
            return Ok(Flow::Continue);
        }
        if self.desk_library_active() && self.sheet.is_none() {
            let entries = self.desk_entries();
            let items = self.desk_items(g, entries.len());
            let now = self.desk_scroll().min(items.max_scroll());
            let next = (now as i64 + dy as i64).clamp(0, items.max_scroll() as i64) as u32;
            if next != now {
                self.desk_set_scroll(next);
                // The rows under a still pointer moved: so did the hover.
                let hot = self.desk_hot_at(g, x, y);
                if let Some(desk) = self.desk.as_mut() {
                    desk.hover = hot;
                }
                self.render_current(RefreshMode::Partial)?;
            }
            return Ok(Flow::Continue);
        }
        // Today fits the window; nothing to scroll or page.
        if self.desk_today_active() {
            return Ok(Flow::Continue);
        }
        if !g.content.contains(x, y) || self.sheet.is_some() {
            return Ok(Flow::Continue);
        }
        // The long lists scroll, by the pixel, and so does Discover.
        if self.desk_list_rows().is_some() {
            return self.desk_scroll_list(dy);
        }
        if let Some(result) = self.desk_discover_scroll_by(dy) {
            return result;
        }
        // Any other Kobo screen that pages: half a content area of travel
        // turns one page, so a flick does not race through them.
        let step = (self.layout.height / 2).max(1) as i32;
        let mut flips: i64 = 0;
        if let Some(desk) = self.desk.as_mut() {
            desk.scroll_carry = desk.scroll_carry.saturating_add(dy);
            while desk.scroll_carry >= step {
                desk.scroll_carry -= step;
                flips += 1;
            }
            while desk.scroll_carry <= -step {
                desk.scroll_carry += step;
                flips -= 1;
            }
        }
        if flips != 0 {
            self.flip_page(flips.signum())?;
        }
        Ok(Flow::Continue)
    }

    /// Scroll so the selection is in view.
    fn desk_reveal_selection(&mut self) {
        let Some(g) = self.desk_geom() else {
            return;
        };
        let entries = self.desk_entries();
        let Some(i) = self.desk_selected_index(&entries) else {
            return;
        };
        let items = self.desk_items(&g, entries.len());
        let scroll = items.reveal(i, self.desk_scroll().min(items.max_scroll()));
        self.desk_set_scroll(scroll);
    }

    pub(super) fn desk_key(&mut self, key: DeskKey, mods: Mods) -> Result<Flow> {
        // An open menu has the keyboard.
        if let Some(menu) = self.desk.as_ref().and_then(|d| d.menu.clone()) {
            let n = menu.rows.len();
            let step = |hot: Option<usize>, down: bool| -> Option<usize> {
                if n == 0 {
                    return None;
                }
                Some(match (hot, down) {
                    (None, true) => 0,
                    (None, false) => n - 1,
                    (Some(i), true) => (i + 1).min(n - 1),
                    (Some(i), false) => i.saturating_sub(1),
                })
            };
            return match key {
                DeskKey::Escape => self.desk_close_menu(),
                DeskKey::Enter => match menu.hot {
                    Some(i) => self.desk_menu_activate(&menu, i),
                    None => self.desk_close_menu(),
                },
                DeskKey::Up | DeskKey::Down => {
                    let hot = step(menu.hot, key == DeskKey::Down);
                    if let Some(m) = self.desk.as_mut().and_then(|d| d.menu.as_mut()) {
                        m.hot = hot;
                    }
                    self.render_current(RefreshMode::Partial)?;
                    Ok(Flow::Continue)
                }
                _ => Ok(Flow::Continue),
            };
        }
        // A text field has the keyboard: it takes every key but the ⌘
        // shortcuts that are not its own (so letters, Space, the arrows
        // and the page keys never navigate while typing).
        if let Some(result) = self.desk_field_key(key, mods) {
            return result;
        }
        if mods.cmd {
            if let DeskKey::Char(c) = key {
                let c = c.to_ascii_lowercase();
                if let Some(dest) = Dest::from_shortcut(c) {
                    return self.desk_goto(dest);
                }
                match c {
                    'l' if self.desk_library_active() => return self.desk_set_view(View::List),
                    'g' if self.desk_library_active() => return self.desk_set_view(View::Grid),
                    'i' if self.desk_library_active() => return self.desk_toggle_inspector(),
                    's' if mods.alt => return self.desk_toggle_sidebar(),
                    // The menu bar's "Check for Updates…" (no shortcut of
                    // its own: this chord stands for the menu item).
                    'u' if mods == CHECK_UPDATES_MODS => {
                        self.check_updates()?;
                        return Ok(Flow::Continue);
                    }
                    '[' => return self.desk_back(),
                    ']' => return self.desk_forward(),
                    'f' => {
                        if !self.desk_library_active() {
                            let dest =
                                if matches!(self.stack.first(), Some(Screen::BookShelf { .. })) {
                                    Dest::Books
                                } else {
                                    Dest::Manga
                                };
                            self.desk_goto(dest)?;
                        }
                        // As in Finder: the search, its text selected.
                        self.desk_focus_filter();
                        if let Some(desk) = self.desk.as_mut() {
                            desk.field = Some((
                                field::FieldOwner::Filter,
                                field::Caret {
                                    pos: desk.filter.len(),
                                    anchor: Some(0),
                                },
                            ));
                        }
                        self.render_current(RefreshMode::Partial)?;
                        return Ok(Flow::Continue);
                    }
                    _ => return Ok(Flow::Continue),
                }
            }
            if key == DeskKey::Enter {
                // ⌘↵: continue reading, what Today's Continue card opens.
                return self.desk_resume();
            }
            return Ok(Flow::Continue);
        }
        // Return on Today resumes, as the Continue card's button says.
        if key == DeskKey::Enter && self.desk_today_active() && self.sheet.is_none() {
            return self.desk_resume();
        }
        // Typing on the Library with nothing focused starts a search with
        // that letter, as Finder's type-select does.
        if let DeskKey::Char(c) = key {
            if !mods.ctrl && self.desk_can_type_select() {
                return self.desk_text(c);
            }
        }
        if key == DeskKey::Escape {
            return self.desk_back();
        }
        if self.desk_library_active() && self.sheet.is_none() {
            return self.desk_library_key(key);
        }
        if self.sheet.is_none() {
            if let Some(result) = self.desk_list_key(key) {
                return result;
            }
            if let Some(result) = self.desk_discover_key(key) {
                return result;
            }
        }
        // A Kobo screen: page keys page, as a remote's do.
        match key.page_direction() {
            Some(forward) => {
                self.flip_page(if forward { 1 } else { -1 })?;
                Ok(Flow::Continue)
            }
            None => Ok(Flow::Continue),
        }
    }

    /// Arrows move the selection (by a row of the grid up and down), Home
    /// and End jump, Page Up and Down move a screenful, Enter opens.
    fn desk_library_key(&mut self, key: DeskKey) -> Result<Flow> {
        let Some(g) = self.desk_geom() else {
            return Ok(Flow::Continue);
        };
        let entries = self.desk_entries();
        let Some(current) = self.desk_selected_index(&entries) else {
            return Ok(Flow::Continue);
        };
        if key == DeskKey::Enter {
            let entry = entries[current].clone();
            return self.desk_open(&entry);
        }
        let items = self.desk_items(&g, entries.len());
        let cols = items.cols as i64;
        let page = ((items.area.h / (items.cell_h + items.gap_y).max(1)) as i64).max(1) * cols;
        let last = entries.len() as i64 - 1;
        let at = current as i64;
        let next = match key {
            DeskKey::Up => at - cols,
            DeskKey::Down => at + cols,
            DeskKey::Left if cols > 1 => at - 1,
            DeskKey::Right if cols > 1 => at + 1,
            DeskKey::Home => 0,
            DeskKey::End => last,
            DeskKey::PageUp => at - page,
            DeskKey::PageDown => at + page,
            _ => return Ok(Flow::Continue),
        };
        let next = if (0..=last).contains(&next) {
            next
        } else if matches!(key, DeskKey::PageUp | DeskKey::PageDown) {
            next.clamp(0, last)
        } else {
            at
        };
        if next != at {
            self.desk_set_selected(Some(entries[next as usize].key()));
            self.desk_reveal_selection();
            self.render_current(RefreshMode::Partial)?;
        }
        Ok(Flow::Continue)
    }
}

/// A book's list row, in the series row's shape: the format where the
/// series has its age, the author where it has genres, how far in where it
/// has downloads.
fn book_row_text(card: &BookCard, places: &gideon_core::BookPlaces) -> SeriesRowText {
    let book = card.books.first();
    let place = book.and_then(|b| places.get(&b.relative_path));
    let (state, pct, finished) = match place {
        Some(p) if p.is_finished() => ("finished".to_string(), 1.0, true),
        Some(p) if p.chapters > 0 => {
            let pct = (p.chapter as f32 / p.chapters as f32).clamp(0.0, 1.0);
            (format!("{}%", (pct * 100.0).round() as u32), pct, false)
        }
        Some(_) => ("opened".to_string(), 0.0, false),
        None => ("new".to_string(), 0.0, false),
    };
    SeriesRowText {
        title: card.title.clone(),
        score: None,
        status: None,
        genres: card.author.clone().unwrap_or_default(),
        downloads: state,
        when: book.map(|b| b.format.to_uppercase()).unwrap_or_default(),
        read: String::new(),
        pct,
        next: String::new(),
        finished,
    }
}

/// The menu's text size: the sheet's, at desktop scale.
fn menu_text_px(g: &Geom) -> f32 {
    g.pxf(15.0)
}

fn menu_row_h(g: &Geom) -> u32 {
    g.px(30.0)
}

/// Where the context menu goes: at the pointer, flipped left or up when it
/// would run off the window.
fn menu_rect(g: &Geom, x: u32, y: u32, title: &str, rows: &[(String, String, MenuAction)]) -> Rect {
    let px = menu_text_px(g);
    let widest = rows
        .iter()
        .map(|(l, v, _)| {
            measure_text(px * 0.85, l, true) + measure_text(px * 0.85, v, false) + g.px(30.0)
        })
        .chain(std::iter::once(
            measure_text(px * 0.95, title, true) + g.px(40.0),
        ))
        .max()
        .unwrap_or(0);
    let w = widest.clamp(g.px(230.0), g.px(380.0)).min(g.width);
    let h = widgets::sheet_height(rows.len(), menu_row_h(g)).min(g.height);
    let x = if x + w > g.width {
        x.saturating_sub(w)
    } else {
        x
    };
    let y = if y + h > g.height {
        g.height.saturating_sub(h)
    } else {
        y
    };
    Rect::new(x, y, w, h)
}

/// Row `i` of a menu, as `draw_sheet` lays it out.
fn menu_row_rect(menu: &Menu, g: &Geom, i: usize) -> Rect {
    let n = menu.rows.len().max(1) as u32;
    let r = menu.rect;
    let row_h = (r.h.saturating_sub(r.h / (n + 1))) / n;
    let title_h = r.h.saturating_sub(row_h * n);
    let _ = g;
    Rect::new(
        r.x + 1,
        r.y + title_h + i as u32 * row_h + 1,
        r.w.saturating_sub(2),
        row_h.saturating_sub(1),
    )
}

/// A bell, in the toolbar icons' line style.
fn draw_bell(frame: &mut RgbPage, r: Rect, g: &Geom) {
    let s = g.px(16.0) as i32;
    let (x, y) = (
        (r.x + g.px(4.0)) as i32,
        (r.y + r.h.saturating_sub(s as u32) / 2 + g.px(2.0)) as i32,
    );
    let p = |a: i32, b: i32| (x + a * s / 16, y + b * s / 16);
    let line = |f: &mut RgbPage, a: (i32, i32), b: (i32, i32)| {
        stroke_line(f, a.0, a.1, b.0, b.1, g, BLACK)
    };
    line(frame, p(8, 1), p(8, 2));
    line(frame, p(5, 3), p(11, 3));
    line(frame, p(5, 3), p(4, 6));
    line(frame, p(11, 3), p(12, 6));
    line(frame, p(4, 6), p(4, 10));
    line(frame, p(12, 6), p(12, 10));
    line(frame, p(4, 10), p(2, 12));
    line(frame, p(12, 10), p(14, 12));
    line(frame, p(2, 12), p(14, 12));
    line(frame, p(6, 14), p(10, 14));
}

/// The hover tint: the accent at a twentieth, paler than the selection's
/// wash.
fn hover_tint(t: &widgets::Theme) -> [u8; 3] {
    t.accent
        .map(|c| (0xFF - ((0xFF - c as u32) * 5 / 100)) as u8)
}

fn darken(c: [u8; 3]) -> [u8; 3] {
    c.map(|v| (v as u32 * 85 / 100) as u8)
}

/// A line's thickness: 1.5 points, at least a pixel.
fn stroke(g: &Geom) -> u32 {
    g.px(1.5).max(1)
}

/// Draw `s` with its top-left at (`x`, `y`) in `color`, clipped to `max_w`
/// (ellipsised past it). Returns the width drawn. Text is rasterized by the
/// same text stack as every widget, then laid on in colour, so white text on
/// an accent button is possible where the widgets only ever draw black.
#[allow(clippy::too_many_arguments)]
fn text(
    canvas: &mut RgbPage,
    x: u32,
    y: u32,
    px: f32,
    s: &str,
    max_w: u32,
    bold: bool,
    color: [u8; 3],
) -> u32 {
    if s.is_empty() || max_w == 0 || px <= 0.0 {
        return 0;
    }
    let w = measure_text(px, s, bold).min(max_w);
    let h = (px * 1.5).ceil() as u32 + 2;
    let mut layer = GrayPage::new_white(w + 2, h);
    let drawn = draw_text(&mut layer, 0, 0, px, s, w + 1, bold);
    blend_ink(canvas, &layer, x, y, color);
    drawn
}

fn centered_text(canvas: &mut RgbPage, r: Rect, px: f32, s: &str, bold: bool, color: [u8; 3]) {
    let w = measure_text(px, s, bold).min(r.w);
    text(
        canvas,
        r.x + r.w.saturating_sub(w) / 2,
        r.y + r.h.saturating_sub(px as u32) / 2,
        px,
        s,
        r.w,
        bold,
        color,
    );
}

/// Lay a grayscale ink layer on the canvas in `color`, by coverage.
fn blend_ink(canvas: &mut RgbPage, layer: &GrayPage, ox: u32, oy: u32, color: [u8; 3]) {
    for ly in 0..layer.height {
        let y = oy + ly;
        if y >= canvas.height {
            break;
        }
        for lx in 0..layer.width {
            let x = ox + lx;
            if x >= canvas.width {
                break;
            }
            let g = layer.pixel(lx, ly) as u32;
            if g == 0xFF {
                continue;
            }
            let a = 255 - g;
            let idx = ((y * canvas.width + x) * 3) as usize;
            for (dst, ink) in canvas.pixels[idx..idx + 3].iter_mut().zip(color) {
                *dst = ((*dst as u32 * g + ink as u32 * a) / 255) as u8;
            }
        }
    }
}

fn stroke_rect(canvas: &mut RgbPage, r: Rect, g: &Geom, color: [u8; 3]) {
    stroke_rect_color(canvas, r, stroke(g).min(2), color);
}

fn stroke_rect_color(canvas: &mut RgbPage, r: Rect, t: u32, color: [u8; 3]) {
    if r.is_empty() {
        return;
    }
    let t = t.min(r.w / 2).min(r.h / 2).max(1);
    fill_rect_rgb(canvas, r.x, r.y, r.w, t, color);
    fill_rect_rgb(canvas, r.x, r.bottom().saturating_sub(t), r.w, t, color);
    fill_rect_rgb(canvas, r.x, r.y, t, r.h, color);
    fill_rect_rgb(canvas, r.right().saturating_sub(t), r.y, t, r.h, color);
}

/// A straight line `stroke` pixels thick.
#[allow(clippy::too_many_arguments)]
fn stroke_line(canvas: &mut RgbPage, x0: i32, y0: i32, x1: i32, y1: i32, g: &Geom, color: [u8; 3]) {
    let t = stroke(g) as i32;
    let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
    for i in 0..=steps {
        let x = x0 + (x1 - x0) * i / steps;
        let y = y0 + (y1 - y0) * i / steps;
        let (x, y) = ((x - t / 2).max(0) as u32, (y - t / 2).max(0) as u32);
        fill_rect_rgb(canvas, x, y, t as u32, t as u32, color);
    }
}

fn stroke_circle(canvas: &mut RgbPage, cx: u32, cy: u32, r: u32, g: &Geom, color: [u8; 3]) {
    let t = stroke(g);
    let n = (r * 8).max(16);
    for i in 0..n {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        let x = cx as f32 + a.cos() * r as f32 - t as f32 / 2.0;
        let y = cy as f32 + a.sin() * r as f32 - t as f32 / 2.0;
        fill_rect_rgb(canvas, x.max(0.0) as u32, y.max(0.0) as u32, t, t, color);
    }
}

/// The sidebar's line icons, in a `r`-sized square.
fn draw_dest_icon(canvas: &mut RgbPage, dest: Dest, r: Rect, g: &Geom) {
    let s = r.w;
    let (x, y) = (r.x as i32, r.y as i32);
    let sz = s as i32;
    match dest {
        Dest::Today => {
            stroke_rect(canvas, Rect::new(r.x, r.y + s / 6, s, s - s / 6), g, BLACK);
            fill_rect_rgb(canvas, r.x, r.y + s * 2 / 5, s, stroke(g), BLACK);
            stroke_line(canvas, x + sz / 3, y, x + sz / 3, y + sz / 4, g, BLACK);
            stroke_line(
                canvas,
                x + sz * 2 / 3,
                y,
                x + sz * 2 / 3,
                y + sz / 4,
                g,
                BLACK,
            );
        }
        Dest::Manga | Dest::Books => {
            let w = s / 5;
            stroke_rect(canvas, Rect::new(r.x, r.y + s / 8, w, s - s / 8), g, BLACK);
            stroke_rect(
                canvas,
                Rect::new(r.x + w + s / 12, r.y + s / 8, w, s - s / 8),
                g,
                BLACK,
            );
            stroke_line(
                canvas,
                x + sz * 3 / 5,
                y + sz / 5,
                x + sz * 4 / 5,
                y + sz / 8,
                g,
                BLACK,
            );
            stroke_line(
                canvas,
                x + sz * 4 / 5,
                y + sz / 8,
                x + sz,
                y + sz - 2,
                g,
                BLACK,
            );
            stroke_line(
                canvas,
                x + sz * 3 / 5,
                y + sz / 5,
                x + sz * 4 / 5,
                y + sz,
                g,
                BLACK,
            );
        }
        Dest::Discover => {
            stroke_circle(canvas, r.x + s * 2 / 5, r.y + s * 2 / 5, s / 3, g, BLACK);
            stroke_line(
                canvas,
                x + sz * 2 / 3,
                y + sz * 2 / 3,
                x + sz,
                y + sz,
                g,
                BLACK,
            );
        }
        Dest::Settings => {
            stroke_circle(canvas, r.x + s / 2, r.y + s / 2, s * 3 / 10, g, BLACK);
            for (dx, dy) in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
                let (cx, cy) = (x + sz / 2, y + sz / 2);
                stroke_line(
                    canvas,
                    cx + dx * sz * 3 / 10,
                    cy + dy * sz * 3 / 10,
                    cx + dx * sz / 2,
                    cy + dy * sz / 2,
                    g,
                    BLACK,
                );
            }
        }
    }
}

/// Fill `r` with `image`, scaled to cover it and cropped to its aspect.
/// When `dark`, the picture is drawn pre-flipped so the frame's dark mapping
/// restores it (see [`appearance`]).
fn blit_fill(dst: &mut RgbPage, image: &image::DynamicImage, r: Rect, dark: bool) {
    let filled = image.resize_to_fill(r.w, r.h, image::imageops::FilterType::Triangle);
    let mut rgb = filled.to_rgb8();
    appearance::protect_rgb(&mut rgb, dark);
    for row in 0..rgb.height().min(r.h) {
        let y = r.y + row;
        if y >= dst.height {
            break;
        }
        for col in 0..rgb.width().min(r.w) {
            let x = r.x + col;
            if x >= dst.width {
                break;
            }
            let idx = ((y * dst.width + x) * 3) as usize;
            dst.pixels[idx..idx + 3].copy_from_slice(&rgb.get_pixel(col, row).0);
        }
    }
}

/// Copy `src` onto `dst` at (`x`, `y`), which may lie partly outside it.
fn blit_clipped(dst: &mut RgbPage, src: &RgbPage, x: i64, y: i64) {
    for row in 0..src.height as i64 {
        let dy = y + row;
        if dy < 0 || dy >= dst.height as i64 {
            continue;
        }
        let x0 = x.max(0);
        let x1 = (x + src.width as i64).min(dst.width as i64);
        if x1 <= x0 {
            continue;
        }
        let sx = (x0 - x) as usize;
        let n = (x1 - x0) as usize;
        let s = (row as usize * src.width as usize + sx) * 3;
        let d = (dy as usize * dst.width as usize + x0 as usize) * 3;
        dst.pixels[d..d + n * 3].copy_from_slice(&src.pixels[s..s + n * 3]);
    }
}

/// The colour a cover-less title gets: one of a few muted shades, picked by
/// the title so it stays the same from run to run.
pub(super) fn placeholder_color(title: &str) -> [u8; 3] {
    const SHADES: [[u8; 3]; 6] = [
        [0x5E, 0x6E, 0x78],
        [0x7B, 0x5A, 0x50],
        [0x6B, 0x64, 0x70],
        [0x5A, 0x6E, 0x5C],
        [0x80, 0x6A, 0x4E],
        [0x4F, 0x5F, 0x80],
    ];
    // FNV-1a: stable across runs and platforms, unlike the std hasher.
    let mut h: u32 = 0x811C_9DC5;
    for b in title.bytes() {
        h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
    }
    SHADES[h as usize % SHADES.len()]
}

/// Whether `image` is one colour throughout (sampled on a grid).
fn is_flat(image: &image::DynamicImage) -> bool {
    let rgb = image.to_rgb8();
    let (w, h) = rgb.dimensions();
    let (mut lo, mut hi) = ([255u8; 3], [0u8; 3]);
    for sy in 0..12 {
        for sx in 0..12 {
            let p = rgb.get_pixel(sx * (w - 1) / 11, sy * (h - 1) / 11).0;
            for c in 0..3 {
                lo[c] = lo[c].min(p[c]);
                hi[c] = hi[c].max(p[c]);
            }
        }
    }
    (0..3).all(|c| hi[c] - lo[c] < 6)
}

/// A placeholder cover: the colour, a thin inner rule, and the title
/// wrapped in white near the top, as many lines as fit.
fn draw_cover_placeholder(page: &mut RgbPage, r: Rect, title: &str) {
    let color = placeholder_color(title);
    fill_rect_rgb(page, r.x, r.y, r.w, r.h, color);
    let inset = (r.w / 14).max(2);
    let rule = darken(color);
    stroke_rect_color(
        page,
        Rect::new(
            r.x + inset,
            r.y + inset,
            r.w.saturating_sub(inset * 2),
            r.h.saturating_sub(inset * 2),
        ),
        1,
        rule,
    );
    let px = (r.w as f32 / 7.0).clamp(7.0, 22.0);
    let max_w = r.w.saturating_sub(inset * 4);
    if max_w < 8 || r.h < px as u32 * 2 {
        return;
    }
    let line_h = (px * 1.25) as u32;
    let mut y = r.y + inset * 2;
    for line in wrap_text(px, title, max_w) {
        if y + line_h > r.bottom().saturating_sub(inset * 2) {
            break;
        }
        text(page, r.x + inset * 2, y, px, &line, max_w, true, WHITE);
        y += line_h;
    }
}

fn human_size(bytes: u64) -> String {
    let kb = bytes as f64 / 1024.0;
    if kb < 1024.0 {
        format!("{kb:.0} KB")
    } else {
        format!("{:.1} MB", kb / 1024.0)
    }
}

#[cfg(test)]
mod placeholder_tests {
    use super::*;

    #[test]
    fn a_cover_less_title_gets_a_stable_colour_and_its_title_in_white() {
        assert_eq!(
            placeholder_color("Sample Manga"),
            placeholder_color("Sample Manga")
        );
        let mut page = RgbPage::new_white(120, 180);
        let r = Rect::new(0, 0, 120, 180);
        draw_cover_placeholder(&mut page, r, "Sample Manga");
        let at = |x: u32, y: u32| {
            let i = ((y * page.width + x) * 3) as usize;
            [page.pixels[i], page.pixels[i + 1], page.pixels[i + 2]]
        };
        let color = placeholder_color("Sample Manga");
        assert_eq!(at(60, 170), color, "the block, below the title");
        let white_ink = (0..60)
            .flat_map(|y| (0..120).map(move |x| (x, y)))
            .filter(|&(x, y)| at(x, y) == WHITE)
            .count();
        assert!(
            white_ink > 20,
            "the title is drawn in white ({white_ink} px)"
        );
    }

    #[test]
    fn a_flat_first_page_is_not_a_cover() {
        let flat = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            60,
            90,
            image::Rgb([255, 255, 255]),
        ));
        assert!(is_flat(&flat));
        let mut busy = image::RgbImage::from_pixel(60, 90, image::Rgb([255, 255, 255]));
        for y in 30..60 {
            for x in 0..60 {
                busy.put_pixel(x, y, image::Rgb([20, 20, 20]));
            }
        }
        assert!(!is_flat(&image::DynamicImage::ImageRgb8(busy)));
    }
}
