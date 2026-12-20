//! The last Kobo-styled screens an audit found in the desktop window:
//! messages and the update prompt are alert sheets, removing a source asks
//! in a confirm sheet, a chapter's ⋮ menu is a menu at the click, the source
//! lists (Popular, a search's results, a source's listing) show covers as
//! the Library does, and a book catalogue's search is a sheet with its
//! recent searches.

use super::*;
use gideon_device::{DeskKey, Mods};

const NOW: u64 = 1_773_489_600;

/// The accent of the default appearance (Ink & Rust).
const ACCENT: [u8; 3] = [0xA8, 0x5F, 0x38];

/// A display that keeps the last colour frame, for pixels and screenshots.
struct RgbDisplay {
    gray: MemoryDisplay,
    rgb: Option<RgbPage>,
}

impl Display for RgbDisplay {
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

type AuditApp = UiApp<RgbDisplay, FakeInput, FakeGateway>;

fn src(id: &str, name: &str) -> SourceEntry {
    SourceEntry {
        id: id.into(),
        name: name.into(),
    }
}

fn cover_url(i: usize) -> String {
    format!("https://covers.example/m{i}.jpg")
}

fn manga(i: usize) -> MangaEntry {
    let titles = [
        "Harbour Lights",
        "The Moss Road",
        "Ember and Tide",
        "Quill of the North",
        "Bramble Keep",
        "Cinder Fathom",
    ];
    MangaEntry {
        id: format!("m{i}"),
        title: format!("{} {}", titles[i % titles.len()], i / titles.len() + 1),
        cover_url: Some(cover_url(i)),
    }
}

/// A window with a manga series of 12 chapters on disk, two installed
/// sources, and a source whose listings and searches answer with manga.
fn audit_app(root: &Path) -> AuditApp {
    let lib = root.join("Manga");
    for i in 1..=12 {
        make_cbz(&lib.join(format!("Long/Chapter {i}.cbz")), 1);
    }
    let gateway = FakeGateway {
        installed: RefCell::new(vec![src("s0", "Harbour Scans"), src("s1", "Moss Comics")]),
        mangas: Ok((0..24).map(manga).collect()),
        popular: Ok((0..24).map(manga).collect()),
        search_results: Ok((0..6).map(manga).collect()),
        dmg_latest: Some("9.9.9"),
        ..FakeGateway::default()
    };
    let mut app = UiApp::new(
        RgbDisplay {
            gray: MemoryDisplay::new(1440, 900),
            rgb: None,
        },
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
    .with_desktop_scale_factor(1.0)
    .with_updates(false)
    .with_dmg_updates(false);
    app.render_once().unwrap();
    app
}

/// A cover with something on it (not one flat colour): a red gradient.
fn write_cover(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let img = image::RgbImage::from_fn(60, 90, |x, y| {
        image::Rgb([200 + (x % 40) as u8, (y % 30) as u8, 20])
    });
    img.save_with_format(path, image::ImageFormat::Jpeg)
        .unwrap();
}

/// Where the desktop keeps a fetched cover for `url` (as `desk::covers`
/// names it: FNV-1a 64 of the URL).
fn cache_path(app: &AuditApp, url: &str) -> PathBuf {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for b in url.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    app.library_dir
        .join(".gideon")
        .join("covers")
        .join(format!("{h:016x}.jpg"))
}

fn pixel(app: &AuditApp, x: u32, y: u32) -> [u8; 3] {
    let rgb = app.display().rgb.as_ref().expect("a frame");
    let i = ((y * rgb.width + x) * 3) as usize;
    [rgb.pixels[i], rgb.pixels[i + 1], rgb.pixels[i + 2]]
}

fn near(a: [u8; 3], b: [u8; 3], tol: u8) -> bool {
    (0..3).all(|i| a[i].abs_diff(b[i]) <= tol)
}

fn route(app: &mut AuditApp, event: UiEvent) {
    match app.desk_event(event) {
        crate::ui::desk::Routed::Done(r) => {
            r.unwrap();
        }
        crate::ui::desk::Routed::Pass(UiEvent::Tap { x, y }) => {
            app.handle_tap(x, y).unwrap();
        }
        crate::ui::desk::Routed::Pass(UiEvent::LongPress { x, y }) => {
            app.handle_long_press(x, y).unwrap();
        }
        crate::ui::desk::Routed::Pass(e) => panic!("the shell handles {e:?}"),
    }
}

fn click(app: &mut AuditApp, x: u32, y: u32) {
    route(app, UiEvent::Tap { x, y });
}

fn key(app: &mut AuditApp, key: DeskKey) {
    route(
        app,
        UiEvent::Key {
            key,
            mods: Mods::NONE,
        },
    );
}

fn save(app: &AuditApp, out: &Path, name: &str) {
    let rgb = app.display().rgb.clone().expect("a frame");
    image::RgbImage::from_raw(rgb.width, rgb.height, rgb.pixels)
        .unwrap()
        .save(out.join(format!("{name}.png")))
        .unwrap();
}

/// Open Long's chapters (the downloaded list) from the Library.
fn open_long_chapters(app: &mut AuditApp) {
    let _ = app.desk_goto(crate::ui::desk::Dest::Manga);
    let entry = app
        .desk_entries()
        .into_iter()
        .find(|e| e.title().contains("Long"))
        .expect("Long is listed");
    let crate::ui::desk::Entry::Series(card) = entry else {
        panic!("a series");
    };
    app.desk_open_chapters(&card).unwrap();
}

/// Where chapter row `row`'s ⋮ button is, in the window.
fn kebab_at(app: &AuditApp, row: u32) -> (u32, u32) {
    let g = app.desk_geom().unwrap();
    let l = app.layout;
    (
        g.content.x + chapter_kebab_x(&l) + 2,
        g.content.y + row * l.row_h + l.row_h / 2,
    )
}

/// The screens this change touches, light and dark, at 1440x900:
/// `GIDEON_SHOTS=<dir> cargo test -p gideon-app -- --ignored desk_audit::shots`.
/// (It drives the window only through what the app had before the change,
/// so the same test renders the "before" shots on the old code.)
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
        let mut app = audit_app(tmp.path());
        let _ = app.desk_event(UiEvent::Appearance { dark });
        // Covers for most of the source lists' first rows, one of them a
        // series already in the library.
        for i in [0, 1, 2, 4, 5, 6, 7, 9, 10] {
            write_cover(&cache_path(&app, &cover_url(i)));
        }
        let at = |app: &mut AuditApp, stack: Vec<Screen>| {
            app.sheet = None;
            app.stack = stack;
            app.render_current(RefreshMode::Full).unwrap();
        };

        // 1. An error, and the update prompt.
        at(&mut app, vec![Screen::Home]);
        app.push(Screen::Message {
            title: "Error".into(),
            body: "failed to load Popular from Harbour Scans: the source answered \
                   with an error (503 Service Unavailable). Try again in a moment."
                .into(),
        })
        .unwrap();
        save(&app, &out, &format!("message-{tag}"));
        at(&mut app, vec![Screen::Home]);
        app.push(Screen::UpdatePrompt {
            body: "gideon v9.9.9 is available.\nClick to Download, or Back for Not now.".into(),
        })
        .unwrap();
        save(&app, &out, &format!("update-prompt-{tag}"));

        // 2. Removing a source; a chapter's ⋮ menu.
        at(
            &mut app,
            vec![
                Screen::Home,
                Screen::Sources {
                    rows: vec![
                        SourceRow::Installed(src("s0", "Harbour Scans")),
                        SourceRow::Installed(src("s1", "Moss Comics")),
                    ],
                    page: 0,
                },
            ],
        );
        app.push(Screen::ConfirmRemoveSource {
            source: src("s0", "Harbour Scans"),
        })
        .unwrap();
        save(&app, &out, &format!("remove-source-{tag}"));
        at(&mut app, vec![Screen::Stats]);
        open_long_chapters(&mut app);
        let (x, y) = kebab_at(&app, 2);
        click(&mut app, x, y);
        save(&app, &out, &format!("chapter-menu-{tag}"));
        if let Some(desk) = app.desk.as_mut() {
            desk.menu = None;
        }

        // 3. The source lists.
        at(
            &mut app,
            vec![
                Screen::Home,
                Screen::Popular {
                    mangas: (0..24).map(manga).collect(),
                    page: 0,
                },
            ],
        );
        save(&app, &out, &format!("popular-{tag}"));
        at(
            &mut app,
            vec![
                Screen::Home,
                Screen::SearchResults {
                    query: "harbour".into(),
                    results: (0..6)
                        .map(|i| {
                            (
                                src(
                                    &format!("s{}", i % 2),
                                    ["Harbour Scans", "Moss Comics"][i % 2],
                                ),
                                manga(i),
                            )
                        })
                        .collect(),
                    tried: Vec::new(),
                    page: 0,
                },
            ],
        );
        save(&app, &out, &format!("search-results-{tag}"));
        at(
            &mut app,
            vec![
                Screen::Home,
                Screen::Listings {
                    source: src("s0", "Harbour Scans"),
                },
                Screen::MangaList {
                    source: src("s0", "Harbour Scans"),
                    listing: "Popular".into(),
                    mangas: (0..24).map(manga).collect(),
                    page: 0,
                },
            ],
        );
        save(&app, &out, &format!("manga-list-{tag}"));

        // 4. The Internet Archive's search, with recent searches.
        at(&mut app, vec![Screen::Home]);
        app.push(Screen::BookSearch {
            title: "Internet Archive".into(),
            search: gideon_sources::archive::search_link(),
            query: "moss".into(),
            recent: vec![
                "harbour lights".into(),
                "Rosa Lind".into(),
                "field guide".into(),
            ],
        })
        .unwrap();
        save(&app, &out, &format!("book-search-{tag}"));
    }
}

