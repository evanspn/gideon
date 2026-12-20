//! The desktop layout ("A, Library app"): geometry, hit testing, the
//! context menu, keyboard navigation, and the refresh each repaint asks for.

use super::*;
use crate::ui::desk;
use crate::ui::desk::{Dest, Geom, Items, MenuAction, SidebarMode, View};
use gideon_device::{DeskKey, Mods};

pub(super) const NOW: u64 = 1_773_489_600;

/// Four series (two read part-way), and a book.
pub(super) fn library(root: &Path) -> PathBuf {
    let lib = root.join("Manga");
    make_cbz(&lib.join("Alpha/ch1.cbz"), 4);
    make_cbz(&lib.join("Alpha/ch2.cbz"), 4);
    make_cbz(&lib.join("Beta/ch1.cbz"), 3);
    make_cbz(&lib.join("Gamma/vol1.cbz"), 5);
    make_cbz(&lib.join("Delta/ch1.cbz"), 2);
    let progress = serde_json::json!({
        "progress": {
            "Alpha/ch1.cbz": {"current_page": 3, "total_pages": 4, "last_read_at": NOW - 86_400},
            "Alpha/ch2.cbz": {"current_page": 1, "total_pages": 4, "last_read_at": NOW - 3_600},
            "Beta/ch1.cbz": {"current_page": 1, "total_pages": 3, "last_read_at": NOW - 7_200},
        },
        "last_opened": {"Alpha": "Alpha/ch2.cbz"}
    });
    std::fs::create_dir_all(lib.join(".gideon")).unwrap();
    std::fs::write(progress_path(&lib), progress.to_string()).unwrap();
    let books = root.join("Books/Some Author");
    std::fs::create_dir_all(&books).unwrap();
    std::fs::write(books.join("a-book.pdf"), b"%PDF-1.4\n").unwrap();
    lib
}

pub(super) type DeskApp = UiApp<MemoryDisplay, FakeInput, FakeGateway>;

