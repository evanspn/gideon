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
