//! Series read on another device: on the desktop shelf, and read on from
//! where the account left them.

use super::*;
use crate::ui::desk::cloud::chapter_for_file;
use crate::ui::desk::{Entry, MenuAction};
use gideon_sync::links::{SeriesLink, CLOUD_LINKS_FILE};

const NOW: u64 = 1_773_489_600;

type DeskApp = UiApp<MemoryDisplay, FakeInput, FakeGateway>;

fn chapter(id: &str, num: f32) -> ChapterEntry {
    ChapterEntry {
        id: id.into(),
        num: Some(num),
        title: None,
        lang: None,
    }
}

fn source(id: &str) -> SourceEntry {
    SourceEntry {
        id: id.into(),
        name: id.to_uppercase(),
    }
}

fn link(dir: &str) -> SeriesLink {
    SeriesLink {
        series_key: dir.into(),
        source_id: "src".into(),
        source_name: "SRC".into(),
        manga_id: "m1".into(),
        manga_title: dir.into(),
        cover_url: None,
    }
}

/// A signed-in account's progress as a sync leaves it: `(key, page, total,
/// read at)`, and the links it pulled.
fn account(lib: &Path, progress: &[(&str, usize, usize, u64)], links: &[SeriesLink]) {
    let dir = lib.join(".gideon");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("sync_session.json"),
        r#"{"access_token":"a","refresh_token":"r","expires_at":0,"email":"reader@example.com"}"#,
    )
    .unwrap();
    let mut store = ProgressStore::default();
    for (key, page, total, at) in progress {
        store.update_at(key, *page, *total, *at);
    }
    store.save(&progress_path(lib)).unwrap();
    std::fs::write(
        dir.join(CLOUD_LINKS_FILE),
        serde_json::to_vec(links).unwrap(),
    )
    .unwrap();
}

fn desk_app(lib: &Path, gateway: FakeGateway) -> DeskApp {
    let mut app = UiApp::new(
        MemoryDisplay::new(1280, 800),
        FakeInput::new(vec![]),
        gateway,
        lib.to_path_buf(),
    )
    .with_settings_dir(lib.join("../settings"))
    .with_books_dir(lib.join("../Books"))
    .with_clock(|| NOW)
    .with_online_probe(Box::new(|| true))
    .with_start(StartScreen::Library)
    .with_desktop_layout(true)
    .with_desktop_scale_factor(1.0);
    app.stack[0] = Screen::Library {
        items: app.scan_library_items().unwrap(),
        page: 0,
    };
    app.render_once().unwrap();
    app
}

/// Downloads land under the title the source gives, `dir`/`file`.
fn downloads(dir: &'static str, file: &'static str) -> Option<DownloadFn> {
    Some(Box::new(move |library, _| {
        let path = library.join(dir).join(file);
        make_cbz(&path, 4);
        Ok(path)
    }))
}

fn titles(app: &DeskApp) -> Vec<String> {
    app.desk_entries().iter().map(Entry::title).collect()
}

fn open(app: &mut DeskApp, title: &str) {
    let card = app
        .desk_entries()
        .into_iter()
        .find_map(|e| match e {
            Entry::Series(card) if card.title() == title => Some(card),
            _ => None,
        })
        .unwrap();
    app.open_series_card(&card).unwrap();
}

fn message(app: &DeskApp) -> Option<String> {
    match app.screen() {
        Screen::Message { body, .. } => Some(body.clone()),
        _ => None,
    }
}

#[test]
fn series_read_elsewhere_are_on_the_shelf_most_recent_first() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("Manga");
    make_cbz(&lib.join("Here/Chapter 1.cbz"), 4);
    account(
        &lib,
        &[
            ("Here/Chapter 1.cbz", 1, 4, 200),
            ("Berserk/Chapter 9.cbz", 3, 4, 100),
            ("Berserk/Chapter 10.cbz", 1, 4, 300),
            // One series from two sources: only the one read furthest.
            ("_______Vagabond/Chapter 327.cbz", 3, 4, 50),
            ("Vagabond/Chapter 283.cbz", 3, 4, 60),
        ],
        &[],
    );
    let app = desk_app(&lib, FakeGateway::default());
    assert_eq!(titles(&app), ["Berserk", "Here", "Vagabond"]);
    let entries = app.desk_entries();
    let Entry::Series(vagabond) = &entries[2] else {
        panic!()
    };
    assert_eq!(vagabond.series.as_deref(), Some("_______Vagabond"));
    // Nothing on the menu that acts on files.
    let actions: Vec<MenuAction> = app
        .desk_menu_rows(&entries[0])
        .into_iter()
        .map(|(.., a)| a)
        .collect();
    assert_eq!(
        actions,
        [
            MenuAction::Open,
            MenuAction::SeriesSheet(0),
            MenuAction::SeriesSheet(1)
        ]
    );
}

