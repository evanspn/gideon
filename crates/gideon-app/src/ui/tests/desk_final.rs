//! The last Kobo screens gone from the desktop window: the Internet
//! Archive's results and Saved words scroll, the typed screens are small
//! sheets, the book-file and highlight sheets are menus at the click, Discover
//! and a source's listings are desktop lists, and no list keeps a blank strip
//! over its rows.

use super::*;

const NOW: u64 = 1_773_489_600;

/// A display that keeps the last colour frame, for screenshots.
struct ShotDisplay {
    gray: MemoryDisplay,
    rgb: Option<RgbPage>,
}

impl Display for ShotDisplay {
    fn width(&self) -> u32 {
        self.gray.width()
    }
    fn height(&self) -> u32 {
        self.gray.height()
    }
    fn blit(&mut self, page: &GrayPage, offset_y: u32) -> gideon_device::Result<()> {
        self.rgb = Some(RgbPage::from_gray(page));
        self.gray.blit(page, offset_y)
    }
    fn blit_rgb(&mut self, page: &RgbPage, offset_y: u32) -> gideon_device::Result<()> {
        self.rgb = Some(page.clone());
        self.gray.blit_rgb(page, offset_y)
    }
    fn overlay(&mut self, page: &GrayPage, x: u32, y: u32) -> gideon_device::Result<()> {
        self.gray.overlay(page, x, y)
    }
    fn flush(&mut self, mode: RefreshMode) -> gideon_device::Result<()> {
        self.gray.flush(mode)
    }
}

type ShotApp = UiApp<ShotDisplay, FakeInput, FakeGateway>;

fn src(id: &str, name: &str) -> SourceEntry {
    SourceEntry {
        id: id.into(),
        name: name.into(),
    }
}

fn manga(i: usize) -> MangaEntry {
    MangaEntry {
        id: format!("m{i}"),
        title: format!("Harbour Tale {i}"),
        cover_url: None,
    }
}

fn ia_feed(n: usize) -> gateway::BookFeed {
    gateway::BookFeed {
        title: "Internet Archive".into(),
        entries: (0..n)
            .map(|i| gateway::BookEntry {
                title: format!("A Field Guide to Moss, volume {}", i + 1),
                detail: Some("Rosa Lind".into()),
                year: Some(format!("{}", 1900 + i)),
                ..Default::default()
            })
            .collect(),
        total: Some(n as u64),
        ..Default::default()
    }
}

fn saved_words(n: usize) -> Vec<gideon_core::SavedWord> {
    (0..n)
        .map(|i| gideon_core::SavedWord {
            word: format!("lantern{i}"),
            gloss: "a light in a case".into(),
            context: "The lantern swung.".into(),
            book: "Rosa Lind/moss.epub".into(),
            title: "Field Guide to Moss".into(),
            saved_at: NOW - 600 * i as u64,
            ..Default::default()
        })
        .collect()
}

/// A rich enough window for every screen: a manga series, an EPUB with a
/// chapter of prose, a PDF, and sources.
fn shot_app(root: &Path) -> ShotApp {
    let lib = root.join("Manga");
    for i in 1..=40 {
        make_cbz(&lib.join(format!("Long/Chapter {i}.cbz")), 1);
    }
    let books = root.join("Books");
    let paras: Vec<&str> = super::reader_tools::PROSE
        .iter()
        .cycle()
        .take(18)
        .copied()
        .collect();
    super::library_tabs::make_epub_with(
        &books.join("Rosa Lind/moss.epub"),
        "The Harbour Wall",
        "Rosa Lind",
        &[("Chapter IV", &paras)],
    );
    std::fs::create_dir_all(books.join("Rosa Lind")).unwrap();
    std::fs::write(books.join("Rosa Lind/Field Guide.pdf"), b"%PDF-1.4\n").unwrap();
    let gateway = FakeGateway {
        installed: RefCell::new(
            (0..14)
                .map(|i| src(&format!("s{i}"), &format!("Source number {i}")))
                .collect(),
        ),
        mangas: Ok((0..40).map(manga).collect()),
        ..FakeGateway::default()
    };
    let mut app = UiApp::new(
        ShotDisplay {
            gray: MemoryDisplay::new(1440, 900),
            rgb: None,
        },
        FakeInput::new(vec![]),
        gateway,
        lib,
    )
    .with_books_dir(books)
    .with_settings_dir(root.join("settings"))
    .with_clock(|| NOW)
    .with_online_probe(Box::new(|| true))
    .with_start(StartScreen::Library)
    .with_desktop_layout(true)
    .with_desktop_scale_factor(1.0);
    app.render_once().unwrap();
    app
}

