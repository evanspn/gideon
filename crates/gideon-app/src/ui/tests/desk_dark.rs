//! The desktop's dark appearance: Settings → Appearance (System, Light,
//! Dark, in `desktop.json`), macOS's own appearance under System, and the
//! Kobo never touched by either.

use super::*;
use crate::ui::desk;
use crate::ui::desk::prefs::PrefAction;

type DeskApp = UiApp<MemoryDisplay, FakeInput, FakeGateway>;

fn desk_app(root: &Path) -> DeskApp {
    let lib = root.join("Manga");
    make_cbz(&lib.join("Alpha/ch1.cbz"), 4);
    let mut app = UiApp::new(
        MemoryDisplay::new(1440, 900),
        FakeInput::new(vec![]),
        FakeGateway::default(),
        lib,
    )
    .with_settings_dir(root.join("settings"))
    .with_online_probe(Box::new(|| true))
    .with_start(StartScreen::Library)
    .with_desktop_layout(true)
    .with_desktop_scale_factor(1.0);
    app.render_once().unwrap();
    app
}

fn write_appearance(root: &Path, value: &str) {
    let dir = root.join("settings");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("desktop.json"),
        serde_json::json!({ "appearance": value }).to_string(),
    )
    .unwrap();
}

/// A point on the sidebar's paper, below its rows.
const SIDEBAR_PAPER: (u32, u32) = (100, 700);

fn paper(app: &DeskApp) -> u8 {
    app.display().pixel(SIDEBAR_PAPER.0, SIDEBAR_PAPER.1)
}

/// The lightest pixel of the sidebar's rows: its labels' ink.
fn sidebar_ink_max(app: &DeskApp) -> u8 {
    let mut max = 0;
    for y in 60..260 {
        for x in 30..200 {
            max = max.max(app.display().pixel(x, y));
        }
    }
    max
}

fn route(app: &mut DeskApp, event: UiEvent) {
    match app.desk_event(event) {
        desk::Routed::Done(r) => {
            r.unwrap();
        }
        desk::Routed::Pass(e) => panic!("the desktop handles {e:?} itself"),
    }
}

#[test]
fn the_dark_setting_paints_dark_paper_and_light_text() {
    let tmp = tempfile::tempdir().unwrap();
    write_appearance(tmp.path(), "dark");
    let app = desk_app(tmp.path());
    assert!(app.desk_dark());
    // #1c1c1e paper (luma ~0x1c), and the labels light on it.
    assert!(
        paper(&app) < 0x24,
        "sidebar paper is dark: {:#x}",
        paper(&app)
    );
    assert!(sidebar_ink_max(&app) > 0xC0, "sidebar text is light");
}

#[test]
fn light_is_the_unchanged_white_paper_look() {
    let tmp = tempfile::tempdir().unwrap();
    write_appearance(tmp.path(), "light");
    let mut app = desk_app(tmp.path());
    assert_eq!(paper(&app), 0xFF);
    // Light wins over a dark macOS.
    route(&mut app, UiEvent::Appearance { dark: true });
    assert_eq!(paper(&app), 0xFF);
}

#[test]
fn system_follows_macos_and_repaints_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path());
    assert_eq!(
        app.desk_prefs().appearance,
        "system",
        "System is the default"
    );
    assert_eq!(paper(&app), 0xFF, "headless, macOS reads as light");

    app.display_mut().flushes.clear();
    route(&mut app, UiEvent::Appearance { dark: true });
    assert_eq!(
        app.display().flushes,
        vec![RefreshMode::Full],
        "ThemeChanged repaints the whole window"
    );
    assert!(paper(&app) < 0x24);

    // The same appearance again changes nothing, so nothing repaints.
    route(&mut app, UiEvent::Appearance { dark: true });
    assert_eq!(app.display().flushes.len(), 1);

    route(&mut app, UiEvent::Appearance { dark: false });
    assert_eq!(app.display().flushes.len(), 2);
    assert_eq!(paper(&app), 0xFF);
}

#[test]
fn the_appearance_setting_cycles_persists_and_is_desktop_only() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = desk_app(tmp.path());
    // Preferences → Appearance (the desktop's settings).
    app.desk_open_prefs(2).unwrap();
    let tap_tile = |app: &mut DeskApp| {
        let g = app.desk_geom().unwrap();
        let r = app
            .desk_prefs_layout(&g, 2)
            .tiles
            .into_iter()
            .find(|(_, row)| row.3 == PrefAction::Kobo(SettingAction::Appearance))
            .expect("Preferences has an Appearance tile")
            .0;
        route(
            app,
            UiEvent::Tap {
                x: r.x + 4,
                y: r.y + 4,
            },
        );
    };
    let close = |app: &mut DeskApp| {
        app.desk_close_prefs().unwrap();
    };
    // System → Light → Dark.
    tap_tile(&mut app);
    assert_eq!(app.desk_prefs().appearance, "light");
    close(&mut app);
    assert_eq!(paper(&app), 0xFF);
    app.desk_open_prefs(2).unwrap();
    tap_tile(&mut app);
    assert_eq!(app.desk_prefs().appearance, "dark");
    close(&mut app);
    assert!(paper(&app) < 0x24, "the window turns dark at once");

    // A new session reads it back from desktop.json.
    let saved = std::fs::read_to_string(tmp.path().join("settings/desktop.json")).unwrap();
    assert!(saved.contains("\"appearance\": \"dark\""), "{saved}");
    let again = desk_app(tmp.path());
    assert!(again.desk_dark());

    // The Kobo has no such row, and never draws dark.
    let dir = tempfile::tempdir().unwrap();
    let lib = dir.path().join("Manga");
    make_cbz(&lib.join("Alpha/ch1.cbz"), 2);
    write_appearance(dir.path(), "dark");
    let mut kobo = app_with_settings(&lib, dir.path().join("settings"));
    kobo.goto_root(Screen::Settings).unwrap();
    assert!(!kobo.desk_dark());
    assert!(kobo
        .settings_hit_map()
        .iter()
        .all(|t| t.4 != SettingAction::Appearance));
}

fn app_with_settings(
    lib: &Path,
    settings: PathBuf,
) -> UiApp<MemoryDisplay, FakeInput, FakeGateway> {
    let mut app = app(lib, FakeGateway::default(), vec![]).with_settings_dir(settings);
    app.run().unwrap();
    app
}