pub(super) fn desk_app(root: &Path, (w, h): (u32, u32), start: StartScreen) -> DeskApp {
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

pub(super) fn key(app: &mut DeskApp, key: DeskKey, mods: Mods) {
    match app.desk_event(UiEvent::Key { key, mods }) {
        desk::Routed::Done(r) => {
            assert!(matches!(r.unwrap(), Flow::Continue), "a key never quits");
        }
        desk::Routed::Pass(_) => panic!("keys are the desktop layout's"),
    }
}

pub(super) fn done(app: &mut DeskApp, event: UiEvent) {
    match app.desk_event(event) {
        desk::Routed::Done(r) => {
            r.unwrap();
        }
        desk::Routed::Pass(e) => panic!("expected the shell to handle it, got {e:?}"),
    }
}

fn selected_title(app: &DeskApp) -> String {
    let entries = app.desk_entries();
    let i = app
        .desk_selected_index(&entries)
        .expect("something is selected");
    entries[i].title()
}

fn cmd(c: char) -> (DeskKey, Mods) {
    (DeskKey::Char(c), Mods::CMD)
}

#[test]
fn at_1440x900_the_sidebar_is_full_and_the_inspector_docked() {
    let g = Geom::new(1440, 900, 1.0, false);
    assert_eq!(g.mode, SidebarMode::Full);
    assert_eq!(g.toolbar, desk::Rect::new(0, 0, 1440, 44));
    assert_eq!(g.sidebar, desk::Rect::new(0, 45, 210, 855));
    // One-pixel rules belong to the toolbar and the sidebar.
    assert_eq!(g.content, desk::Rect::new(211, 45, 1229, 855));
    let lib = g.library(true);
    assert!(!lib.overlay);
    assert_eq!(
        lib.inspector,
        Some(desk::Rect::new(1229 - 330, 0, 330, 855))
    );
    assert_eq!(lib.list, desk::Rect::new(0, 0, 1229 - 331, 855));
}

#[test]
fn at_900x900_the_sidebar_is_a_rail_and_the_inspector_overlays() {
    let g = Geom::new(900, 900, 1.0, false);
    assert_eq!(g.mode, SidebarMode::Rail);
    assert_eq!(g.sidebar, desk::Rect::new(0, 45, 56, 855));
    assert_eq!(g.content, desk::Rect::new(57, 45, 843, 855));
    let lib = g.library(true);
    assert!(lib.overlay, "the inspector lies over the list");
    assert_eq!(lib.list, desk::Rect::new(0, 0, 843, 855));
    assert_eq!(lib.inspector, Some(desk::Rect::new(843 - 290, 0, 290, 855)));
}

#[test]
fn below_640_points_the_sidebar_hides_and_scale_counts_in_points() {
    let g = Geom::new(600, 800, 1.0, false);
    assert_eq!(g.mode, SidebarMode::Hidden);
    assert_eq!(g.content, desk::Rect::new(0, 45, 600, 755));
    // 1800 pixels at 2x is 900 points: a rail, 112 pixels wide.
    let g = Geom::new(1800, 1800, 2.0, false);
    assert_eq!(g.mode, SidebarMode::Rail);
    assert_eq!(g.sidebar.w, 112);
    assert_eq!(g.toolbar.h, 88);
    // ⌘⌥S hid it.
    assert_eq!(Geom::new(1440, 900, 1.0, true).mode, SidebarMode::Hidden);
}

#[test]
fn list_hit_testing_follows_rows_columns_and_scroll() {
    let g = Geom::new(1440, 900, 1.0, false);
    let area = desk::Rect::new(0, 0, 898, 400);
    let items = Items::new(View::List, area, 10, &g);
    assert_eq!(items.cols, 1, "898 px holds one 520-point column");
    assert_eq!(items.cell_h, 80);
    assert_eq!(items.hit(10, 5, 0), Some(0));
    assert_eq!(items.hit(10, 165, 0), Some(2));
    assert_eq!(items.hit(10, 5, 160), Some(2), "scrolled two rows");
    assert_eq!(items.hit(10, 399, 0), Some(4));
    assert_eq!(items.hit(10, 401, 0), None, "below the area");
    assert_eq!(items.max_scroll(), 800 - 400);
    // Wide enough for two columns: items run across, then down.
    let wide = Items::new(View::List, desk::Rect::new(0, 0, 1100, 400), 5, &g);
    assert_eq!(wide.cols, 2);
    assert_eq!(wide.hit(600, 5, 0), Some(1));
    assert_eq!(wide.hit(10, 85, 0), Some(2));
    assert_eq!(wide.hit(600, 165, 0), None, "no sixth item");
    // Reveal scrolls as little as it can.
    assert_eq!(items.reveal(7, 0), 8 * 80 - 400);
    assert_eq!(items.reveal(1, 300), 80);
    assert_eq!(items.reveal(4, 160), 160, "already in view");
}

#[test]
fn grid_hit_testing_skips_padding_and_gaps() {
    let g = Geom::new(1440, 900, 1.0, false);
    let items = Items::new(View::Grid, desk::Rect::new(0, 0, 898, 855), 12, &g);
    // (898 - 44 + 16) / (130 + 16) = 5 columns of (854 - 64) / 5 = 158.
    assert_eq!(items.cols, 5);
    assert_eq!(items.cell_w, 158);
    assert_eq!(items.cell_h, 158 * 3 / 2 + 30);
    let c0 = items.cell(0);
    assert_eq!((c0.x, c0.y), (22, 18));
    assert_eq!(items.hit(c0.x + 1, c0.y + 1, 0), Some(0));
    assert_eq!(items.hit(5, 30, 0), None, "left padding");
    assert_eq!(items.hit(c0.right() + 4, c0.y + 10, 0), None, "column gap");
    let c6 = items.cell(6);
    assert_eq!((c6.x, c6.y), (c0.x + 158 + 16, 18 + items.cell_h + 18));
    assert_eq!(items.hit(c6.x + 5, c6.y + 5, 0), Some(6));
}

#[test]
fn the_library_draws_full_width_and_kobo_screens_sit_in_the_content_area() {
    let dir = tempfile::tempdir().unwrap();
    let app = desk_app(dir.path(), (1440, 900), StartScreen::Today);
    // Every Kobo screen lays out at the content's size.
    assert_eq!((app.layout.width, app.layout.height), (1229, 855));
    let d = app.display();
    let px = |x: u32, y: u32| d.buffer[(y * 1440 + x) as usize];
    assert_eq!(px(5, 44), 0, "the toolbar's rule");
    assert_eq!(px(210, 400), 0, "the sidebar's rule");
    assert_eq!(app.desk_dest(), Some(Dest::Today));
}

#[test]
fn a_tap_in_the_content_reaches_a_kobo_screen_in_its_own_coordinates() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Today);
    // Discover is a Kobo screen in the content area (Today is the desktop's).
    app.desk_goto(Dest::Discover).unwrap();
    match app.desk_event(UiEvent::Tap { x: 300, y: 200 }) {
        // Discover scrolls, from under the Kobo's blank title strip.
        desk::Routed::Pass(UiEvent::Tap { x, y }) => {
            assert_eq!((x, y), (300 - 211, 200 - 45 + app.layout.title_h))
        }
        _ => panic!("passed on"),
    }
    // The Kobo nav bar's strip is empty here: its taps go nowhere.
    let nav = 45 + app.layout.nav_top() + 2;
    assert!(matches!(
        app.desk_event(UiEvent::Tap { x: 300, y: nav }),
        desk::Routed::Done(Ok(Flow::Continue))
    ));
}