fn save(app: &ShotApp, out: &Path, name: &str) {
    let rgb = app.display().rgb.clone().expect("a frame");
    image::RgbImage::from_raw(rgb.width, rgb.height, rgb.pixels)
        .unwrap()
        .save(out.join(format!("{name}.png")))
        .unwrap();
}

/// Every screen this change touches, light and dark, at 1440x900:
/// `GIDEON_SHOTS=<dir> cargo test -p gideon-app -- --ignored desk_final::shots`.
#[test]
#[ignore]
fn shots() {
    let Some(out) = std::env::var_os("GIDEON_SHOTS") else {
        return;
    };
    let out = PathBuf::from(out);
    std::fs::create_dir_all(&out).unwrap();
    for dark in [false, true] {
        let tag = if dark { "dark" } else { "light" };
        let tmp = tempfile::tempdir().unwrap();
        let mut app = shot_app(tmp.path());
        let _ = app.desk_event(UiEvent::Appearance { dark });
        let at = |app: &mut ShotApp, stack: Vec<Screen>| {
            app.sheet = None;
            app.stack = stack;
            app.render_current(RefreshMode::Full).unwrap();
        };

        // 1. The Internet Archive's results; Saved words.
        at(
            &mut app,
            vec![
                Screen::Home,
                Screen::BookResults {
                    query: "moss".into(),
                    feed: ia_feed(30),
                    page: 0,
                    error: None,
                },
            ],
        );
        save(&app, &out, &format!("ia-results-{tag}"));
        if app.desk.is_some() {
            let g = app.desk_geom().unwrap();
            click(&mut app, g.content.x + 300, g.content.y + 150);
            save(&app, &out, &format!("ia-book-{tag}"));
            app.sheet = None;
        }
        at(
            &mut app,
            vec![
                Screen::Home,
                Screen::Words {
                    entries: saved_words(40),
                    book: None,
                    this_book: false,
                    page: 0,
                },
            ],
        );
        save(&app, &out, &format!("words-{tag}"));
        if app.desk.is_some() {
            let g = app.desk_geom().unwrap();
            click(&mut app, g.content.x + 300, g.content.y + 150);
            save(&app, &out, &format!("word-{tag}"));
            app.sheet = None;
        }

        // 2. The typed screens.
        at(&mut app, vec![Screen::Stats]);
        app.push(Screen::NewProfile {
            name: "Reading group".into(),
        })
        .unwrap();
        save(&app, &out, &format!("new-profile-{tag}"));
        at(&mut app, vec![Screen::Stats]);
        app.push(Screen::AccountEmail {
            email: "reader@example.com".into(),
        })
        .unwrap();
        save(&app, &out, &format!("account-email-{tag}"));
        at(&mut app, vec![Screen::Stats]);
        app.push(Screen::ConvertDefault {
            name: String::new(),
        })
        .unwrap();
        save(&app, &out, &format!("name-default-{tag}"));

        // 3. The PDF's sheet, and the highlight sheet.
        app.stack = vec![Screen::Stats];
        let _ = app.desk_goto(crate::ui::desk::Dest::Books);
        let pdf = app
            .desk_entries()
            .into_iter()
            .find(|e| e.title().contains("Field Guide"))
            .expect("the PDF is listed");
        let menu = crate::ui::desk::Menu {
            key: pdf.key(),
            title: String::new(),
            rows: vec![(
                "Open".into(),
                String::new(),
                crate::ui::desk::MenuAction::Open,
            )],
            rect: crate::ui::desk::Rect::new(0, 0, 1, 1),
            hot: None,
        };
        let _ = app.desk_menu_activate(&menu, 0);
        save(&app, &out, &format!("pdf-{tag}"));
        app.sheet = None;
        if let Some(desk) = app.desk.as_mut() {
            desk.menu = None;
        }
        let book = gideon_core::books::scan(&tmp.path().join("Books"))
            .unwrap()
            .into_iter()
            .find(|b| b.format == "epub")
            .unwrap();
        app.stack = vec![Screen::Stats];
        app.open_book_reader(book).unwrap();
        // "The harbour was quiet ... the boats", in window points.
        let g = app.desk_geom().unwrap();
        let _ = app.hold_in_reader(200 - g.content.x, 148 - g.content.y);
        let _ = app.drag_selection(560 - g.content.x, 172 - g.content.y, true);
        save(&app, &out, &format!("highlight-{tag}"));
        app.sheet = None;
        app.selection = None;
        if let Some(desk) = app.desk.as_mut() {
            desk.menu = None;
        }

        // 4. Discover, a source's listings, a listing.
        at(&mut app, vec![Screen::Home]);
        save(&app, &out, &format!("discover-{tag}"));
        at(
            &mut app,
            vec![
                Screen::Home,
                Screen::Listings {
                    source: src("s0", "Source number 0"),
                },
            ],
        );
        save(&app, &out, &format!("listings-{tag}"));
        at(
            &mut app,
            vec![
                Screen::Home,
                Screen::Listings {
                    source: src("s0", "Source number 0"),
                },
                Screen::MangaList {
                    source: src("s0", "Source number 0"),
                    listing: "Popular".into(),
                    mangas: (0..40).map(manga).collect(),
                    page: 0,
                },
            ],
        );
        save(&app, &out, &format!("manga-list-{tag}"));

        // 5. A long list's top.
        at(
            &mut app,
            vec![
                Screen::Home,
                Screen::Sources {
                    rows: (0..30)
                        .map(|i| {
                            SourceRow::Installed(src(&format!("s{i}"), &format!("Source {i}")))
                        })
                        .collect(),
                    page: 0,
                },
            ],
        );
        save(&app, &out, &format!("sources-{tag}"));
    }
}

