//! The desktop layout, phase 2: the reader taking over the window, the
//! desktop Today, Preferences, and the backend items behind the menus.

use super::*;
use crate::ui::desk;
use crate::ui::desk::reader::ReaderGeom;
use gideon_device::{DeskKey, Mods};

const NOW: u64 = 1_773_489_600;

/// Alpha (two chapters of eight pages, the second open at page 2), Beta,
/// and a book.
fn library(root: &Path) -> PathBuf {
    let lib = root.join("Manga");
    make_cbz(&lib.join("Alpha/ch1.cbz"), 8);
    make_cbz(&lib.join("Alpha/ch2.cbz"), 8);
    make_cbz(&lib.join("Beta/ch1.cbz"), 3);
    let progress = serde_json::json!({
        "progress": {
            "Alpha/ch1.cbz": {"current_page": 7, "total_pages": 8, "last_read_at": NOW - 86_400},
            "Alpha/ch2.cbz": {"current_page": 2, "total_pages": 8, "last_read_at": NOW - 3_600},
            "Beta/ch1.cbz": {"current_page": 1, "total_pages": 3, "last_read_at": NOW - 7_200},
        },
        "last_opened": {"Alpha": "Alpha/ch2.cbz"}
    });
    std::fs::create_dir_all(lib.join(".gideon")).unwrap();
    std::fs::write(progress_path(&lib), progress.to_string()).unwrap();
    lib
}

type DeskApp = UiApp<MemoryDisplay, FakeInput, FakeGateway>;

fn desk_app(root: &Path, (w, h): (u32, u32), start: StartScreen) -> DeskApp {
    let lib = library(root);
    let mut app = UiApp::new(
        MemoryDisplay::new(w, h),
        FakeInput::new(vec![]),
        FakeGateway::default(),
        lib,
    )
    .with_books_dir(root.join("Books"))
    .with_settings_dir(root.join("settings"))
    .with_clock(|| NOW)
    .with_online_probe(Box::new(|| true))
    .with_start(start)
    .with_desktop_layout(true)
    .with_desktop_scale_factor(1.0);
    app.render_once().unwrap();
    app
}

fn key_event(key: DeskKey) -> UiEvent {
    UiEvent::Key {
        key,
        mods: Mods::default(),
    }
}

/// Press Enter on the Library's selection with `events` queued for the
/// reader it opens.
fn read_selection(app: &mut DeskApp, events: Vec<UiEvent>) {
    app.input = FakeInput::new(events);
    match app.desk_event(key_event(DeskKey::Enter)) {
        desk::Routed::Done(r) => {
            r.unwrap();
        }
        desk::Routed::Pass(e) => panic!("Enter is the Library's, got {e:?}"),
    }
}

fn store(app: &DeskApp) -> ProgressStore {
    ProgressStore::load(&progress_path(&app.library_dir)).unwrap()
}

#[test]
fn a_spread_needs_a_wide_landscape_window() {
    assert!(ReaderGeom::new(1440, 900, 1.0).spread);
    assert!(ReaderGeom::new(1280, 800, 1.0).spread);
    assert!(!ReaderGeom::new(900, 900, 1.0).spread, "square: one page");
    assert!(
        !ReaderGeom::new(1600, 1000, 2.0).spread,
        "800 points is too narrow at 2x"
    );
    assert!(ReaderGeom::new(2880, 1800, 2.0).spread);
}