/// Look at the running update download until it has ended, as the event
/// loop's ticks do.
fn finish_download(app: &mut AuditApp) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.desk_update_running() {
        assert!(std::time::Instant::now() < deadline, "the download ends");
        app.desk_update_tick().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Wait until the fake download has reported `want`.
fn await_progress(app: &AuditApp, want: (u64, Option<u64>)) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.desk_update_progress() != Some(want) {
        assert!(std::time::Instant::now() < deadline, "progress arrives");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// An update app whose download reports `progress`, then waits on the
/// returned switch (or a cancel).
fn downloading_app(
    root: &Path,
    progress: Option<(u64, Option<u64>)>,
) -> (AuditApp, std::sync::Arc<std::sync::atomic::AtomicBool>) {
    let mut app = audit_app(root);
    let hold = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    app.gateway.dmg_progress = progress;
    app.gateway.dmg_hold = Some(std::sync::Arc::clone(&hold));
    app.stack = vec![Screen::Stats];
    app.push(Screen::UpdatePrompt {
        body: "gideon v9.9.9 is available.\nClick to Download, or Back for Not now.".into(),
    })
    .unwrap();
    (app, hold)
}

#[test]
fn the_update_download_is_a_progress_sheet_that_cancels() {
    use std::sync::atomic::Ordering;
    let tmp = tempfile::tempdir().unwrap();

    // The size is known: a determinate bar, filled to the share received.
    let (mut app, _hold) = downloading_app(tmp.path(), Some((12_400_000, Some(38_000_000))));
    key(&mut app, DeskKey::Enter);
    assert!(
        app.desk_update_running(),
        "Download starts it off the UI thread"
    );
    assert!(
        matches!(app.stack.last(), Some(Screen::UpdatePrompt { .. })),
        "no blank Kobo status page: the sheet stays"
    );
    await_progress(&app, (12_400_000, Some(38_000_000)));
    app.render_current(RefreshMode::Partial).unwrap();
    assert!(app.desk_dialog_open());
    let g = app.desk_geom().unwrap();
    let lay = app.desk_dialog_layout(&g).unwrap();
    let screen = app.stack.last().unwrap().clone();
    let (title, note, _, cancel) = app.dialog_words_now(&screen);
    assert_eq!(title, "Downloading gideon v9.9.9\u{2026}");
    assert_eq!(note, "12.4 MB of 38.0 MB");
    assert_eq!(cancel, Some("Cancel"));
    assert_eq!(lay.panel.y, g.toolbar.bottom(), "it hangs from the toolbar");
    assert!(lay.action.is_empty(), "no default button, Cancel alone");
    assert!(!lay.cancel.is_empty());
    let b = lay.progress;
    assert!(!b.is_empty(), "a progress bar");
    let mid = b.y + b.h / 2;
    // 12.4 of 38 MB is about a third: accent at a quarter, track at a half.
    assert!(near(pixel(&app, b.x + b.w / 4, mid), ACCENT, 6));
    assert!(near(pixel(&app, b.x + b.w / 2, mid), [0xE4; 3], 6));
    // The window behind is dimmed.
    assert!(pixel(&app, 5, g.height - 5)[0] < 0xC0);
    // Return does nothing: it is not a default button.
    key(&mut app, DeskKey::Enter);
    assert!(app.desk_update_running());
    // Esc cancels: the download stops and the window is back, with no
    // message and no Forward into the sheet.
    key(&mut app, DeskKey::Escape);
    assert!(!app.desk_update_running());
    assert!(matches!(app.stack.last(), Some(Screen::Stats)));
    assert!(app.desk.as_ref().unwrap().forward.is_empty());
    let saw = std::sync::Arc::clone(&app.gateway().dmg_saw_cancel);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !saw.load(Ordering::SeqCst) {
        assert!(std::time::Instant::now() < deadline, "the job stops");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    app.desk_update_tick().unwrap();
    assert!(matches!(app.stack.last(), Some(Screen::Stats)));

    // No size: a sliding segment that moves on, and the Cancel button
    // (⌘. too) cancels.
    let (mut app, _hold) = downloading_app(tmp.path(), None);
    key(&mut app, DeskKey::Enter);
    await_progress(&app, (0, None));
    let lay = app.desk_dialog_layout(&g).unwrap();
    let b = lay.progress;
    let mid = b.y + b.h / 2;
    let row = |app: &AuditApp| -> Vec<bool> {
        (b.x..b.right())
            .map(|x| near(pixel(app, x, mid), ACCENT, 6))
            .collect()
    };
    app.render_current(RefreshMode::Partial).unwrap();
    let first = row(&app);
    let lit = first.iter().filter(|&&on| on).count() as u32;
    assert!(lit > 0 && lit < b.w / 2, "a segment, not a filled bar");
    std::thread::sleep(std::time::Duration::from_millis(450));
    app.desk_update_tick().unwrap();
    assert_ne!(row(&app), first, "the segment slides");
    click(&mut app, lay.cancel.x + 5, lay.cancel.y + 5);
    assert!(!app.desk_update_running());
    assert!(matches!(app.stack.last(), Some(Screen::Stats)));
    let (mut app, _hold) = downloading_app(tmp.path(), None);
    key(&mut app, DeskKey::Enter);
    route(
        &mut app,
        UiEvent::Key {
            key: DeskKey::Char('.'),
            mods: Mods {
                cmd: true,
                ..Mods::NONE
            },
        },
    );
    assert!(!app.desk_update_running());
    assert!(matches!(app.stack.last(), Some(Screen::Stats)));

    // It finishes: the existing flow, the prompt gives way to the message,
    // an alert sheet of its own.
    let (mut app, hold) = downloading_app(tmp.path(), Some((5_000, Some(5_000))));
    key(&mut app, DeskKey::Enter);
    hold.store(false, Ordering::SeqCst);
    finish_download(&mut app);
    let Some(Screen::Message { title, body }) = app.stack.last() else {
        panic!("the download's message, got {:?}", app.stack.last());
    };
    assert_eq!(title, "Updates");
    assert!(
        body.contains("gideon-desktop-macos-arm64-v9.9.9.dmg"),
        "{body}"
    );
    assert_eq!(app.stack.len(), 2, "the prompt is gone");
    assert!(app.desk_dialog_open());

    // It fails: the failure is the alert sheet.
    let (mut app, hold) = downloading_app(tmp.path(), None);
    app.gateway.dmg_latest = None;
    key(&mut app, DeskKey::Enter);
    hold.store(false, Ordering::SeqCst);
    finish_download(&mut app);
    let Some(Screen::Message { body, .. }) = app.stack.last() else {
        panic!("the failure message, got {:?}", app.stack.last());
    };
    assert!(body.starts_with("The download failed"), "{body}");
    assert!(app.desk_dialog_open());
    let lay = app.desk_dialog_layout(&g).unwrap();
    assert!(lay.progress.is_empty(), "a plain alert again");
}

#[test]
fn messages_and_the_update_prompt_are_alert_sheets_with_an_accent_default_button() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = audit_app(tmp.path());
    app.stack = vec![Screen::Stats];
    app.render_current(RefreshMode::Full).unwrap();

    // An error: a sheet under the toolbar, the window dimmed, one button.
    app.push(Screen::Message {
        title: "Error".into(),
        body: "the source answered with an error".into(),
    })
    .unwrap();
    assert!(app.desk_dialog_open());
    let g = app.desk_geom().unwrap();
    let lay = app.desk_dialog_layout(&g).unwrap();
    assert!(lay.field.is_empty(), "an alert has no field");
    assert!(lay.cancel.is_empty(), "a message has only OK");
    assert_eq!(lay.panel.y, g.toolbar.bottom(), "it hangs from the toolbar");
    // The default button is the accent, with no black fill in it.
    let a = lay.action;
    assert!(near(pixel(&app, a.x + 3, a.y + 3), ACCENT, 6));
    let black = (a.y..a.bottom())
        .flat_map(|y| (a.x..a.right()).map(move |x| (x, y)))
        .filter(|&(x, y)| pixel(&app, x, y) == [0, 0, 0])
        .count();
    assert_eq!(black, 0, "not the Kobo's black button");
    // The message's words are on the sheet.
    let ink = (lay.note.y..lay.note.bottom())
        .flat_map(|y| (lay.note.x..lay.note.right()).map(move |x| (x, y)))
        .filter(|&(x, y)| pixel(&app, x, y)[0] < 0x60)
        .count();
    assert!(ink > 30, "the body is drawn");
    // The window behind is dimmed.
    assert!(pixel(&app, 5, g.height - 5)[0] < 0xC0);
    // Return is OK: back to the window, with no Forward into the message.
    key(&mut app, DeskKey::Enter);
    assert!(matches!(app.stack.last(), Some(Screen::Stats)));
    assert!(app.desk.as_ref().unwrap().forward.is_empty());
    // Esc dismisses one too.
    app.push(Screen::Message {
        title: "Updates".into(),
        body: "You're up to date.".into(),
    })
    .unwrap();
    key(&mut app, DeskKey::Escape);
    assert!(matches!(app.stack.last(), Some(Screen::Stats)));

    // The update prompt: Not now and Download (the default, in the accent).
    let prompt = Screen::UpdatePrompt {
        body: "gideon v9.9.9 is available.\nClick to Download, or Back for Not now.".into(),
    };
    app.push(prompt.clone()).unwrap();
    let lay = app.desk_dialog_layout(&g).unwrap();
    assert!(!lay.cancel.is_empty());
    assert_eq!(
        lay.note_lines,
        vec!["gideon v9.9.9 is available.".to_string()]
    );
    assert!(near(
        pixel(&app, lay.action.x + 3, lay.action.y + 3),
        ACCENT,
        6
    ));
    click(&mut app, lay.cancel.x + 5, lay.cancel.y + 5);
    assert!(matches!(app.stack.last(), Some(Screen::Stats)));
    assert_eq!(
        app.gateway().dmg_downloads.get(),
        0,
        "Not now downloads nothing"
    );
    app.push(prompt).unwrap();
    key(&mut app, DeskKey::Enter);
    assert_eq!(app.gateway().dmg_downloads.get(), 1);
    finish_download(&mut app);
    // What the download says is an alert of its own.
    assert!(matches!(app.stack.last(), Some(Screen::Message { title, .. }) if title == "Updates"));
    assert!(app.desk_dialog_open());

    // The Kobo still shows the full-screen message.
    let kobo = UiLayout::new(1264, 1680);
    assert!(!kobo.desk);
}

#[test]
fn removing_a_source_asks_in_a_sheet_and_a_chapters_menu_opens_at_the_click() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = audit_app(tmp.path());
    app.stack = vec![
        Screen::Home,
        Screen::Sources {
            rows: vec![
                SourceRow::Installed(src("s0", "Harbour Scans")),
                SourceRow::Installed(src("s1", "Moss Comics")),
            ],
            page: 0,
        },
    ];
    app.render_current(RefreshMode::Full).unwrap();
    let g = app.desk_geom().unwrap();
    let l = app.layout;
    let row0 = (g.content.x + 200, g.content.y + l.row_h / 2);

    // A right-click on a source: Remove? as a confirm sheet.
    route(
        &mut app,
        UiEvent::ContextClick {
            x: row0.0,
            y: row0.1,
        },
    );
    assert!(matches!(
        app.stack.last(),
        Some(Screen::ConfirmRemoveSource { .. })
    ));
    assert!(app.desk_dialog_open());
    let lay = app.desk_dialog_layout(&g).unwrap();
    assert!(lay.field.is_empty() && !lay.cancel.is_empty());
    assert!(near(
        pixel(&app, lay.action.x + 3, lay.action.y + 3),
        ACCENT,
        6
    ));
    // Esc keeps it.
    key(&mut app, DeskKey::Escape);
    assert!(matches!(app.stack.last(), Some(Screen::Sources { .. })));
    assert!(app.gateway().uninstalled.borrow().is_empty());
    // Remove removes it.
    route(
        &mut app,
        UiEvent::ContextClick {
            x: row0.0,
            y: row0.1,
        },
    );
    let lay = app.desk_dialog_layout(&g).unwrap();
    click(&mut app, lay.action.x + 5, lay.action.y + 5);
    assert_eq!(*app.gateway().uninstalled.borrow(), vec!["s0".to_string()]);
    assert!(matches!(app.stack.last(), Some(Screen::Sources { .. })));
    assert!(!app.desk_dialog_open());

    // A chapter's ⋮: a menu where the click was, over the chapter list.
    app.stack = vec![Screen::Stats];
    open_long_chapters(&mut app);
    assert!(matches!(
        app.stack.last(),
        Some(Screen::DownloadedChapters { .. })
    ));
    let depth = app.stack.len();
    let (x, y) = kebab_at(&app, 2);
    app.display_mut().gray.flushes.clear();
    click(&mut app, x, y);
    assert_eq!(app.stack.len(), depth, "no Kobo menu screen pushed");
    // A menu over a window that has not moved: no flash.
    assert_eq!(app.display().gray.flushes, vec![RefreshMode::Partial]);
    let menu = app.desk.as_ref().unwrap().menu.clone().expect("a menu");
    let labels: Vec<&str> = menu.rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(labels, ["Mark as read", "Delete download"]);
    // At the click (flipped left, as it is at the window's right edge).
    assert!(menu.rect.right() <= x + 1 && menu.rect.right() + 2 >= x);
    assert_eq!(menu.rect.y, y);
    // Mark as read, then the same menu offers Mark as unread.
    app.desk_menu_activate(&menu, 0).unwrap();
    assert!(app.desk.as_ref().unwrap().menu.is_none());
    assert!(matches!(
        app.stack.last(),
        Some(Screen::DownloadedChapters { .. })
    ));
    assert_eq!(app.stack.len(), depth);
    click(&mut app, x, y);
    let menu = app.desk.as_ref().unwrap().menu.clone().expect("a menu");
    assert_eq!(menu.rows[0].0, "Mark as unread");
    // Esc closes it, leaving the list.
    key(&mut app, DeskKey::Escape);
    assert!(app.desk.as_ref().unwrap().menu.is_none());
    assert_eq!(app.stack.len(), depth);
}

#[test]
fn source_lists_show_covers_like_the_library() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = audit_app(tmp.path());
    write_cover(&cache_path(&app, &cover_url(0)));
    app.stack = vec![
        Screen::Home,
        Screen::Listings {
            source: src("s0", "Harbour Scans"),
        },
        Screen::MangaList {
            source: src("s0", "Harbour Scans"),
            listing: "Popular".into(),
            mangas: (0..24).map(manga).collect(),
            page: 0,
        },
    ];
    app.render_current(RefreshMode::Full).unwrap();
    let g = app.desk_geom().unwrap();
    assert_eq!(app.desk_title(), "Harbour Scans \u{2014} Popular");
    // Library-list rows: 80 points, a 44x62 cover at (10, 9).
    let rh = g.px(80.0);
    let cover = |row: u32| {
        (
            g.content.x + g.px(30.0),
            g.content.y + row * rh + g.px(40.0),
        )
    };
    // Row 0's cover is the fetched image (red).
    let (x, y) = cover(0);
    let p = pixel(&app, x, y);
    assert!(p[0] > 0xB0 && p[1] < 0x50, "the cover, got {p:?}");
    // The others in view were asked for, once each; a cover that is one
    // flat colour (the fake gateway's) is a placeholder in the title's own
    // colour, as on the Library.
    let in_view = (g.content.h / rh + 1) as usize;
    assert_eq!(app.gateway().covers.get(), in_view - 1);
    let (x, y) = cover(1);
    assert_eq!(
        pixel(&app, x - g.px(15.0), y + g.px(25.0)),
        crate::ui::desk::placeholder_color(&manga(1).title)
    );
    app.render_current(RefreshMode::Partial).unwrap();
    assert_eq!(app.gateway().covers.get(), in_view - 1, "never twice");
    // The title is beside the cover, in black.
    let text_ink = (g.content.y + g.px(14.0)..g.content.y + g.px(38.0))
        .flat_map(|y| (g.content.x + g.px(70.0)..g.content.x + g.px(300.0)).map(move |x| (x, y)))
        .filter(|&(x, y)| pixel(&app, x, y)[0] < 0x40)
        .count();
    assert!(text_ink > 40, "the title");
    // It scrolls by the taller rows, and a click reaches the row under it.
    assert_eq!(
        app.desk_list_max_scroll(),
        (24 * rh + rh / 2).saturating_sub(g.content.h)
    );
    click(&mut app, g.content.x + 300, g.content.y + 2 * rh + rh / 2);
    match app.stack.last() {
        Some(Screen::ChapterList { manga, .. }) => assert_eq!(manga.id, "m2"),
        other => panic!("row 2's chapters, got {other:?}"),
    }

    // Popular and a search's results are drawn the same way; the search's
    // "Search more sources" is the last row.
    app.stack = vec![
        Screen::Home,
        Screen::Popular {
            mangas: (0..24).map(manga).collect(),
            page: 0,
        },
    ];
    app.render_current(RefreshMode::Full).unwrap();
    assert_eq!(app.desk_title(), "Popular manga");
    let (x, y) = cover(0);
    assert!(pixel(&app, x, y)[0] > 0xB0);
    app.stack = vec![
        Screen::Home,
        Screen::SearchResults {
            query: "harbour".into(),
            results: (0..3)
                .map(|i| (src("s0", "Harbour Scans"), manga(i)))
                .collect(),
            tried: Vec::new(),
            page: 0,
        },
    ];
    app.render_current(RefreshMode::Full).unwrap();
    assert_eq!(app.desk_list_rows(), Some(4));
    let (x, y) = cover(0);
    assert!(pixel(&app, x, y)[0] > 0xB0);
    // The last row, in the accent: no cover.
    let (x, y) = cover(3);
    assert_eq!(pixel(&app, x, y), [0xFF; 3]);
    let accent = (g.content.y + 3 * rh..g.content.y + 4 * rh)
        .flat_map(|y| (g.content.x..g.content.x + g.px(300.0)).map(move |x| (x, y)))
        .filter(|&(x, y)| near(pixel(&app, x, y), ACCENT, 30))
        .count();
    assert!(accent > 20, "Search more sources, in the accent");
}