#[test]
fn sidebar_clicks_and_cmd_digits_go_to_destinations() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Today);
    let g = app.desk_geom().unwrap();
    let books = app
        .desk_sidebar_layout(&g)
        .into_iter()
        .find(|(h, _)| *h == desk::Hot::Dest(Dest::Books))
        .unwrap()
        .1;
    done(
        &mut app,
        UiEvent::Tap {
            x: books.x + 20,
            y: books.y + 5,
        },
    );
    assert_eq!(app.desk_dest(), Some(Dest::Books));
    assert!(app.desk_library_active());
    for (c, dest) in [
        ('2', Dest::Manga),
        ('4', Dest::Discover),
        ('1', Dest::Today),
        ('3', Dest::Books),
    ] {
        let (k, m) = cmd(c);
        key(&mut app, k, m);
        assert_eq!(app.desk_dest(), Some(dest), "cmd+{c}");
    }
    // ⌘, is Preferences, over where you are: not a destination.
    let (k, m) = cmd(',');
    key(&mut app, k, m);
    assert_eq!(app.desk_dest(), Some(Dest::Books));
    assert_eq!(app.desk_prefs_open(), Some(0));
}

#[test]
fn arrows_move_the_selection_and_esc_never_quits() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Library);
    assert_eq!(app.desk_view(), View::List);
    // Most recently read first: Alpha, Beta, then the unread two.
    assert_eq!(selected_title(&app), "Alpha");
    app.display_mut().flushes.clear();
    key(&mut app, DeskKey::Down, Mods::NONE);
    assert_eq!(selected_title(&app), "Beta");
    assert_eq!(
        app.display().flushes,
        vec![RefreshMode::Partial],
        "a selection is a bounded change"
    );
    key(&mut app, DeskKey::End, Mods::NONE);
    let last = app.desk_entries().last().unwrap().title();
    assert_eq!(selected_title(&app), last);
    key(&mut app, DeskKey::Down, Mods::NONE);
    assert_eq!(selected_title(&app), last, "stays at the end");
    key(&mut app, DeskKey::Home, Mods::NONE);
    assert_eq!(selected_title(&app), "Alpha");
    key(&mut app, DeskKey::Up, Mods::NONE);
    assert_eq!(selected_title(&app), "Alpha");

    // In the grid, Down moves a row and Right one item.
    app.display_mut().flushes.clear();
    let (k, m) = cmd('g');
    key(&mut app, k, m);
    assert_eq!(app.desk_view(), View::Grid);
    assert_eq!(
        app.display().flushes,
        vec![RefreshMode::Full],
        "every pixel of the list moved"
    );
    key(&mut app, DeskKey::Right, Mods::NONE);
    assert_eq!(selected_title(&app), "Beta");

    // Esc with nothing to close stays on the root destination.
    key(&mut app, DeskKey::Escape, Mods::NONE);
    assert_eq!(app.desk_dest(), Some(Dest::Manga));
}