fn done(r: crate::ui::desk::Routed) {
    match r {
        crate::ui::desk::Routed::Done(r) => {
            r.unwrap();
        }
        crate::ui::desk::Routed::Pass(e) => panic!("the shell handles {e:?}"),
    }
}

fn key(app: &mut ShotApp, key: DeskKey) {
    done(app.desk_event(UiEvent::Key {
        key,
        mods: Mods::NONE,
    }));
}

/// A click in the window: what the desktop passes on reaches the Kobo
/// screen, as the event loop does.
fn click(app: &mut ShotApp, x: u32, y: u32) {
    match app.desk_event(UiEvent::Tap { x, y }) {
        crate::ui::desk::Routed::Done(r) => {
            r.unwrap();
        }
        crate::ui::desk::Routed::Pass(UiEvent::Tap { x, y }) => {
            app.handle_tap(x, y).unwrap();
        }
        crate::ui::desk::Routed::Pass(e) => panic!("unexpected {e:?}"),
    }
}

fn scroll(app: &mut ShotApp, dy: i32) {
    done(app.desk_event(UiEvent::Scroll { x: 800, y: 400, dy }));
}

fn menu_labels(app: &ShotApp) -> Vec<String> {
    app.desk
        .as_ref()
        .and_then(|d| d.menu.as_ref())
        .map(|m| m.rows.iter().map(|r| r.0.clone()).collect())
        .unwrap_or_default()
}

use gideon_device::{DeskKey, Mods};