#[test]
fn signed_out_the_shelf_is_what_is_on_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("Manga");
    account(&lib, &[("Berserk/Chapter 9.cbz", 3, 4, 100)], &[]);
    std::fs::remove_file(lib.join(".gideon/sync_session.json")).unwrap();
    assert!(titles(&desk_app(&lib, FakeGateway::default())).is_empty());
}

#[test]
fn an_unfinished_chapter_is_fetched_from_the_accounts_source_under_the_same_key() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("Manga");
    account(
        &lib,
        &[
            ("Berserk/Chapter 9.cbz", 3, 4, 100),
            ("Berserk/Chapter 10.cbz", 2, 4, 90),
        ],
        &[link("Berserk")],
    );
    // The source isn't installed here, and titles the series differently.
    let gateway = FakeGateway {
        available: Ok(vec![source("src")]),
        chapters: vec![
            chapter("c11", 11.0),
            chapter("c10", 10.0),
            chapter("c9", 9.0),
        ],
        download: downloads("Berserk (Official)", "Chapter 10.cbz"),
        ..Default::default()
    };
    let mut app = desk_app(&lib, gateway);
    open(&mut app, "Berserk");
    assert_eq!(app.gateway().installed.borrow().len(), 1);
    assert!(app.gateway().searches.borrow().is_empty());
    assert!(lib.join("Berserk/Chapter 10.cbz").exists());
    assert!(!lib.join("Berserk (Official)").exists());
    let store = ProgressStore::load(&progress_path(&lib)).unwrap();
    assert_eq!(store.last_opened("Berserk"), Some("Berserk/Chapter 10.cbz"));
    assert_eq!(store.get("Berserk/Chapter 10.cbz").unwrap().current_page, 2);
}

#[test]
fn a_finished_chapter_carries_on_to_the_next_or_says_up_to_date() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("Manga");
    account(
        &lib,
        &[("Berserk/Chapter 9.cbz", 3, 4, 100)],
        &[link("Berserk")],
    );
    let gateway = || FakeGateway {
        installed: RefCell::new(vec![source("src")]),
        chapters: vec![chapter("c9", 9.0)],
        download: downloads("Berserk", "Chapter 10.cbz"),
        ..Default::default()
    };
    let mut app = desk_app(&lib, gateway());
    open(&mut app, "Berserk");
    assert!(message(&app).unwrap().contains("up to date"));
    assert!(!lib.join("Berserk/Chapter 10.cbz").exists());

    let mut with_next = gateway();
    with_next.chapters.insert(0, chapter("c10", 10.0));
    let mut app = desk_app(&lib, with_next);
    open(&mut app, "Berserk");
    assert!(lib.join("Berserk/Chapter 10.cbz").exists());
}

#[test]
fn without_a_link_only_the_exact_title_with_that_chapter_will_do() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("Manga");
    account(&lib, &[("Ranma 1_2/Chapter 96.cbz", 0, 4, 100)], &[]);
    let hit = |id: &str, title: &str| MangaEntry {
        id: id.into(),
        title: title.into(),
        cover_url: None,
    };
    let gateway = |results: Vec<MangaEntry>| FakeGateway {
        installed: RefCell::new(vec![source("src")]),
        search_results: Ok(results),
        chapters: vec![chapter("c96", 96.0)],
        download: downloads("Ranma ½", "Chapter 96.cbz"),
        ..Default::default()
    };
    let mut app = desk_app(&lib, gateway(vec![hit("x", "Ranma 1/2 Special")]));
    open(&mut app, "Ranma 1 2");
    assert!(message(&app).unwrap().contains("Your place is kept"));
    assert!(!lib.join("Ranma 1_2").exists());

    let mut app = desk_app(
        &lib,
        gateway(vec![hit("x", "Ranma 1/2 Special"), hit("m", "Ranma ½")]),
    );
    open(&mut app, "Ranma 1 2");
    assert!(lib.join("Ranma 1_2/Chapter 96.cbz").exists());
    // Remembered, for the next time and for the account.
    assert_eq!(app.series_link("Ranma 1_2").unwrap().manga_id, "m");
}

