//! The last of the Kobo chrome on the desktop: long lists scroll (no
//! pager), Account and Storage are Preferences panes, the web's queue is a
//! toolbar bell, a chapter list's Sort is in the toolbar, Today's shelves,
//! the book's Text popover, and a dropped file selected.

use super::*;
use crate::ui::desk::prefs::{tab_index, PrefAction, Tab};
use crate::ui::desk::{self, Tool};
use gideon_device::{DeskKey, Mods};

const NOW: u64 = 1_773_489_600;

type DeskApp = UiApp<MemoryDisplay, FakeInput, FakeGateway>;

/// "Long" with 60 chapters, none read; "Done", read to the end; "Fresh".
fn desk_app(root: &Path) -> DeskApp {
    let lib = root.join("Manga");
    for i in 1..=60 {
        make_cbz(&lib.join(format!("Long/Chapter {i}.cbz")), 1);
    }
    make_cbz(&lib.join("Done/ch1.cbz"), 2);
    make_cbz(&lib.join("Fresh/ch1.cbz"), 2);
    let progress = serde_json::json!({
        "progress": {
            "Done/ch1.cbz": {"current_page": 1, "total_pages": 2, "last_read_at": NOW - 3_600},
        },
    });
    std::fs::create_dir_all(lib.join(".gideon")).unwrap();
    std::fs::write(progress_path(&lib), progress.to_string()).unwrap();
    let mut app = UiApp::new(
        MemoryDisplay::new(1440, 900),
        FakeInput::new(vec![]),
        FakeGateway::default(),
        lib,
    )
    .with_books_dir(root.join("Books"))
    .with_settings_dir(root.join("settings"))
    .with_clock(|| NOW)
    .with_online_probe(Box::new(|| true))
    .with_start(StartScreen::Library)
    .with_desktop_layout(true)
    .with_desktop_scale_factor(1.0);
    app.render_once().unwrap();
    app
}

fn done(r: desk::Routed) {
    match r {
        desk::Routed::Done(r) => {
            r.unwrap();
        }
        desk::Routed::Pass(e) => panic!("the shell handles {e:?}"),
    }
}

fn key(app: &mut DeskApp, key: DeskKey) {
    let _ = app.desk_event(UiEvent::Key {
        key,
        mods: Mods::default(),
    });
}

/// Open Long's chapter list (the downloaded chapters, offline).
fn open_long(app: &mut DeskApp) {
    let card = match app
        .desk_entries()
        .into_iter()
        .find(|e| e.title() == "Long")
        .unwrap()
    {
        desk::Entry::Series(card) => card,
        _ => unreachable!(),
    };
    app.desk_open_chapters(&card).unwrap();
    assert!(matches!(
        app.stack.last(),
        Some(Screen::DownloadedChapters { .. })
    ));
}

fn tool_rect(app: &DeskApp, tool: Tool) -> Option<desk::Rect> {
    let g = app.desk_geom().unwrap();
    app.desk_toolbar_layout(&g)
        .into_iter()
        .find(|(t, _)| *t == tool)
        .map(|(_, r)| r)
}