#[test]
fn the_archive_results_and_saved_words_scroll_with_no_footer_pager() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = shot_app(tmp.path());
    app.stack = vec![
        Screen::Home,
        Screen::BookResults {
            query: "moss".into(),
            feed: ia_feed(30),
            page: 0,
            error: None,
        },
    ];
    app.render_current(RefreshMode::Full).unwrap();
    let l = app.layout;
    let rh = book_search::result_row_h(&l);
    assert_eq!(app.desk_list_rows(), Some(30));
    assert_eq!(
        app.desk_list_max_scroll(),
        30 * rh + rh / 2 - l.height,
        "one list, from the top of the window"
    );
    // No "‹ Prev · 1 / 3 · Next ›" footer: the window's foot is rows.
    let g = app.desk_geom().unwrap();
    let foot = g.content.y + l.nav_top() + l.nav_h / 2;
    let ink = (g.content.x..g.content.right())
        .filter(|&x| app.display().gray.pixel(x, foot) < 0x80)
        .count();
    let row_ink = (g.content.x..g.content.right())
        .filter(|&x| app.display().gray.pixel(x, g.content.y + rh / 2) < 0x80)
        .count();
    assert!(ink < row_ink, "a row, not the pager, at the foot");

    // The wheel moves it partially; a click opens the row drawn under it.
    app.display_mut().gray.flushes.clear();
    scroll(&mut app, (10 * rh) as i32);
    assert_eq!(app.desk_list_scroll(), 10 * rh);
    assert_eq!(app.display().gray.flushes, vec![RefreshMode::Partial]);
    click(&mut app, g.content.x + 400, g.content.y + rh / 2);
    match &app.sheet {
        Some(Sheet::BookDownload { entry, .. }) => {
            assert_eq!(entry.title, "A Field Guide to Moss, volume 11");
        }
        other => panic!("the 11th book's sheet, got {other:?}"),
    }
    // A popover at the click, not a Kobo sheet across the window's foot.
    let (pop, _) = app.desk_popover_rect(&g).unwrap();
    assert_eq!(pop.x, g.content.x + 400);
    assert!(pop.y > g.content.y + rh / 2 && pop.bottom() < g.height);
    assert_eq!(
        app.display()
            .gray
            .pixel(g.content.x + 10, g.content.bottom() - 10),
        0xFF
    );
    // A click outside it closes it.
    click(&mut app, g.content.x + 10, g.content.bottom() - 10);
    assert!(app.sheet.is_none());

    // Saved words: the tabs stay over the rows, and scroll away with them.
    app.stack = vec![
        Screen::Home,
        Screen::Words {
            entries: saved_words(40),
            book: None,
            this_book: false,
            page: 0,
        },
    ];
    app.render_current(RefreshMode::Full).unwrap();
    let wh = words::word_row_h(&l);
    assert_eq!(app.desk_list_rows(), Some(40));
    assert_eq!(
        app.desk_list_max_scroll(),
        l.title_h + 40 * wh + wh / 2 - l.height
    );
    key(&mut app, DeskKey::End);
    assert_eq!(app.desk_list_scroll(), app.desk_list_max_scroll());
    // The last row is the last word, on the Kobo's fourth page.
    let bottom = l.height - wh / 2 - 4;
    click(&mut app, g.content.x + 300, g.content.y + bottom);
    match &app.sheet {
        Some(Sheet::SavedWord { word }) => assert_eq!(word.word, "lantern39"),
        other => panic!("the last word's sheet, got {other:?}"),
    }
    // Near the window's foot, the popover opens above the click.
    let (pop, _) = app.desk_popover_rect(&g).unwrap();
    assert!(pop.bottom() <= g.content.y + bottom);
}