#[test]
fn a_click_selects_and_the_filter_narrows_the_library() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Library);
    let g = app.desk_geom().unwrap();
    // The third row, in frame pixels.
    done(
        &mut app,
        UiEvent::Tap {
            x: g.content.x + 300,
            y: g.content.y + 80 * 2 + 30,
        },
    );
    let third = app.desk_entries()[2].title();
    assert_eq!(selected_title(&app), third);

    let (k, m) = cmd('f');
    key(&mut app, k, m);
    for c in "gam".chars() {
        key(&mut app, DeskKey::Char(c), Mods::NONE);
    }
    let titles: Vec<String> = app.desk_entries().iter().map(|e| e.title()).collect();
    assert_eq!(titles, vec!["Gamma".to_string()]);
    key(&mut app, DeskKey::Escape, Mods::NONE);
    assert_eq!(app.desk_entries().len(), 4, "Esc clears the filter");
}

#[test]
fn a_right_click_opens_the_kobo_long_press_actions_at_the_pointer() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Library);
    let g = app.desk_geom().unwrap();
    app.display_mut().flushes.clear();
    let (x, y) = (g.content.x + 200, g.content.y + 30);
    done(&mut app, UiEvent::ContextClick { x, y });
    assert_eq!(
        app.display().flushes,
        vec![RefreshMode::Partial],
        "a menu over content that is not moving"
    );
    let menu = app.desk.as_ref().unwrap().menu.clone().expect("a menu");
    assert_eq!((menu.rect.x, menu.rect.y), (x, y));
    assert_eq!(menu.title, "Alpha");
    let labels: Vec<&str> = menu.rows.iter().map(|r| r.0.as_str()).collect();
    // Open, then exactly the Kobo sheet's rows (less Close).
    let mut kobo: Vec<String> = Vec::new();
    {
        let (entry, series_dir, read_key) = app.with_progress(|_, store| {
            let entries = app.desk_entries();
            let desk::Entry::Series(card) = &entries[0] else {
                unreachable!()
            };
            (
                card.resume_chapter(store).clone(),
                "Alpha".to_string(),
                card.latest_read(store).map(|c| c.relative_path.clone()),
            )
        });
        app.sheet = Some(Sheet::Book {
            entry,
            series_dir,
            read_key,
        });
        for (label, _, dismiss) in app.sheet_rows().1 {
            if !dismiss {
                kobo.push(label);
            }
        }
        app.sheet = None;
    }
    assert_eq!(labels[0], "Open");
    // Then the Kobo sheet's rows, then the desktop's own (Show in Finder…).
    assert_eq!(
        labels[1..=kobo.len()],
        kobo.iter().map(String::as_str).collect::<Vec<_>>()[..]
    );
    assert_eq!(labels[kobo.len() + 1], "Show in Finder");
    assert!(matches!(menu.rows[3].2, MenuAction::SeriesSheet(2)));

    // "Delete this chapter" asks first, as the Kobo sheet does.
    done(
        &mut app,
        UiEvent::Key {
            key: DeskKey::Down,
            mods: Mods::NONE,
        },
    );
    for _ in 0..3 {
        done(
            &mut app,
            UiEvent::Key {
                key: DeskKey::Down,
                mods: Mods::NONE,
            },
        );
    }
    assert_eq!(
        app.desk.as_ref().unwrap().menu.as_ref().unwrap().hot,
        Some(3)
    );
    done(
        &mut app,
        UiEvent::Key {
            key: DeskKey::Enter,
            mods: Mods::NONE,
        },
    );
    // The confirmation is a menu where the choice was made, standing in
    // for the Kobo's sheet.
    let desk = app.desk.as_ref().unwrap();
    assert_eq!(desk.menu.as_ref().unwrap().key, desk::sheets::SHEET_MENU);
    assert!(matches!(desk.menu_sheet, Some(Sheet::ConfirmDelete { .. })));
    assert!(app.sheet.is_none());
    // Esc backs out of it without deleting.
    key(&mut app, DeskKey::Escape, Mods::NONE);
    assert!(app.sheet.is_none());
    assert!(app.library_dir.join("Alpha/ch2.cbz").exists());
}

