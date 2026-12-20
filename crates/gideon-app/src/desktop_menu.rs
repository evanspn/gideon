//! The Mac menu bar for the desktop layout: gideon (About, Check for
//! Updates…, Preferences… ⌘,, Quit), File, View, Go, Window.
//!
//! Built with muda. Its macOS side is objc2 bindings to NSMenu, which the
//! tree already carries through winit, plus a channel and the key types:
//! six small crates, against a few hundred lines of hand-written
//! Objective-C target/action plumbing to do the same with objc2-app-kit.
//!
//! A menu item's key equivalent is taken by AppKit before the window sees
//! the key, so every item here stands for exactly the shortcut the window
//! would otherwise have sent (`DeskKey` + `Mods`): choosing it from the
//! menu and pressing the keys do the same thing, through the same code.
//! Quit is AppKit's own (`terminate:`), which ends in
//! `WindowApp::exiting` and lets the app save and stop like a ⌘Q always
//! has; Close Window is the window's own close.

use gideon_device::{DeskKey, Mods};
use muda::accelerator::{Accelerator, Code, Modifiers};
use muda::{AboutMetadata, Menu, MenuItem, PredefinedMenuItem, Submenu};

/// What a menu item asks of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    /// The shortcut, as if it had been typed.
    Key(DeskKey, Mods),
    /// Close the window (and with it the app), as ⌘W does.
    Close,
}

/// (id, label, key, modifiers, the physical key AppKit shows and matches).
type KeyItem = (&'static str, &'static str, DeskKey, Mods, Code);

const CMD: Mods = Mods::CMD;
const CMD_ALT: Mods = Mods {
    cmd: true,
    shift: false,
    alt: true,
    ctrl: false,
};

const SETTINGS: KeyItem = (
    "settings",
    "Preferences\u{2026}",
    DeskKey::Char(','),
    CMD,
    Code::Comma,
);

const VIEW: [KeyItem; 4] = [
    ("view-list", "as List", DeskKey::Char('l'), CMD, Code::KeyL),
    ("view-grid", "as Grid", DeskKey::Char('g'), CMD, Code::KeyG),
    (
        "sidebar",
        "Show or Hide Sidebar",
        DeskKey::Char('s'),
        CMD_ALT,
        Code::KeyS,
    ),
    (
        "inspector",
        "Show or Hide Inspector",
        DeskKey::Char('i'),
        CMD,
        Code::KeyI,
    ),
];

/// "Check for Updates…": no shortcut of its own, so it sends a chord no
/// one types (`ui::CHECK_UPDATES_MODS`), which the window answers.
const UPDATES_ID: &str = "check-updates";

const GO: [KeyItem; 8] = [
    ("go-today", "Today", DeskKey::Char('1'), CMD, Code::Digit1),
    ("go-manga", "Manga", DeskKey::Char('2'), CMD, Code::Digit2),
    ("go-books", "Books", DeskKey::Char('3'), CMD, Code::Digit3),
    (
        "go-discover",
        "Discover",
        DeskKey::Char('4'),
        CMD,
        Code::Digit4,
    ),
    ("back", "Back", DeskKey::Char('['), CMD, Code::BracketLeft),
    (
        "forward",
        "Forward",
        DeskKey::Char(']'),
        CMD,
        Code::BracketRight,
    ),
    (
        "continue",
        "Continue Reading",
        DeskKey::Enter,
        CMD,
        Code::Enter,
    ),
    (
        "search",
        "Search Library\u{2026}",
        DeskKey::Char('f'),
        CMD,
        Code::KeyF,
    ),
];

const CLOSE_ID: &str = "close-window";

fn accelerator(mods: Mods, code: Code) -> Accelerator {
    let mut m = Modifiers::empty();
    if mods.cmd {
        m |= Modifiers::META;
    }
    if mods.alt {
        m |= Modifiers::ALT;
    }
    if mods.shift {
        m |= Modifiers::SHIFT;
    }
    if mods.ctrl {
        m |= Modifiers::CONTROL;
    }
    Accelerator::new(m, code)
}