#[test]
fn typed_screens_are_sheets_over_the_window_with_return_and_esc() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = shot_app(tmp.path());
    let _ = app.desk_goto(crate::ui::desk::Dest::Today);
    let under = app.stack.clone();
    let _ = app
        .desk_window_menu_action(&crate::ui::desk::MenuAction::NewProfile)
        .unwrap();
    assert!(app.desk_dialog_open());
    // The window it covers is still drawn, dimmed, around the sheet.
    let g = app.desk_geom().unwrap();
    let lay = app.desk_dialog_layout(&g).unwrap();
    assert!(
        app.display().gray.pixel(100, 600) < 0xC0,
        "the sidebar, dimmed"
    );
    assert_eq!(
        app.display()
            .gray
            .pixel(lay.panel.x + 4, lay.panel.bottom() - 4),
        0xFF,
        "the sheet itself is not"
    );
    // A click behind it does nothing; ⌘2 waits for it.
    click(&mut app, 100, 128);
    done(app.desk_event(UiEvent::Key {
        key: DeskKey::Char('2'),
        mods: Mods {
            cmd: true,
            ..Mods::NONE
        },
    }));
    assert!(app.desk_dialog_open());
    // Esc is Cancel.
    key(&mut app, DeskKey::Escape);
    assert!(!app.desk_dialog_open());
    assert_eq!(app.stack.len(), under.len());

    // Typed, then Return: the profile is made and switched to.
    let _ = app
        .desk_window_menu_action(&crate::ui::desk::MenuAction::NewProfile)
        .unwrap();
    for c in "Club".chars() {
        key(&mut app, DeskKey::Char(c));
    }
    match app.stack.last() {
        Some(Screen::NewProfile { name }) => assert_eq!(name, "Club"),
        other => panic!("{other:?}"),
    }
    key(&mut app, DeskKey::Enter);
    assert!(!app.desk_dialog_open());
    assert_eq!(app.active_profile, "Club");

    // Sign-in: the email's sheet, Tab on to the password's, masked; the
    // buttons are clickable.
    app.push(Screen::AccountEmail {
        email: String::new(),
    })
    .unwrap();
    for c in "a@b.c".chars() {
        key(&mut app, DeskKey::Char(c));
    }
    key(&mut app, DeskKey::Tab);
    assert!(matches!(
        app.stack.last(),
        Some(Screen::AccountPassword { email, .. }) if email == "a@b.c"
    ));
    assert!(app.desk_dialog_open());
    let lay = app.desk_dialog_layout(&g).unwrap();
    click(
        &mut app,
        lay.cancel.x + lay.cancel.w / 2,
        lay.cancel.y + lay.cancel.h / 2,
    );
    assert!(matches!(
        app.stack.last(),
        Some(Screen::AccountEmail { .. })
    ));
}