#[test]
fn a_click_outside_the_menu_only_closes_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Library);
    let g = app.desk_geom().unwrap();
    done(
        &mut app,
        UiEvent::ContextClick {
            x: g.content.x + 50,
            y: g.content.y + 90,
        },
    );
    assert!(app.desk.as_ref().unwrap().menu.is_some());
    let before = app.desk_dest();
    done(&mut app, UiEvent::Tap { x: 30, y: 100 }); // the sidebar's Today
    assert!(app.desk.as_ref().unwrap().menu.is_none());
    assert_eq!(app.desk_dest(), before, "the click did not also navigate");
}

#[test]
fn hover_repaints_partially_and_only_on_change() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Library);
    let g = app.desk_geom().unwrap();
    app.display_mut().flushes.clear();
    let (x, y) = (g.content.x + 100, g.content.y + 100);
    done(&mut app, UiEvent::Hover { x, y });
    done(&mut app, UiEvent::Hover { x: x + 3, y: y + 2 });
    assert_eq!(app.display().flushes, vec![RefreshMode::Partial]);
    assert_eq!(app.desk.as_ref().unwrap().hover, Some(desk::Hot::Item(1)));
}

#[test]
fn the_wheel_scrolls_the_library_within_bounds() {
    let dir = tempfile::tempdir().unwrap();
    // Short enough that four rows overflow.
    let mut app = desk_app(dir.path(), (1440, 260), StartScreen::Library);
    let g = app.desk_geom().unwrap();
    let max = 4 * 80 - g.content.h;
    done(
        &mut app,
        UiEvent::Scroll {
            x: g.content.x + 10,
            y: g.content.y + 10,
            dy: 50,
        },
    );
    assert_eq!(app.desk_scroll(), 50);
    done(
        &mut app,
        UiEvent::Scroll {
            x: g.content.x + 10,
            y: g.content.y + 10,
            dy: 10_000,
        },
    );
    assert_eq!(app.desk_scroll(), max);
    done(
        &mut app,
        UiEvent::Scroll {
            x: g.content.x + 10,
            y: g.content.y + 10,
            dy: -10_000,
        },
    );
    assert_eq!(app.desk_scroll(), 0);
}

#[test]
fn cmd_alt_s_hides_the_sidebar_and_the_content_grows() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Today);
    key(
        &mut app,
        DeskKey::Char('s'),
        Mods {
            cmd: true,
            alt: true,
            ..Mods::NONE
        },
    );
    let g = app.desk_geom().unwrap();
    assert_eq!(g.mode, SidebarMode::Hidden);
    assert_eq!((app.layout.width, app.layout.height), (1440, 855));
}

#[test]
fn without_the_desktop_layout_desktop_events_do_nothing() {
    // The Kobo layout never sees these, but if it did they are no-ops.
    let dir = tempfile::tempdir().unwrap();
    let lib = library(dir.path());
    let events = vec![
        UiEvent::Hover { x: 10, y: 10 },
        UiEvent::ContextClick { x: 10, y: 10 },
        UiEvent::Scroll {
            x: 10,
            y: 10,
            dy: 40,
        },
        UiEvent::Key {
            key: DeskKey::Char('2'),
            mods: Mods::CMD,
        },
    ];
    let mut app = UiApp::new(
        MemoryDisplay::new(W, H),
        FakeInput::new(events),
        FakeGateway::default(),
        lib,
    )
    .with_books_dir(dir.path().join("Books"))
    .with_settings_dir(dir.path().join("settings"))
    .with_clock(|| NOW);
    app.run().unwrap();
    assert!(app.desk.is_none());
    assert_eq!(app.display().flushes.len(), 1, "only the first paint");
    assert!(matches!(app.stack[0], Screen::Stats));
}