#[test]
fn a_long_chapter_list_scrolls_by_the_pixel_with_no_pager() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path());
    open_long(&mut app);
    let l = app.layout;
    assert!(l.page_count(60) > 1, "longer than one Kobo page");
    assert_eq!(app.desk_list_rows(), Some(60));
    assert!(app.desk_list_max_scroll() > 0);

    // No "‹ 1/3 ›": the strip over the rows is blank, at every column.
    let g = app.desk_geom().unwrap();
    let strip_y = g.content.y + l.title_h / 2;
    for x in (g.content.x..g.content.right()).step_by(4) {
        assert_eq!(
            app.display().pixel(x, strip_y),
            0xFF,
            "nothing drawn in the strip at x={x}"
        );
    }

    // The wheel moves it by exactly what it is given, partially.
    app.display_mut().flushes.clear();
    done(app.desk_event(UiEvent::Scroll {
        x: 800,
        y: 400,
        dy: 37,
    }));
    assert_eq!(app.desk_list_scroll(), 37);
    assert_eq!(app.display().flushes, vec![RefreshMode::Partial]);
    done(app.desk_event(UiEvent::Scroll {
        x: 800,
        y: 400,
        dy: -100,
    }));
    assert_eq!(app.desk_list_scroll(), 0, "clamped at the top");

    // A click lands on the row drawn under it, on whatever Kobo page
    // holds it.
    let per = l.rows_per_page();
    let scroll = l.title_h + 20 * l.row_h - 7;
    app.desk_set_list_scroll(scroll);
    let (_, y) = app.desk_list_point(10, 12).unwrap();
    let k = 20 + ((12 - 7) / l.row_h) as usize;
    let page = match app.stack.last() {
        Some(Screen::DownloadedChapters { page, .. }) => *page,
        _ => unreachable!(),
    };
    assert_eq!(page, k / per);
    assert_eq!((y - l.title_h) / l.row_h, (k % per) as u32);
    // Below the last row there is nothing to click.
    app.desk_set_list_scroll(app.desk_list_max_scroll());
    assert!(app.desk_list_point(10, l.height - 2).is_none());

    // The keys: End, Home, ↓ a row.
    key(&mut app, DeskKey::End);
    assert_eq!(app.desk_list_scroll(), app.desk_list_max_scroll());
    key(&mut app, DeskKey::Home);
    assert_eq!(app.desk_list_scroll(), 0);
    key(&mut app, DeskKey::Down);
    assert_eq!(app.desk_list_scroll(), l.row_h);

    // Back and in again: a list pushed afresh starts at its top.
    let _ = app.desk_back();
    open_long(&mut app);
    assert_eq!(app.desk_list_scroll(), 0);
}

#[test]
fn the_kobo_pager_still_draws_on_the_kobo() {
    let l = UiLayout::new(1264, 1680);
    let page = compose_chrome_opts(&l, "Chapters", 0, 3, true);
    let dark = (0..l.width)
        .flat_map(|x| (0..l.title_h).map(move |y| (x, y)))
        .filter(|&(x, y)| page.pixels[(y * l.width + x) as usize] < 0x80)
        .count();
    assert!(dark > 0, "the Kobo's title bar keeps its pager");
}

#[test]
fn sort_is_a_toolbar_button_on_a_chapter_list() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path());
    assert!(
        tool_rect(&app, Tool::ChapterSort).is_none(),
        "not on the Library"
    );
    open_long(&mut app);
    let r = tool_rect(&app, Tool::ChapterSort).expect("Sort in the toolbar");
    assert_eq!(app.desk_chapter_sort_label(), "Source order");
    app.desk_set_list_scroll(200);
    done(app.desk_event(UiEvent::Tap {
        x: r.x + r.w / 2,
        y: r.y + r.h / 2,
    }));
    assert_eq!(app.desk_chapter_sort_label(), "Chapter 1 first");
    assert_eq!(app.desk_list_scroll(), 0, "a new order starts at the top");
}

#[test]
fn the_bell_opens_the_queue_the_web_sent() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path());
    assert!(
        tool_rect(&app, Tool::Sends).is_none(),
        "no bell with nothing queued"
    );
    let sends = serde_json::json!([
        {"id": "s1", "title": "Moonlit Harbor", "kind": "title"},
        {"id": "s2", "title": "Field Notes.epub", "kind": "file"},
    ]);
    std::fs::write(
        app.library_dir.join(".gideon/sends.json"),
        sends.to_string(),
    )
    .unwrap();
    app.render_current(RefreshMode::Partial).unwrap();
    let r = tool_rect(&app, Tool::Sends).expect("the bell");
    app.display_mut().flushes.clear();
    done(app.desk_event(UiEvent::Tap {
        x: r.x + r.w / 2,
        y: r.y + r.h / 2,
    }));
    let menu = app.desk.as_ref().unwrap().menu.clone().expect("the queue");
    let titles: Vec<&str> = menu.rows.iter().map(|(t, ..)| t.as_str()).collect();
    assert_eq!(titles, ["Moonlit Harbor", "Field Notes.epub"]);
    assert!(menu.rect.y >= r.bottom(), "under the bell");
    assert_eq!(app.display().flushes, vec![RefreshMode::Partial]);
    // Esc puts it away.
    key(&mut app, DeskKey::Escape);
    assert!(app.desk.as_ref().unwrap().menu.is_none());
}