#[test]
fn a_book_catalogue_search_is_a_sheet_with_its_recent_searches() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = audit_app(tmp.path());
    app.stack = vec![Screen::Home];
    app.render_current(RefreshMode::Full).unwrap();
    app.push(Screen::BookSearch {
        title: "Internet Archive".into(),
        search: gideon_sources::archive::search_link(),
        query: String::new(),
        recent: vec!["harbour lights".into(), "moss".into()],
    })
    .unwrap();
    assert!(app.desk_dialog_open());
    let g = app.desk_geom().unwrap();
    let lay = app.desk_dialog_layout(&g).unwrap();
    // A desktop field in a sheet under the toolbar, not the Kobo's
    // full-screen field and keyboard.
    assert_eq!(lay.panel.y, g.toolbar.bottom());
    assert!(!lay.field.is_empty());
    assert!(lay.panel.h < g.content.h / 2, "a sheet, not the window");
    // The recent searches are rows under the field.
    let recent: Vec<&str> = lay.recent.iter().map(|(_, q)| q.as_str()).collect();
    assert_eq!(recent, ["harbour lights", "moss"]);
    assert!(lay.recent[0].0.y > lay.field.bottom());
    assert!(lay.action.y > lay.recent[1].0.bottom());
    // Typing goes into the field.
    for c in "lan".chars() {
        key(&mut app, DeskKey::Char(c));
    }
    assert!(matches!(app.stack.last(), Some(Screen::BookSearch { query, .. }) if query == "lan"));
    // A recent search runs when clicked: the results are on top, the search
    // under them holds its words.
    let (r, _) = lay.recent[1].clone();
    click(&mut app, r.x + 10, r.y + r.h / 2);
    assert!(matches!(app.stack.last(), Some(Screen::BookResults { query, .. }) if query == "moss"));
    assert!(!app.desk_dialog_open());
    let n = app.stack.len();
    assert!(matches!(&app.stack[n - 2], Screen::BookSearch { query, .. } if query == "moss"));
    // Back to the search: the sheet again. Esc leaves it.
    let _ = app.desk_back();
    assert!(app.desk_dialog_open());
    key(&mut app, DeskKey::Escape);
    assert!(matches!(app.stack.last(), Some(Screen::Home)));
}