// --- Today ---

#[test]
fn today_sets_a_year_of_heatmap_beside_what_to_read_next() {
    let dir = tempfile::tempdir().unwrap();
    let app = desk_app(dir.path(), (1440, 900), StartScreen::Today);
    let g = app.desk_geom().unwrap();
    let lay = app.desk_today_layout(&g);
    assert_eq!(lay.heat.weeks, 52, "a year fits at 1440");
    assert!(
        lay.heat.cell <= 13,
        "cells are not stretched: {}",
        lay.heat.cell
    );
    assert!(
        lay.card.x >= lay.heat.x + lay.heat.width(),
        "Continue is in a column of its own"
    );
    assert_eq!(
        lay.card.y,
        lay.stats.y + 20,
        "both columns start at the top"
    );
}

#[test]
fn a_narrow_today_stacks_the_columns() {
    let dir = tempfile::tempdir().unwrap();
    let app = desk_app(dir.path(), (900, 900), StartScreen::Today);
    let g = app.desk_geom().unwrap();
    let lay = app.desk_today_layout(&g);
    assert!(
        lay.card.y > lay.heat.y + lay.heat.height(),
        "Continue below"
    );
    assert!(lay.heat.x + lay.heat.width() <= g.content.w);
}

#[test]
fn today_resumes_lists_chapters_and_hovers_its_buttons() {
    use crate::ui::desk::today::TodayHit;
    let dir = tempfile::tempdir().unwrap();
    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Today);
    let g = app.desk_geom().unwrap();
    let lay = app.desk_today_layout(&g);
    let at = |hit: TodayHit| {
        let (_, r) = lay.hits.iter().find(|(h, _)| *h == hit).unwrap();
        (g.content.x + r.x + 3, g.content.y + r.y + 3)
    };
    // Alpha was read last: Resume and Chapters are live, and so are the
    // waiting rows (Alpha, Beta, Gamma, Delta, the book).
    let (x, y) = at(TodayHit::Resume);
    assert_eq!(
        app.desk_today_hit(&g, x - g.content.x, y - g.content.y),
        Some(TodayHit::Resume)
    );
    app.display_mut().flushes.clear();
    done(&mut app, UiEvent::Hover { x, y });
    assert_eq!(app.display().flushes, vec![RefreshMode::Partial]);
    assert_eq!(
        app.desk.as_ref().unwrap().hover,
        Some(desk::Hot::Today(TodayHit::Resume))
    );
    // The wheel does nothing here.
    app.display_mut().flushes.clear();
    done(&mut app, UiEvent::Scroll { x, y, dy: 400 });
    assert!(app.display().flushes.is_empty());
    // Chapters opens the series' chapter list over Today.
    let (x, y) = at(TodayHit::Chapters);
    done(&mut app, UiEvent::Tap { x, y });
    assert!(app.stack.len() > 1, "a chapter list opened");
}

#[test]
fn the_pointer_is_a_hand_over_rows_an_i_beam_over_the_search_and_an_arrow_elsewhere() {
    use super::desk_phase2::FakeWindow;
    use crate::ui::DeskCursor;
    let dir = tempfile::tempdir().unwrap();
    let window = FakeWindow::default();
    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Library)
        .with_desktop_window(Box::new(window.clone()));
    let g = app.desk_geom().unwrap();
    let row = (g.content.x + 100, g.content.y + 100);
    done(&mut app, UiEvent::Hover { x: row.0, y: row.1 });
    done(
        &mut app,
        UiEvent::Hover {
            x: row.0 + 3,
            y: row.1 + 2,
        },
    );
    done(&mut app, UiEvent::Hover { x: 1250, y: 22 });
    done(&mut app, UiEvent::Hover { x: 700, y: 22 });
    assert_eq!(
        window.0.borrow().cursors,
        vec![DeskCursor::Pointer, DeskCursor::Text, DeskCursor::Arrow],
        "sent only on a change"
    );
}