#[test]
fn account_storage_and_profiles_are_preferences_panes() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path());
    // The Kobo screens are never pushed: Preferences opens on their tab.
    app.push(Screen::Storage).unwrap();
    assert_eq!(app.stack.len(), 1);
    assert_eq!(app.desk_prefs_open(), Some(tab_index(Tab::Library)));
    app.push(Screen::AccountMenu).unwrap();
    assert_eq!(app.stack.len(), 1);
    assert_eq!(app.desk_prefs_open(), Some(tab_index(Tab::Account)));

    let library = app.desk_pref_rows(tab_index(Tab::Library));
    assert!(library.iter().any(|r| r.3 == PrefAction::FreeSpace));
    assert!(library
        .iter()
        .any(|r| r.0 == "Used" && r.1.contains(" of ")));
    let account = app.desk_pref_rows(tab_index(Tab::Account));
    assert!(account.iter().any(|r| r.3 == PrefAction::SignIn));
    assert!(account
        .iter()
        .any(|r| r.0 == "default" && r.3 == PrefAction::SwitchProfile(0)));
    assert!(account.iter().any(|r| r.3 == PrefAction::NewProfile));

    // At Preferences' density: every tile is a 62-point Preferences tile.
    let g = app.desk_geom().unwrap();
    for tab in [Tab::Library, Tab::Account] {
        let lay = app.desk_prefs_layout(&g, tab_index(tab));
        assert!(!lay.tiles.is_empty());
        for (r, row) in &lay.tiles {
            assert_eq!(r.h, g.px(62.0), "{:?}", row.0);
        }
    }

    // The profile row in the sidebar is a menu, not the Kobo sheet.
    key(&mut app, DeskKey::Escape);
    let profile = app
        .desk_sidebar_layout(&g)
        .into_iter()
        .find(|(h, _)| *h == desk::Hot::Profile)
        .map(|(_, r)| r)
        .unwrap();
    done(app.desk_event(UiEvent::Tap {
        x: profile.x + 20,
        y: profile.y + profile.h / 2,
    }));
    assert!(app.sheet.is_none());
    let menu = app
        .desk
        .as_ref()
        .unwrap()
        .menu
        .clone()
        .expect("profile menu");
    assert_eq!(menu.rows[0].0, "default");
    assert!(menu.rect.bottom() <= profile.y, "over the profile row");
}

#[test]
fn the_sidebar_says_preferences() {
    let tmp = tempfile::tempdir().unwrap();
    let app = desk_app(tmp.path());
    let g = app.desk_geom().unwrap();
    assert!(app
        .desk_sidebar_layout(&g)
        .iter()
        .any(|(h, _)| *h == desk::Hot::Dest(desk::Dest::Settings)));
    assert_eq!(desk::Dest::Settings.label(), "Preferences");
}

#[test]
fn today_shows_recently_finished_and_recently_added() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path());
    let _ = app.desk_event(UiEvent::Key {
        key: DeskKey::Char('1'),
        mods: Mods::CMD,
    });
    assert!(app.desk_today_active());
    let shelves = app.desk_today_shelves();
    let finished: Vec<String> = shelves.finished.iter().map(|e| e.title()).collect();
    assert_eq!(finished, ["Done"]);
    let added: Vec<String> = shelves.added.iter().map(|e| e.title()).collect();
    for title in ["Long", "Done", "Fresh"] {
        assert!(added.contains(&title.to_string()), "{title} in {added:?}");
    }
    // Both shelves are laid out at 1440x900.
    let g = app.desk_geom().unwrap();
    let lay = app.desk_today_layout(&g);
    let hit = |h: desk::today::TodayHit| lay.hits.iter().find(|(x, _)| *x == h).map(|(_, r)| *r);
    let first = hit(desk::today::TodayHit::Finished(0)).expect("Recently finished");
    assert!(
        hit(desk::today::TodayHit::Added(0)).is_some(),
        "Recently added"
    );
    // A click there is on Done (it opens in the reader, which in a test
    // with no input returns at once).
    assert_eq!(
        app.desk_today_hit(&g, first.x + first.w / 2, first.y + first.h / 2),
        Some(desk::today::TodayHit::Finished(0))
    );
}