#[test]
fn the_reader_takes_over_the_window_turns_pages_and_goes_back_with_the_selection_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), (1440, 900), StartScreen::Library);
    assert!(app.desk_library_active());
    let before = app.desk.as_ref().unwrap().manga_sel.clone();
    app.display_mut().flushes.clear();
    // Alpha resumes chapter 2 at page 3 (index 2): a spread lines up on
    // the pairs 1–2, 3–4, …, so it shows 2–3 (indices 1, 2). Two turns
    // forward show 4–5 then 6–7.
    read_selection(
        &mut app,
        vec![
            key_event(DeskKey::Right),
            key_event(DeskKey::Space),
            key_event(DeskKey::Escape),
        ],
    );
    let flushes = app.display().flushes.clone();
    assert_eq!(
        flushes.first(),
        Some(&RefreshMode::Full),
        "opening repaints all"
    );
    assert_eq!(
        &flushes[1..3],
        &[RefreshMode::Partial, RefreshMode::Partial],
        "page turns are partial"
    );
    assert_eq!(
        flushes.last(),
        Some(&RefreshMode::Full),
        "the Library returns"
    );
    let p = store(&app).get("Alpha/ch2.cbz").unwrap();
    assert_eq!(p.current_page, 5, "the view 6–7 starts at index 5");
    assert!(app.desk_library_active(), "back on the Library");
    assert_eq!(app.desk.as_ref().unwrap().manga_sel, before);
}

#[test]
fn a_square_window_reads_one_page_at_a_time() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), (900, 900), StartScreen::Library);
    read_selection(
        &mut app,
        vec![key_event(DeskKey::Right), key_event(DeskKey::Escape)],
    );
    assert_eq!(store(&app).get("Alpha/ch2.cbz").unwrap().current_page, 3);
}

#[test]
fn right_to_left_makes_left_the_next_page() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), (900, 900), StartScreen::Library);
    let mut prefs = desk::DeskPrefs::default();
    prefs.rtl_series.insert("Alpha".into(), true);
    prefs.save(app.settings_dir.as_deref());
    read_selection(
        &mut app,
        vec![
            key_event(DeskKey::Left),
            key_event(DeskKey::Left),
            key_event(DeskKey::Escape),
        ],
    );
    assert_eq!(store(&app).get("Alpha/ch2.cbz").unwrap().current_page, 4);
}

#[test]
fn cmd_bracket_goes_back_and_another_shortcut_runs_after_leaving() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), (1440, 900), StartScreen::Library);
    read_selection(
        &mut app,
        vec![UiEvent::Key {
            key: DeskKey::Char('['),
            mods: Mods::CMD,
        }],
    );
    assert!(app.desk_library_active());
    read_selection(
        &mut app,
        vec![UiEvent::Key {
            key: DeskKey::Char('1'),
            mods: Mods::CMD,
        }],
    );
    // The shortcut waits for the window: the main loop runs it next.
    assert_eq!(
        app.desk.as_ref().unwrap().pending_key,
        Some((DeskKey::Char('1'), Mods::CMD))
    );
}

#[test]
fn clicks_in_the_side_thirds_turn_and_the_middle_toggles_the_toolbars() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), (900, 900), StartScreen::Library);
    read_selection(
        &mut app,
        vec![
            UiEvent::Tap { x: 850, y: 450 },
            UiEvent::Tap { x: 50, y: 450 },
            UiEvent::Tap { x: 850, y: 450 },
            UiEvent::Tap { x: 850, y: 450 },
            UiEvent::Tap { x: 450, y: 450 },
            key_event(DeskKey::Escape),
        ],
    );
    // 2 → 3 → 2 → 3 → 4 (saved progress never rewinds, so the back turn
    // shows as the last forward one landing on 4, not 5).
    assert_eq!(store(&app).get("Alpha/ch2.cbz").unwrap().current_page, 4);
}

#[test]
fn the_wheel_turns_one_page_per_flick() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), (900, 900), StartScreen::Library);
    read_selection(
        &mut app,
        vec![
            UiEvent::Scroll {
                x: 450,
                y: 450,
                dy: 30,
            },
            UiEvent::Scroll {
                x: 450,
                y: 450,
                dy: 40,
            },
            // The rest of the same flick.
            UiEvent::Scroll {
                x: 450,
                y: 450,
                dy: 80,
            },
            key_event(DeskKey::Escape),
        ],
    );
    assert_eq!(store(&app).get("Alpha/ch2.cbz").unwrap().current_page, 3);
}