#[test]
fn a_second_folder_of_one_series_does_not_take_the_download() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("Manga");
    make_cbz(&lib.join("Vagabond/Chapter 1.cbz"), 4);
    account(
        &lib,
        &[
            ("Vagabond/Chapter 1.cbz", 3, 4, 100),
            ("_______Vagabond/Chapter 327.cbz", 1, 4, 200),
        ],
        &[link("Vagabond"), link("_______Vagabond")],
    );
    let mut index = gideon_core::SeriesIndex::default();
    index.record(
        "Vagabond",
        gideon_core::SeriesRef {
            source_id: "src".into(),
            manga_id: "m1".into(),
            ..Default::default()
        },
    );
    index.save(&lib).unwrap();
    let gateway = FakeGateway {
        installed: RefCell::new(vec![source("src")]),
        chapters: vec![chapter("c327", 327.0)],
        download: downloads("Vagabond", "Chapter 327.cbz"),
        ..Default::default()
    };
    let mut app = desk_app(&lib, gateway);
    let card = app
        .desk_entries()
        .into_iter()
        .find_map(|e| match e {
            Entry::Series(c) if c.series.as_deref() == Some("_______Vagabond") => Some(c),
            _ => None,
        })
        .unwrap();
    app.open_series_card(&card).unwrap();
    assert!(lib.join("_______Vagabond/Chapter 327.cbz").exists());
    assert!(!lib.join("Vagabond/Chapter 327.cbz").exists());
}

#[test]
fn a_source_out_of_reach_is_stood_in_for_not_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("Manga");
    let mut own = link("Berserk");
    own.source_id = "own".into();
    account(&lib, &[("Berserk/Chapter 9.cbz", 1, 4, 100)], &[own]);
    // "own" can't be installed; "src" has the series.
    let gateway = FakeGateway {
        installed: RefCell::new(vec![source("src")]),
        available: Err("offline".into()),
        search_results: Ok(vec![MangaEntry {
            id: "m2".into(),
            title: "Berserk".into(),
            cover_url: None,
        }]),
        chapters: vec![chapter("c9", 9.0)],
        download: downloads("Berserk", "Chapter 9.cbz"),
        ..Default::default()
    };
    let mut app = desk_app(&lib, gateway);
    open(&mut app, "Berserk");
    assert!(lib.join("Berserk/Chapter 9.cbz").exists());
    let index = gideon_core::SeriesIndex::load(&lib);
    assert_eq!(index.get("Berserk").unwrap().source_id, "src");
    assert!(gideon_sync::links::pending_links(&index, &Default::default()).is_empty());
    assert_eq!(app.series_link("Berserk").unwrap().source_id, "own");
}

#[test]
fn a_series_here_follows_the_account_when_it_is_further_on() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("Manga");
    make_cbz(&lib.join("Berserk/Chapter 1.cbz"), 4);
    account(
        &lib,
        &[
            ("Berserk/Chapter 1.cbz", 3, 4, 100),
            ("Berserk/Chapter 50.cbz", 1, 4, 200),
        ],
        &[link("Berserk")],
    );
    let gateway = || FakeGateway {
        installed: RefCell::new(vec![source("src")]),
        chapters: vec![chapter("c50", 50.0), chapter("c1", 1.0)],
        download: downloads("Berserk", "Chapter 50.cbz"),
        ..Default::default()
    };
    // Out of reach: what is here still opens.
    let mut app = desk_app(&lib, gateway()).with_online_probe(Box::new(|| false));
    open(&mut app, "Berserk");
    assert_eq!(message(&app), None);
    let last = || {
        let store = ProgressStore::load(&progress_path(&lib)).unwrap();
        store.last_opened("Berserk").unwrap().to_string()
    };
    assert_eq!(last(), "Berserk/Chapter 1.cbz");

    account(
        &lib,
        &[
            ("Berserk/Chapter 1.cbz", 3, 4, 100),
            ("Berserk/Chapter 50.cbz", 1, 4, 200),
        ],
        &[link("Berserk")],
    );
    let mut app = desk_app(&lib, gateway());
    open(&mut app, "Berserk");
    assert_eq!(last(), "Berserk/Chapter 50.cbz");
}

#[test]
fn a_file_name_finds_the_chapter_that_was_saved_under_it() {
    let bare = |id: &str, title: Option<&str>| ChapterEntry {
        id: id.into(),
        num: None,
        title: title.map(str::to_string),
        lang: None,
    };
    let list = [
        chapter("half", 116.5),
        chapter("whole", 116.0),
        bare("/chapters/01J76XYZ", None),
        bare("p", Some("Prologue: Why?")),
    ];
    let id = |file: &str| chapter_for_file(&list, file).map(|c| c.id.as_str());
    assert_eq!(id("Chapter 116.cbz"), Some("whole"));
    assert_eq!(id("Chapter 116.5.cbz"), Some("half"));
    assert_eq!(id("_chapters_01J76XYZ.cbz"), Some("/chapters/01J76XYZ"));
    assert_eq!(id("Prologue_ Why_.cbz"), Some("p"));
    assert_eq!(id("Chapter 7.cbz"), None);
    assert_eq!(id("vol3.cbz"), None);
}