#[test]
fn the_text_settings_open_as_a_popover_under_aa_and_close_on_a_click_outside() {
    let tmp = tempfile::tempdir().unwrap();
    super::library_tabs::make_epub_with(
        &tmp.path().join("Books/Kurt Vonnegut/book-0001.epub"),
        "Slaughterhouse-Five",
        "Kurt Vonnegut",
        &[("One", &["All this happened, more or less."])],
    );
    let mut app = desk_app(tmp.path());
    let _ = app.desk_event(UiEvent::Key {
        key: DeskKey::Char('3'),
        mods: Mods::CMD,
    });
    key(&mut app, DeskKey::Enter);
    assert!(matches!(app.stack.last(), Some(Screen::BookReader { .. })));
    let aa = tool_rect(&app, Tool::TextSettings).expect("Aa");
    app.display_mut().flushes.clear();
    done(app.desk_event(UiEvent::Tap {
        x: aa.x + aa.w / 2,
        y: aa.y + aa.h / 2,
    }));
    assert!(matches!(app.sheet, Some(Sheet::BookText { .. })));
    assert_eq!(app.display().flushes, vec![RefreshMode::Partial]);
    let g = app.desk_geom().unwrap();
    let pop = app.desk_text_popover_rect(&g).expect("a popover");
    assert!(pop.y > g.toolbar.bottom(), "under the toolbar");
    assert!(
        pop.right() <= aa.right() && pop.right() + 2 >= aa.right(),
        "under Aa"
    );
    assert!(
        pop.w < g.width / 2,
        "a popover, not a sheet across the window"
    );
    // Its frame is drawn: the left edge is a black hairline.
    assert_eq!(app.display().pixel(pop.x, pop.y + pop.h / 2), 0x00);

    // Inside, its controls work in its own frame: Font opens the list.
    let s = app.text_sheet_layout();
    done(app.desk_event(UiEvent::Tap {
        x: pop.x + s.font_row.0 + s.font_row.2 / 2,
        y: pop.y + s.font_row.1 + s.font_row.3 / 2,
    }));
    assert!(matches!(app.sheet, Some(Sheet::BookFonts)));

    // A click elsewhere closes it, partially, and does nothing more.
    let page = app.stack.len();
    app.display_mut().flushes.clear();
    done(app.desk_event(UiEvent::Tap { x: 300, y: 500 }));
    assert!(app.sheet.is_none());
    assert_eq!(app.stack.len(), page, "the click did not turn or leave");
    assert_eq!(app.display().flushes, vec![RefreshMode::Partial]);
}

#[test]
fn a_dropped_file_is_selected_and_shown_in_the_inspector() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path());
    if let Some(desk) = app.desk.as_mut() {
        desk.inspector = false;
    }
    let src = tmp.path().join("Downloads");
    make_cbz(&src.join("Dropped.cbz"), 2);
    let got = crate::import::import_files(
        &[src.join("Dropped.cbz")],
        &app.library_dir,
        &tmp.path().join("Books"),
    );
    assert_eq!(got.manga, 1);
    done(app.desk_event(UiEvent::Imported { manga: 1, books: 0 }));
    let d = app.desk.as_ref().unwrap();
    assert_eq!(d.manga_sel.as_deref(), Some("Dropped.cbz"));
    assert!(d.inspector, "the inspector shows it");
    let entries = app.desk_entries();
    let i = app.desk_selected_index(&entries).unwrap();
    assert_eq!(entries[i].title(), "Dropped");
}