fn with_book(root: &Path) {
    let long: Vec<String> = (0..80)
        .map(|i| {
            format!(
                "Paragraph {i}: Billy Pilgrim has come unstuck in time, and so it goes, \
                 again and again, across every page of this chapter."
            )
        })
        .collect();
    let refs: Vec<&str> = long.iter().map(String::as_str).collect();
    super::library_tabs::make_epub_with(
        &root.join("Books/Kurt Vonnegut/book-0001.epub"),
        "Slaughterhouse-Five",
        "Kurt Vonnegut",
        &[("One", &refs)],
    );
}

fn book_page(app: &DeskApp) -> Option<usize> {
    app.stack.iter().rev().find_map(|s| match s {
        Screen::BookReader { page, .. } => Some(*page),
        _ => None,
    })
}

fn open_first_book(app: &mut DeskApp) {
    let _ = app.desk_event(UiEvent::Key {
        key: DeskKey::Char('3'),
        mods: Mods::CMD,
    });
    let _ = app.desk_event(key_event(DeskKey::Enter));
    assert!(book_page(app).is_some(), "the book opened");
}

#[test]
fn a_wide_window_reads_a_book_in_two_columns_and_turns_a_spread() {
    let tmp = tempfile::tempdir().unwrap();
    with_book(tmp.path());
    let mut app = desk_app(tmp.path(), (1440, 900), StartScreen::Library);
    let library_w = app.layout.width;
    open_first_book(&mut app);
    let g = app.desk_geom().unwrap();
    assert_eq!(g.columns, 2);
    assert_eq!(app.layout.width, g.content.w, "laid out for one column");
    assert!(g.content.w <= 560, "a column is a readable measure");
    app.display_mut().flushes.clear();
    let _ = app.desk_event(key_event(DeskKey::Right));
    assert_eq!(
        book_page(&app),
        Some(2),
        "one turn shows the next two pages"
    );
    assert_eq!(app.display().flushes, vec![RefreshMode::Partial]);
    let _ = app.desk_event(key_event(DeskKey::Left));
    assert_eq!(book_page(&app), Some(0));
    // A click in the right third turns; the middle does not close the book.
    let _ = app.desk_event(UiEvent::Tap { x: 1300, y: 400 });
    let _ = app.desk_event(UiEvent::Tap { x: 720, y: 400 });
    assert_eq!(book_page(&app), Some(2));
    // Esc closes the book; the Library is laid out for its own width again.
    let _ = app.desk_event(key_event(DeskKey::Escape));
    assert!(book_page(&app).is_none());
    assert_eq!(app.layout.width, library_w);
}

#[test]
fn a_square_window_reads_one_column_and_text_is_sized_in_points() {
    let tmp = tempfile::tempdir().unwrap();
    with_book(tmp.path());
    let mut app = desk_app(tmp.path(), (900, 900), StartScreen::Library);
    open_first_book(&mut app);
    assert_eq!(app.desk_geom().unwrap().columns, 1);
    let _ = app.desk_event(key_event(DeskKey::Right));
    assert_eq!(book_page(&app), Some(1));
    // 44 (the default) is 17 points: 17 px at 1x …
    let (px, ..) = app.book_page_metrics();
    assert!((px - 17.0).abs() < 0.01, "{px}");
    // … and 34 px on a Retina screen, the same physical size.
    let retina = desk_app(
        tempfile::tempdir().unwrap().path(),
        (1800, 1800),
        StartScreen::Library,
    )
    .with_desktop_scale_factor(2.0);
    let (px, ..) = retina.book_page_metrics();
    assert!((px - 34.0).abs() < 0.01, "{px}");
}

