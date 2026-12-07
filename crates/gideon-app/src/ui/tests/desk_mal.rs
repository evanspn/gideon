//! The desktop Library as one whole library: opening a MyAnimeList entry
//! that isn't on this Mac searches the installed sources for it, and the
//! result picked opens at MAL's chapter, tied to the entry.

use super::*;
use crate::ui::desk::{Entry, MenuAction};
use crate::ui::mal_library::MalAction;

type DeskApp = UiApp<MemoryDisplay, FakeInput, FakeGateway>;

fn source(id: &str) -> SourceEntry {
    SourceEntry {
        id: id.into(),
        name: id.to_uppercase(),
    }
}

/// MAL's chapters 1..=20 on every source; a download writes the chapter
/// under the series folder the test names.
fn gateway(series: &'static str, hit_query: Option<&str>) -> FakeGateway {
    FakeGateway {
        installed: RefCell::new(vec![source("src"), source("other")]),
        search_results: Ok(vec![MangaEntry {
            id: "tide".into(),
            title: "Tidewater Saga".into(),
            cover_url: None,
        }]),
        hit_query: hit_query.map(str::to_string),
        chapters: (1..=20)
            .rev()
            .map(|n| ChapterEntry {
                id: format!("c{n}"),
                num: Some(n as f32),
                title: None,
                lang: Some("en".into()),
            })
            .collect(),
        download: Some(Box::new(move |library, _| {
            let path = library.join(series).join("Chapter.cbz");
            make_cbz(&path, 2);
            Ok(path)
        })),
        ..FakeGateway::default()
    }
}

/// The fixture list (`write_mal_cache`), with MAL's other titles for
/// Tidewater Saga, and one local series mapped to a listed entry.
fn desk_app(root: &Path, gateway: FakeGateway) -> DeskApp {
    let lib = root.join("Manga");
    make_cbz(&lib.join("Local/Chapter 1.cbz"), 2);
    write_mal_cache(&lib, &[(9200, "Local Thing")]);
    let path = lib.join(".gideon/mal_list.json");
    let mut list: Vec<serde_json::Value> =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    list[0]["alt_titles"] = serde_json::json!(["The Tide Saga", "Tidewater"]);
    std::fs::write(&path, serde_json::to_vec(&list).unwrap()).unwrap();
    let mut index = gideon_core::SeriesIndex::load(&lib);
    index.set_mal_override("Local", Some(9200));
    index.save(&lib).unwrap();
    let mut app = UiApp::new(
        MemoryDisplay::new(1280, 800),
        FakeInput::new(vec![]),
        gateway,
        lib,
    )
    .with_books_dir(root.join("Books"))
    .with_settings_dir(root.join("settings"))
    .with_online_probe(Box::new(|| true))
    .with_start(StartScreen::Library)
    .with_desktop_layout(true)
    .with_desktop_scale_factor(1.0);
    app.render_once().unwrap();
    app
}

fn mal(app: &DeskApp, title: &str) -> (Entry, MalItem) {
    let entry = app
        .desk_entries()
        .into_iter()
        .find(|e| e.title() == title)
        .unwrap();
    let Entry::Mal(item) = &entry else {
        panic!("{title} should be a MAL entry");
    };
    let item = item.clone();
    (entry, item)
}

fn results(app: &DeskApp) -> (String, Vec<(String, String)>, Option<bool>) {
    let Screen::SearchResults {
        query,
        results,
        mal,
        ..
    } = app.screen()
    else {
        panic!("expected the search results");
    };
    (
        query.clone(),
        results
            .iter()
            .map(|(s, m)| (s.id.clone(), m.id.clone()))
            .collect(),
        mal.as_ref().map(|m| m.pinned),
    )
}

#[test]
fn opening_a_mal_entry_searches_its_titles_with_the_known_source_first() {
    let tmp = tempfile::tempdir().unwrap();
    // The sources know it only by its English title.
    let mut app = desk_app(tmp.path(), gateway("Tidewater Saga", Some("The Tide Saga")));
    let (entry, _) = mal(&app, "Tidewater Saga");
    let before = app.display().flushes.len();
    app.desk_open(&entry).unwrap();
    // MAL's title on every source, then the English one, which hits.
    assert_eq!(
        *app.gateway.searches.borrow(),
        [
            "Tidewater Saga",
            "Tidewater Saga",
            "The Tide Saga",
            "The Tide Saga"
        ]
    );
    let (query, found, pinned) = results(&app);
    assert_eq!(query, "The Tide Saga");
    // The source it came from before leads, marked; the other follows.
    assert_eq!(
        found,
        [
            ("src".to_string(), "tide".to_string()),
            ("other".to_string(), "tide".to_string())
        ]
    );
    assert_eq!(pinned, Some(true));
    // A new screen: Full. Nothing downloaded by opening it.
    assert_eq!(
        app.display().flushes[before..].last(),
        Some(&RefreshMode::Full)
    );
    assert!(app.gateway.downloaded.borrow().is_empty());
    assert_eq!(app.mal_link, Some(9101));
}

