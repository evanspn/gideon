//! The Library's desktop-only actions: Show in Finder, Mark series as
//! read, Download next N, and files dropped on the window.

use super::*;
use crate::ui::desk::extras::{next_to_download, REVEALED};
use crate::ui::desk::{self, Entry, MenuAction};
use gideon_device::Mods;

const NOW: u64 = 1_773_489_600;

type DeskApp = UiApp<MemoryDisplay, FakeInput, FakeGateway>;

/// "Series", linked to a source, with chapters c1 and c2 on disk; "Loose"
/// not linked to anything.
fn desk_app(root: &Path, gateway: FakeGateway) -> DeskApp {
    let lib = root.join("Manga");
    make_cbz(&lib.join("Series/vol1.cbz"), 4);
    make_cbz(&lib.join("Series/vol2.cbz"), 4);
    make_cbz(&lib.join("Loose/one.cbz"), 2);
    let mut index = gideon_core::SeriesIndex::load(&lib);
    index.record(
        "Series",
        gideon_core::SeriesRef {
            source_id: "src".into(),
            source_name: "Src".into(),
            manga_id: "m1".into(),
            manga_title: "Series".into(),
            ..Default::default()
        },
    );
    index.record_download("Series", "c1", "vol1.cbz");
    index.record_download("Series", "c2", "vol2.cbz");
    index.save(&lib).unwrap();
    let mut app = UiApp::new(
        MemoryDisplay::new(1280, 800),
        FakeInput::new(vec![]),
        gateway,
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

fn series(app: &DeskApp, title: &str) -> Entry {
    app.desk_entries()
        .into_iter()
        .find(|e| e.title() == title)
        .unwrap()
}

fn actions(app: &DeskApp, entry: &Entry) -> Vec<MenuAction> {
    app.desk_menu_rows(entry)
        .into_iter()
        .map(|(.., a)| a)
        .collect()
}

fn chapter(id: &str, num: f32) -> ChapterEntry {
    ChapterEntry {
        id: id.into(),
        num: Some(num),
        title: None,
        lang: None,
    }
}

#[test]
fn the_menu_offers_finder_mark_read_and_download_where_they_apply() {
    let tmp = tempfile::tempdir().unwrap();
    let app = desk_app(tmp.path(), FakeGateway::default());
    let linked = actions(&app, &series(&app, "Series"));
    assert!(linked.contains(&MenuAction::ShowInFinder));
    assert!(linked.contains(&MenuAction::MarkSeriesRead));
    assert!(linked.contains(&MenuAction::DownloadNext(5)));
    let loose = actions(&app, &series(&app, "Loose"));
    assert!(loose.contains(&MenuAction::MarkSeriesRead));
    assert!(
        !loose
            .iter()
            .any(|a| matches!(a, MenuAction::DownloadNext(_))),
        "no source, nothing to download"
    );
}

#[test]
fn show_in_finder_reveals_the_series_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), FakeGateway::default());
    REVEALED.with(|r| r.borrow_mut().clear());
    let entry = series(&app, "Series");
    app.desk_show_in_finder(&entry).unwrap();
    let revealed = REVEALED.with(|r| r.borrow().clone());
    assert_eq!(revealed, vec![tmp.path().join("Manga/Series")]);
}

#[test]
fn mark_series_read_finishes_every_chapter() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), FakeGateway::default());
    let Entry::Series(card) = series(&app, "Series") else {
        panic!("a series");
    };
    app.display_mut().flushes.clear();
    app.desk_mark_series_read(&card).unwrap();
    let store = ProgressStore::load(&progress_path(&app.library_dir)).unwrap();
    for key in ["Series/vol1.cbz", "Series/vol2.cbz"] {
        assert!(store.get(key).is_some_and(|p| p.is_finished()), "{key}");
    }
    assert!(store.get("Loose/one.cbz").is_none(), "only that series");
    assert_eq!(app.display().flushes, vec![RefreshMode::Partial]);
    assert!(app.desk.as_ref().unwrap().notice.is_some());
}

#[test]
fn the_next_chapters_follow_the_furthest_one_on_disk() {
    // Newest first, as sources list them; c3 is also on disk already.
    let chapters: Vec<ChapterEntry> = (1..=8)
        .rev()
        .map(|n| chapter(&format!("c{n}"), n as f32))
        .collect();
    let on_disk = |id: &str| matches!(id, "c1" | "c2" | "c4");
    let ids = |v: Vec<ChapterEntry>| v.into_iter().map(|c| c.id).collect::<Vec<_>>();
    // Past c4 (the furthest on disk): c3 is a gap behind it, not "next".
    assert_eq!(ids(next_to_download(&chapters, &on_disk, 2)), ["c5", "c6"]);
    assert_eq!(
        ids(next_to_download(&chapters, &on_disk, 10)),
        ["c5", "c6", "c7", "c8"]
    );
    // Nothing on disk: from the first chapter.
    assert_eq!(ids(next_to_download(&chapters, &|_| false, 1)), ["c1"]);
}

#[test]
fn download_next_fetches_the_chapters_after_the_last_downloaded() {
    let tmp = tempfile::tempdir().unwrap();
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let counter = calls.clone();
    let gateway = FakeGateway {
        chapters: (1..=4)
            .map(|n| chapter(&format!("c{n}"), n as f32))
            .collect(),
        download: Some(Box::new(move |library, _| {
            counter.set(counter.get() + 1);
            let path = library.join(format!("Series/dl{}.cbz", counter.get()));
            make_cbz(&path, 2);
            Ok(path)
        })),
        ..FakeGateway::default()
    };
    let mut app = desk_app(tmp.path(), gateway);
    let Entry::Series(card) = series(&app, "Series") else {
        panic!("a series");
    };
    app.desk_download_next(&card, 5).unwrap();
    assert_eq!(calls.get(), 2, "c3 and c4");
    assert_eq!(
        app.desk.as_ref().unwrap().notice.as_deref(),
        Some("Downloading 2 chapters of Series")
    );
}

#[test]
fn dropped_files_are_added_and_the_window_goes_to_them() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), FakeGateway::default());
    let _ = app.desk_event(UiEvent::Key {
        key: gideon_device::DeskKey::Char('4'),
        mods: Mods::CMD,
    });
    // What the window does with a drop: copy in, then tell the app.
    let src = tmp.path().join("Downloads");
    make_cbz(&src.join("Dropped.cbz"), 2);
    let got = crate::import::import_files(
        &[src.join("Dropped.cbz")],
        &app.library_dir,
        &tmp.path().join("Books"),
    );
    assert_eq!(got.manga, 1);
    match app.desk_event(UiEvent::Imported { manga: 1, books: 0 }) {
        desk::Routed::Done(r) => {
            r.unwrap();
        }
        desk::Routed::Pass(e) => panic!("the shell handles {e:?}"),
    }
    assert!(app.desk_library_active());
    assert!(app.desk_entries().iter().any(|e| e.title() == "Dropped"));
    assert_eq!(
        app.desk.as_ref().unwrap().notice.as_deref(),
        Some("Added 1 manga")
    );
    // The next click puts the note away.
    let _ = app.desk_event(UiEvent::Tap { x: 600, y: 400 });
    assert!(app.desk.as_ref().unwrap().notice.is_none());
}