#[test]
fn aa_opens_the_text_settings_over_the_page() {
    let tmp = tempfile::tempdir().unwrap();
    with_book(tmp.path());
    let mut app = desk_app(tmp.path(), (1440, 900), StartScreen::Library);
    open_first_book(&mut app);
    let g = app.desk_geom().unwrap();
    let (_, aa) = app
        .desk_toolbar_layout(&g)
        .into_iter()
        .find(|(t, _)| *t == desk::Tool::TextSettings)
        .unwrap();
    let _ = app.desk_event(UiEvent::Tap {
        x: aa.x + 2,
        y: aa.y + 2,
    });
    assert!(matches!(app.sheet, Some(Sheet::BookText { .. })));
    let _ = app.desk_event(key_event(DeskKey::Escape));
    assert!(app.sheet.is_none());
    assert!(
        book_page(&app).is_some(),
        "Esc closed the sheet, not the book"
    );
}

#[test]
fn cmd_close_bracket_returns_to_where_back_came_from() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), (1280, 800), StartScreen::Library);
    let card = app
        .desk_entries()
        .into_iter()
        .find_map(|e| match e {
            desk::Entry::Series(c) => Some(c),
            _ => None,
        })
        .unwrap();
    app.desk_open_chapters(&card).unwrap();
    let chapters = std::mem::discriminant(app.screen());
    assert!(!app.desk_library_active());
    let cmd = |c| UiEvent::Key {
        key: DeskKey::Char(c),
        mods: Mods::CMD,
    };
    let _ = app.desk_event(cmd('['));
    assert!(app.desk_library_active());
    let _ = app.desk_event(cmd(']'));
    assert_eq!(
        std::mem::discriminant(app.screen()),
        chapters,
        "forward again"
    );
    // Nothing further forward: ⌘] does nothing.
    let _ = app.desk_event(cmd(']'));
    assert_eq!(std::mem::discriminant(app.screen()), chapters);
    // Going somewhere new forgets the forward history.
    let _ = app.desk_event(cmd('['));
    let _ = app.desk_event(cmd('4'));
    let _ = app.desk_event(cmd('2'));
    let _ = app.desk_event(cmd(']'));
    assert!(app.desk_library_active());
}

// --- Preferences ---

#[test]
fn cmd_comma_opens_preferences_without_the_kobo_only_settings() {
    use crate::ui::desk::prefs::{PrefAction, KOBO_ONLY, TABS};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), (1280, 800), StartScreen::Library);
    app.display_mut().flushes.clear();
    let _ = app.desk_event(UiEvent::Key {
        key: DeskKey::Char(','),
        mods: Mods::CMD,
    });
    assert_eq!(app.desk_prefs_open(), Some(0));
    assert_eq!(
        app.display().flushes,
        vec![RefreshMode::Partial],
        "over the window"
    );
    assert!(
        app.desk_library_active(),
        "the Library stays behind the pane"
    );
    let all: Vec<PrefAction> = (0..TABS.len())
        .flat_map(|t| app.desk_pref_rows(t))
        .map(|(.., a)| a)
        .collect();
    // By setting id: nothing that drives the panel, the radios or the
    // device's power is offered on a Mac.
    for hidden in [
        SettingAction::FullRefresh,
        SettingAction::RotateSpreads,
        SettingAction::IdleSuspend,
        SettingAction::WifiAutoConnect,
        SettingAction::OpenWifi,
        SettingAction::ColorBoost,
    ] {
        assert!(KOBO_ONLY.contains(&hidden));
        assert!(
            !all.contains(&PrefAction::Kobo(hidden)),
            "{hidden:?} is Kobo-only"
        );
    }
    // The shared ones are there, under their Kobo ids (the same stored
    // keys), with the desktop's own beside them.
    for shown in [
        SettingAction::ReaderFit,
        SettingAction::LibraryView,
        SettingAction::StatsView,
        SettingAction::Predownload,
        SettingAction::CleanupHours,
        SettingAction::StorageLimit,
        SettingAction::OpenStorage,
        SettingAction::OpenAccount,
        // The desktop's updater (a newer .dmg on launch) reads this one.
        SettingAction::AutoUpdate,
    ] {
        assert!(all.contains(&PrefAction::Kobo(shown)), "{shown:?}");
    }
    for own in [
        PrefAction::PageLayout,
        PrefAction::Direction,
        PrefAction::BookColumns,
        PrefAction::CheckNow,
    ] {
        assert!(all.contains(&own), "{own:?}");
    }
    // Esc closes it, and what it covered is repainted.
    app.display_mut().flushes.clear();
    let _ = app.desk_event(key_event(DeskKey::Escape));
    assert_eq!(app.desk_prefs_open(), None);
    assert_eq!(app.display().flushes, vec![RefreshMode::Full]);
    // The main window's shortcuts still work with it open.
    app.desk_open_prefs(1).unwrap();
    let _ = app.desk_event(UiEvent::Key {
        key: DeskKey::Char('4'),
        mods: Mods::CMD,
    });
    assert_eq!(app.desk_prefs_open(), None);
    assert!(matches!(app.screen(), Screen::Home));
}