#[test]
fn a_pdf_and_a_highlight_open_menus_at_the_click() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = shot_app(tmp.path());
    let _ = app.desk_goto(crate::ui::desk::Dest::Books);
    let pdf = app
        .desk_entries()
        .into_iter()
        .find(|e| e.title().contains("Field Guide"))
        .unwrap();
    let menu = crate::ui::desk::Menu {
        key: pdf.key(),
        title: String::new(),
        rows: vec![(
            "Open".into(),
            String::new(),
            crate::ui::desk::MenuAction::Open,
        )],
        rect: crate::ui::desk::Rect::new(0, 0, 1, 1),
        hot: None,
    };
    app.desk_menu_activate(&menu, 0).unwrap();
    assert!(app.sheet.is_none(), "no Kobo sheet");
    assert_eq!(
        menu_labels(&app),
        [
            "Open with Default App",
            "Mark as finished",
            "Delete this book",
            "Show in Finder"
        ]
    );
    // At the item: its top-left corner is inside the PDF's row.
    let anchor = app.desk_entry_anchor(&pdf).unwrap();
    let rect = app.desk.as_ref().unwrap().menu.as_ref().unwrap().rect;
    assert_eq!((rect.x, rect.y), anchor);
    // Return opens it in the Mac's app for PDFs.
    crate::ui::desk::extras::OPENED.with(|o| o.borrow_mut().clear());
    key(&mut app, DeskKey::Enter);
    let opened = crate::ui::desk::extras::OPENED.with(|o| o.borrow().clone());
    assert_eq!(opened.len(), 1);
    assert!(opened[0].ends_with("Rosa Lind/Field Guide.pdf"));

    // Deleting it asks, as a menu where it was chosen (the menu opens
    // on its first row).
    app.desk_menu_activate(&menu, 0).unwrap();
    key(&mut app, DeskKey::Down);
    key(&mut app, DeskKey::Down);
    key(&mut app, DeskKey::Enter);
    assert!(app.sheet.is_none());
    assert_eq!(menu_labels(&app), ["Delete this book", "Cancel"]);
    key(&mut app, DeskKey::Escape);
    assert!(tmp.path().join("Books/Rosa Lind/Field Guide.pdf").exists());

    // A selection in a book: the highlight's choices, at the end of the
    // drag.
    let book = gideon_core::books::scan(&tmp.path().join("Books"))
        .unwrap()
        .into_iter()
        .find(|b| b.format == "epub")
        .unwrap();
    app.open_book_reader(book).unwrap();
    let g = app.desk_geom().unwrap();
    let (x0, y0, x1, y1) = (200, 148, 560, 172);
    let _ = app.hold_in_reader(x0 - g.content.x, y0 - g.content.y);
    let _ = app.desk_event(UiEvent::Swipe { x0, y0, x1, y1 });
    let _ = app.drag_selection(x1 - g.content.x, y1 - g.content.y, true);
    assert!(app.sheet.is_none(), "no Kobo sheet");
    assert_eq!(
        menu_labels(&app),
        ["Yellow", "Blue", "Pink", "Define", "Add a note\u{2026}"]
    );
    // The selection is a grey wash under black words, not inverted.
    let marks = app.page_marks();
    let (r, _) = marks
        .iter()
        .find(|(_, m)| *m == crate::ui::highlights::Mark::Selected)
        .unwrap();
    let page = app.compose_current().unwrap();
    let px: Vec<u8> = (r.1..r.1 + r.3)
        .flat_map(|y| (r.0..r.0 + r.2).map(move |x| (x, y)))
        .map(|(x, y)| page.pixel(x, y))
        .collect();
    assert!(px.contains(&crate::ui::highlights::SELECTION_WASH));
    assert!(px
        .iter()
        .all(|&p| p <= crate::ui::highlights::SELECTION_WASH));
    assert!(px.iter().any(|&p| p < 0x40), "black words");
    let rect = app.desk.as_ref().unwrap().menu.as_ref().unwrap().rect;
    assert_eq!((rect.x, rect.y), (x1, y1));
    // Blue: saved in blue, the menu and the selection gone.
    key(&mut app, DeskKey::Down);
    key(&mut app, DeskKey::Down);
    key(&mut app, DeskKey::Enter);
    let places = gideon_core::BookPlaces::load(&tmp.path().join("Books"));
    let key_path = "Rosa Lind/moss.epub";
    assert_eq!(places.highlights(key_path).len(), 1);
    assert_eq!(places.highlights(key_path)[0].color, "blue");
    assert!(app.selection.is_none());
    assert!(app.desk.as_ref().unwrap().menu.is_none());

    // Esc dismisses another without saving, and clears the selection.
    let _ = app.hold_in_reader(x0 - g.content.x, y0 - g.content.y + 240);
    let _ = app.desk_event(UiEvent::Swipe { x0, y0, x1, y1 });
    let _ = app.drag_selection(x1 - g.content.x, y1 - g.content.y + 240, true);
    assert!(!menu_labels(&app).is_empty());
    key(&mut app, DeskKey::Escape);
    assert!(app.selection.is_none());
    let places = gideon_core::BookPlaces::load(&tmp.path().join("Books"));
    assert_eq!(places.highlights(key_path).len(), 1);
}