#[test]
fn the_known_source_is_offered_even_when_the_search_finds_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), gateway("Tidewater Saga", Some("nothing")));
    let (entry, _) = mal(&app, "Tidewater Saga");
    app.desk_open(&entry).unwrap();
    let (query, found, pinned) = results(&app);
    // Every title tried; the query shown is MAL's own.
    assert_eq!(app.gateway.searches.borrow().len(), 6);
    assert_eq!(query, "Tidewater Saga");
    assert_eq!(found, [("src".to_string(), "tide".to_string())]);
    assert_eq!(pinned, Some(true));
}

#[test]
fn choosing_a_result_opens_it_at_the_mal_chapter_and_links_it() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), gateway("Tidewater Saga", None));
    let (entry, _) = mal(&app, "Tidewater Saga");
    app.desk_open(&entry).unwrap();
    // The first row: the known source's hit.
    app.activate(0, 0, 0).unwrap();
    // MAL has 12 of 40 read: only chapter 13 downloads.
    assert_eq!(*app.gateway.downloaded.borrow(), ["c13"]);
    let index = gideon_core::SeriesIndex::load(&app.library_dir);
    assert_eq!(
        index.get("Tidewater Saga").and_then(|r| r.mal_override),
        Some(9101)
    );
    // Back on the Library (the results are gone), where it is now a series
    // on this Mac, not a MAL entry; nothing is waiting to link.
    assert_eq!(app.stack.len(), 1);
    assert!(matches!(app.screen(), Screen::Library { .. }));
    assert!(app.mal_link.is_none());
    assert!(!app
        .desk_entries()
        .iter()
        .any(|e| matches!(e, Entry::Mal(m) if m.mal_id == 9101)));
}

#[test]
fn a_result_from_another_source_is_linked_too() {
    let tmp = tempfile::tempdir().unwrap();
    // Second Spring: plan to read, no source known anywhere.
    let mut app = desk_app(tmp.path(), gateway("Second Spring", None));
    let (entry, _) = mal(&app, "Second Spring");
    app.desk_open(&entry).unwrap();
    let (query, found, pinned) = results(&app);
    assert_eq!(query, "Second Spring");
    assert_eq!(found.len(), 2);
    assert_eq!(pinned, Some(false), "nothing to mark");
    app.activate(1, 0, 0).unwrap();
    // Nothing read on MAL: chapter 1.
    assert_eq!(*app.gateway.downloaded.borrow(), ["c1"]);
    let index = gideon_core::SeriesIndex::load(&app.library_dir);
    assert_eq!(
        index.get("Second Spring").and_then(|r| r.mal_override),
        Some(9104)
    );
    let r = index.get("Second Spring").unwrap();
    assert_eq!(r.source_id, "other");
}

#[test]
fn backing_out_of_the_search_links_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path(), gateway("Tidewater Saga", None));
    let (entry, _) = mal(&app, "Tidewater Saga");
    app.desk_open(&entry).unwrap();
    app.pop().unwrap();
    assert!(matches!(app.screen(), Screen::Library { .. }));
    assert!(app.mal_link.is_none());
}

#[test]
fn download_chapter_stays_a_secondary_action_for_matched_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let app = desk_app(tmp.path(), gateway("Tidewater Saga", None));
    let (matched, _) = mal(&app, "Tidewater Saga");
    let rows = app.desk_menu_rows(&matched);
    assert_eq!(rows[0].0, "Find on your sources");
    assert_eq!(rows[0].2, MenuAction::Open);
    assert!(rows
        .iter()
        .any(|r| r.0 == "Download chapter 13" && r.2 == MenuAction::Mal(MalAction::Download)));
    assert!(rows
        .iter()
        .any(|r| r.2 == MenuAction::Mal(MalAction::AllChapters)));
    // No source known: opening (the search) is the only way in.
    let (unmatched, _) = mal(&app, "Second Spring");
    let rows = app.desk_menu_rows(&unmatched);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "Find on your sources");
}

#[test]
fn every_row_says_where_mal_has_it() {
    let tmp = tempfile::tempdir().unwrap();
    let app = desk_app(tmp.path(), gateway("Tidewater Saga", None));
    // A downloaded series MAL lists: its status and count.
    assert_eq!(
        app.mal_local_label(Some("Local")).as_deref(),
        Some("MAL \u{00B7} Reading \u{00B7} Ch 1 of 5")
    );
    assert_eq!(app.mal_local_label(Some("Unknown")), None);
    // It shows once, as itself; the rest are MAL entries.
    let titles: Vec<_> = app.desk_entries().iter().map(|e| e.title()).collect();
    assert_eq!(titles.iter().filter(|t| *t == "Local").count(), 1);
    assert!(!titles.contains(&"Local Thing".to_string()));
    assert!(titles.contains(&"Tidewater Saga".to_string()));
}