#[test]
fn the_kobo_settings_screen_is_preferences_on_the_desktop() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), (1280, 800), StartScreen::Library);
    // Every way the Kobo reaches its Settings screen or quick sheet opens
    // Preferences instead, over where you were.
    app.goto_root(Screen::Settings).unwrap();
    assert_eq!(app.desk_prefs_open(), Some(0));
    assert!(!app.stack.iter().any(|s| matches!(s, Screen::Settings)));
    let _ = app.desk_event(key_event(DeskKey::Escape));
    app.open_quick_settings().unwrap();
    assert!(app.sheet.is_none(), "no quick-settings sheet");
    assert_eq!(app.desk_prefs_open(), Some(0));
}

#[test]
fn the_power_menu_is_unreachable_on_the_desktop() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), (1280, 800), StartScreen::Library);
    let _ = app.desk_event(UiEvent::Key {
        key: DeskKey::Char('4'),
        mods: Mods::CMD,
    });
    assert!(matches!(app.screen(), Screen::Home));
    // Where the Kobo's power symbol sits, top right of Discover.
    let g = app.desk_geom().unwrap();
    for (x, y) in [
        (g.content.right() - 5, g.content.y + 5),
        (g.content.right() - 30, g.content.y + 15),
    ] {
        if let desk::Routed::Pass(UiEvent::Tap { x, y }) = app.desk_event(UiEvent::Tap { x, y }) {
            app.handle_tap(x, y).unwrap();
        }
        assert!(!app.stack.iter().any(|s| matches!(s, Screen::PowerMenu)));
    }
    // And nothing can push it.
    app.push(Screen::PowerMenu).unwrap();
    assert!(!app.stack.iter().any(|s| matches!(s, Screen::PowerMenu)));
}

#[test]
fn a_pushed_kobo_screen_has_no_title_bar_its_title_is_the_toolbars() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), (1280, 800), StartScreen::Library);
    let _ = app.desk_event(UiEvent::Key {
        key: DeskKey::Char('4'),
        mods: Mods::CMD,
    });
    app.push(Screen::Message {
        title: "Updates".to_string(),
        body: "You're up to date.".to_string(),
    })
    .unwrap();
    assert_eq!(app.desk_title(), "Updates");
    assert!(app.layout.desk);
    // The strip at the top of the content holds no title text: it is
    // white but for the hairline under it.
    let g = app.desk_geom().unwrap();
    let buf = &app.display().buffer;
    let strip = app.layout.title_h.saturating_sub(2);
    for y in g.content.y..g.content.y + strip {
        for x in g.content.x..g.content.right() {
            assert_eq!(
                buf[(y * g.width + x) as usize],
                0xFF,
                "ink at {x},{y} in the title strip"
            );
        }
    }
    // No Kobo bottom bar ("< Back") either.
    for y in g.content.bottom() - app.layout.nav_h..g.content.bottom() {
        for x in g.content.x..g.content.right() {
            assert_eq!(buf[(y * g.width + x) as usize], 0xFF, "ink at {x},{y}");
        }
    }
    assert_eq!(
        app.layout.tap_target(30, app.layout.nav_top() + 5, true),
        TapTarget::None
    );
    // Desktop density: a 32-point row, not a finger-sized one.
    assert!(app.layout.row_h <= 40, "row_h {}", app.layout.row_h);
    // A click in a message does not navigate; the toolbar is Back.
    let depth = app.stack.len();
    if let desk::Routed::Pass(UiEvent::Tap { x, y }) = app.desk_event(UiEvent::Tap {
        x: g.content.x + 40,
        y: g.content.y + 200,
    }) {
        app.handle_tap(x, y).unwrap();
    }
    assert_eq!(app.stack.len(), depth);
}