fn item(k: &KeyItem) -> MenuItem {
    MenuItem::with_id(k.0, k.1, true, Some(accelerator(k.3, k.4)))
}

/// What the item with `id` does.
pub fn action(id: &str) -> Option<MenuAction> {
    if id == CLOSE_ID {
        return Some(MenuAction::Close);
    }
    if id == UPDATES_ID {
        return Some(MenuAction::Key(
            DeskKey::Char('u'),
            crate::ui::CHECK_UPDATES_MODS,
        ));
    }
    std::iter::once(&SETTINGS)
        .chain(VIEW.iter())
        .chain(GO.iter())
        .find(|k| k.0 == id)
        .map(|k| MenuAction::Key(k.2, k.3))
}

/// Build the menu bar and install it as the app's main menu. Keep the
/// returned menu alive for as long as it should show.
pub fn install() -> muda::Result<Menu> {
    let sep = PredefinedMenuItem::separator;
    let about = AboutMetadata {
        name: Some("gideon".into()),
        version: Some(env!("CARGO_PKG_VERSION").into()),
        ..Default::default()
    };
    let app = Submenu::with_items(
        "gideon",
        true,
        &[
            &PredefinedMenuItem::about(Some("About gideon"), Some(about)),
            &MenuItem::with_id(UPDATES_ID, "Check for Updates\u{2026}", true, None),
            &sep(),
            &item(&SETTINGS),
            &sep(),
            &PredefinedMenuItem::hide(None),
            &PredefinedMenuItem::hide_others(None),
            &PredefinedMenuItem::show_all(None),
            &sep(),
            &PredefinedMenuItem::quit(Some("Quit gideon")),
        ],
    )?;
    let close = MenuItem::with_id(
        CLOSE_ID,
        "Close Window",
        true,
        Some(accelerator(CMD, Code::KeyW)),
    );
    let file = Submenu::with_items("File", true, &[&close])?;
    let view = Submenu::with_items(
        "View",
        true,
        &[
            &item(&VIEW[0]),
            &item(&VIEW[1]),
            &sep(),
            &item(&VIEW[2]),
            &item(&VIEW[3]),
            &sep(),
            &PredefinedMenuItem::fullscreen(None),
        ],
    )?;
    let go = Submenu::with_items(
        "Go",
        true,
        &[
            &item(&GO[0]),
            &item(&GO[1]),
            &item(&GO[2]),
            &item(&GO[3]),
            &sep(),
            &item(&GO[4]),
            &item(&GO[5]),
            &sep(),
            &item(&GO[6]),
            &item(&GO[7]),
        ],
    )?;
    let window = Submenu::with_items("Window", true, &[&PredefinedMenuItem::minimize(None)])?;
    let menu = Menu::with_items(&[&app, &file, &view, &go, &window])?;
    menu.init_for_nsapp();
    window.set_as_windows_menu_for_nsapp();
    Ok(menu)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_item_maps_to_the_shortcut_it_shows() {
        assert_eq!(
            action("go-books"),
            Some(MenuAction::Key(DeskKey::Char('3'), CMD))
        );
        assert_eq!(
            action("sidebar"),
            Some(MenuAction::Key(DeskKey::Char('s'), CMD_ALT))
        );
        assert_eq!(
            action("settings"),
            Some(MenuAction::Key(DeskKey::Char(','), CMD))
        );
        assert_eq!(action(CLOSE_ID), Some(MenuAction::Close));
        assert_eq!(
            action(UPDATES_ID),
            Some(MenuAction::Key(
                DeskKey::Char('u'),
                crate::ui::CHECK_UPDATES_MODS
            ))
        );
        assert_eq!(action("nope"), None);
        // Ids are unique.
        let mut ids: Vec<&str> = std::iter::once(&SETTINGS)
            .chain(VIEW.iter())
            .chain(GO.iter())
            .map(|k| k.0)
            .collect();
        ids.push(CLOSE_ID);
        ids.push(UPDATES_ID);
        let n = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), n);
    }
}