#[test]
fn discover_and_a_sources_listings_scroll_as_desktop_lists() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = shot_app(tmp.path());
    app.gateway.installed.replace(
        (0..40)
            .map(|i| src(&format!("s{i}"), &format!("Source number {i}")))
            .collect(),
    );
    let _ = app.desk_goto(crate::ui::desk::Dest::Discover);
    let l = app.layout;
    assert!(app.desk_discover_max_scroll() > 0, "40 sources overflow");
    // The wheel, by the pixel; End to the last source, which opens.
    app.display_mut().gray.flushes.clear();
    scroll(&mut app, 50);
    assert_eq!(app.desk_discover_scroll(), 50);
    assert_eq!(app.display().gray.flushes, vec![RefreshMode::Partial]);
    key(&mut app, DeskKey::End);
    assert_eq!(app.desk_discover_scroll(), app.desk_discover_max_scroll());
    let g = app.desk_geom().unwrap();
    // The last row ends a pad above the window's foot.
    let y = g.content.bottom() - l.pad - l.row_h / 2;
    click(&mut app, g.content.x + 200, y);
    match app.stack.last() {
        Some(Screen::Listings { source }) => assert_eq!(source.name, "Source number 39"),
        other => panic!("the last source's listings, got {other:?}"),
    }
    // Listings is a desktop list: it scrolls (three rows fit), rows from
    // the top, and a click reaches its row.
    assert_eq!(app.desk_list_rows(), Some(3));
    assert_eq!(
        app.desk_list_point(10, l.row_h + 3),
        Some((10, l.title_h + l.row_h + 3))
    );
    // Search…: a sheet over the listings, Return runs it.
    click(
        &mut app,
        g.content.x + 200,
        g.content.y + 2 * l.row_h + l.row_h / 2,
    );
    assert!(matches!(app.stack.last(), Some(Screen::Search { .. })));
    assert!(app.desk_dialog_open());
    for c in "Long".chars() {
        key(&mut app, DeskKey::Char(c));
    }
    key(&mut app, DeskKey::Enter);
    // (Nothing found is a message, an alert sheet of its own.)
    assert!(!app.desk_dialog_open() || matches!(app.stack.last(), Some(Screen::Message { .. })));
    assert!(!matches!(app.stack.last(), Some(Screen::Search { .. })));
    while matches!(app.stack.last(), Some(s) if !matches!(s, Screen::Listings { .. })) {
        app.stack.pop();
    }
    // Back to Discover: where it was.
    let _ = app.desk_back();
    assert_eq!(app.desk_discover_scroll(), app.desk_discover_max_scroll());
}

#[test]
fn a_scrolling_list_starts_at_the_top_of_the_window_with_no_blank_strip() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = shot_app(tmp.path());
    // (A source's listing is drawn with covers now: `desk_audit`.)
    app.stack = vec![
        Screen::Home,
        Screen::Sources {
            rows: (0..40)
                .map(|i| SourceRow::Installed(src(&format!("s{i}"), &format!("Source {i}"))))
                .collect(),
            page: 0,
        },
    ];
    app.render_current(RefreshMode::Full).unwrap();
    let l = app.layout;
    let g = app.desk_geom().unwrap();
    // The first row's title is drawn in the band the strip used to take.
    let ink = (g.content.y..g.content.y + l.title_h)
        .flat_map(|y| (g.content.x..g.content.x + 300).map(move |x| (x, y)))
        .filter(|&(x, y)| app.display().gray.pixel(x, y) < 0x80)
        .count();
    assert!(ink > 20, "the first row is at the top");
    // And its hairline ends the first row there.
    assert!(
        app.display()
            .gray
            .pixel(g.content.x + 600, g.content.y + l.row_h - 1)
            < 0xFF
    );
    // A click in that band is the first row.
    assert_eq!(app.desk_list_point(10, 5), Some((10, l.title_h + 5)));
    // The Kobo's own layout keeps its strip (its pager and title).
    let kobo = UiLayout::new(1264, 1680);
    assert!(!kobo.desk && kobo.title_h > 0);
}