#[test]
fn a_preference_tile_cycles_and_is_saved() {
    use crate::ui::desk::prefs::PrefAction;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), (1280, 800), StartScreen::Library);
    app.desk_open_prefs(0).unwrap();
    let g = app.desk_geom().unwrap();
    let lay = app.desk_prefs_layout(&g, 0);
    let tile = |a: PrefAction| {
        lay.tiles
            .iter()
            .find(|(_, (.., x))| *x == a)
            .map(|(r, _)| (r.x + 5, r.y + 5))
            .unwrap()
    };
    let (x, y) = tile(PrefAction::PageLayout);
    let _ = app.desk_event(UiEvent::Tap { x, y });
    assert_eq!(app.desk_prefs().page_layout, "single");
    let (x, y) = tile(PrefAction::Kobo(SettingAction::ReaderFit));
    let before = app.load_settings().reader_fit;
    let _ = app.desk_event(UiEvent::Tap { x, y });
    assert_ne!(app.load_settings().reader_fit, before, "the Kobo's own key");
    assert_eq!(app.desk_prefs_open(), Some(0), "still open");
    // Appearance: a swatch sets the colour profile.
    let (x, y) = {
        let r = app.desk_prefs_layout(&g, 0).tabs[2];
        (r.x + r.w / 2, r.y + r.h / 2)
    };
    let _ = app.desk_event(UiEvent::Tap { x, y });
    assert_eq!(app.desk_prefs_open(), Some(2));
    let sw = app.desk_prefs_layout(&g, 2).swatches[1];
    let _ = app.desk_event(UiEvent::Tap {
        x: sw.x + 2,
        y: sw.y + 2,
    });
    assert_eq!(app.load_settings().color_profile, "indigo");
    // A click outside closes it.
    let _ = app.desk_event(UiEvent::Tap { x: 5, y: 790 });
    assert_eq!(app.desk_prefs_open(), None);
}

#[test]
fn a_kobo_screen_in_the_window_has_no_back_bar_of_its_own() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), (1280, 800), StartScreen::Library);
    let card = app
        .desk_entries()
        .into_iter()
        .find_map(|e| match e {
            desk::Entry::Series(c) => Some(c),
            _ => None,
        })
        .unwrap();
    app.desk_open_chapters(&card).unwrap();
    let depth = app.stack.len();
    assert!(app.layout.desk);
    // Where the Kobo's "< Back" was: nothing happens.
    let g = app.desk_geom().unwrap();
    if let desk::Routed::Pass(UiEvent::Tap { x, y }) = app.desk_event(UiEvent::Tap {
        x: g.content.x + 30,
        y: g.content.bottom() - 10,
    }) {
        app.handle_tap(x, y).unwrap();
    }
    assert_eq!(app.stack.len(), depth, "the toolbar is Back here");
    assert!(app.layout.tap_target(30, app.layout.nav_top() + 5, false) == TapTarget::None);
    // The Kobo itself keeps its bar.
    assert!(!UiLayout::new(1072, 1448).desk);
}
