//! The desktop layout's text fields: the Mac's keyboard types into them,
//! and no on-screen keyboard is drawn.

use std::rc::Rc;

use super::desk_layout::{desk_app, done, key, DeskApp};
use super::*;
use crate::ui::desk::field::{Caret, Clipboard, FieldOwner};
use crate::ui::desk::Dest;
use gideon_device::{DeskKey, Mods};

const SHIFT: Mods = Mods {
    shift: true,
    ..Mods::NONE
};
const ALT: Mods = Mods {
    alt: true,
    ..Mods::NONE
};

/// A pasteboard the test can see.
#[derive(Clone, Default)]
struct Board(Rc<RefCell<Option<String>>>);

impl Clipboard for Board {
    fn read(&mut self) -> Option<String> {
        self.0.borrow().clone()
    }
    fn write(&mut self, text: &str) {
        *self.0.borrow_mut() = Some(text.to_string());
    }
}

fn with_board(app: &mut DeskApp) -> Board {
    let board = Board::default();
    app.desk.as_mut().unwrap().clipboard = Box::new(board.clone());
    board
}

fn type_str(app: &mut DeskApp, s: &str) {
    for c in s.chars() {
        let k = if c == ' ' {
            DeskKey::Space
        } else {
            DeskKey::Char(c)
        };
        key(app, k, Mods::NONE);
    }
}

fn filter(app: &DeskApp) -> String {
    app.desk.as_ref().unwrap().filter.clone()
}

fn titles(app: &DeskApp) -> Vec<String> {
    app.desk_entries().iter().map(|e| e.title()).collect()
}

/// The source search screen for one source, as Discover opens it.
fn source_search(dir: &Path) -> DeskApp {
    let mut app = desk_app(dir, (1440, 900), StartScreen::Today);
    app.gateway = FakeGateway {
        search_results: Ok(vec![MangaEntry {
            id: "op".into(),
            title: "One Piece".into(),
            ..Default::default()
        }]),
        ..FakeGateway::default()
    };
    app.push(Screen::Search {
        source: Some(SourceEntry {
            id: "a.src".into(),
            name: "Src".into(),
        }),
        query: String::new(),
    })
    .unwrap();
    app
}

fn query(app: &DeskApp) -> String {
    match app.stack.last() {
        Some(Screen::Search { query, .. }) => query.clone(),
        other => panic!("not on the search screen: {other:?}"),
    }
}

#[test]
fn typing_into_the_library_search_filters_as_you_type() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Library);
    // A click on the toolbar's search box gives it the keyboard.
    let g = app.desk_geom().unwrap();
    let (_, r) = app
        .desk_toolbar_layout(&g)
        .into_iter()
        .find(|(t, _)| *t == desk::Tool::Search)
        .unwrap();
    done(
        &mut app,
        UiEvent::Tap {
            x: r.x + r.w / 2,
            y: r.y + r.h / 2,
        },
    );
    assert_eq!(app.desk_field(), Some(FieldOwner::Filter));
    type_str(&mut app, "Ga");
    assert_eq!(titles(&app), vec!["Gamma".to_string()], "after two letters");
    type_str(&mut app, "mma");
    assert_eq!(filter(&app), "Gamma");
    // Every keystroke repainted, and only partially (an LCD).
    assert_eq!(app.display.flushes.last(), Some(&RefreshMode::Partial));
}

#[test]
fn typing_on_the_library_with_nothing_focused_starts_a_search() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Library);
    assert_eq!(app.desk_field(), None);
    type_str(&mut app, "del");
    assert_eq!(filter(&app), "del");
    assert_eq!(titles(&app), vec!["Delta".to_string()]);
}

#[test]
fn backspace_word_delete_and_arrows_edit_at_the_caret() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = source_search(dir.path());
    type_str(&mut app, "one pice");
    key(&mut app, DeskKey::Left, Mods::NONE);
    key(&mut app, DeskKey::Left, Mods::NONE);
    type_str(&mut app, "e");
    assert_eq!(query(&app), "one piece", "typed where the caret was");
    key(&mut app, DeskKey::Right, Mods::CMD);
    key(&mut app, DeskKey::Backspace, Mods::NONE);
    assert_eq!(query(&app), "one piec");
    key(&mut app, DeskKey::Backspace, ALT);
    assert_eq!(query(&app), "one ");
    key(&mut app, DeskKey::Left, Mods::CMD);
    key(&mut app, DeskKey::Delete, Mods::NONE);
    assert_eq!(query(&app), "ne ");
    key(&mut app, DeskKey::Right, ALT);
    key(&mut app, DeskKey::Left, SHIFT);
    key(&mut app, DeskKey::Left, SHIFT);
    type_str(&mut app, "o");
    assert_eq!(query(&app), "o ", "typing replaces a Shift-arrow selection");
}

#[test]
fn paste_inserts_the_pasteboard_and_copy_fills_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = source_search(dir.path());
    let board = with_board(&mut app);
    *board.0.borrow_mut() = Some("berserk\n".to_string());
    type_str(&mut app, "x");
    key(&mut app, DeskKey::Char('v'), Mods::CMD);
    assert_eq!(query(&app), "xberserk ");
    key(&mut app, DeskKey::Char('a'), Mods::CMD);
    key(&mut app, DeskKey::Char('c'), Mods::CMD);
    assert_eq!(board.0.borrow().as_deref(), Some("xberserk "));
    key(&mut app, DeskKey::Char('x'), Mods::CMD);
    assert_eq!(query(&app), "");
}

#[test]
fn return_submits_a_source_search() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = source_search(dir.path());
    type_str(&mut app, "one piece");
    key(&mut app, DeskKey::Enter, Mods::NONE);
    assert_eq!(
        *app.gateway.searches.borrow(),
        vec!["one piece".to_string()]
    );
    assert!(
        matches!(app.stack.last(), Some(Screen::MangaList { .. })),
        "the source's results open"
    );
}

#[test]
fn the_search_button_submits_and_a_click_in_the_field_places_the_caret() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = source_search(dir.path());
    type_str(&mut app, "naruto");
    // The search is a sheet over the window: its field and button.
    let g = app.desk_geom().unwrap();
    let lay = app.desk_dialog_layout(&g).unwrap();
    // At the field's left edge: the caret goes to the start.
    done(
        &mut app,
        UiEvent::Tap {
            x: lay.field.x + 2,
            y: lay.field.y + lay.field.h / 2,
        },
    );
    type_str(&mut app, "x");
    assert_eq!(query(&app), "xnaruto");
    done(
        &mut app,
        UiEvent::Tap {
            x: lay.action.x + lay.action.w / 2,
            y: lay.action.y + lay.action.h / 2,
        },
    );
    assert_eq!(*app.gateway.searches.borrow(), vec!["xnaruto".to_string()]);
}

#[test]
fn esc_cancels_the_field_and_blurs_the_library_search() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = source_search(dir.path());
    let depth = app.stack.len();
    type_str(&mut app, "abc");
    key(&mut app, DeskKey::Escape, Mods::NONE);
    assert_eq!(app.stack.len(), depth - 1, "the search screen closed");

    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Library);
    key(&mut app, DeskKey::Char('f'), Mods::CMD);
    type_str(&mut app, "gam");
    key(&mut app, DeskKey::Escape, Mods::NONE);
    assert_eq!(app.desk_field(), None, "blurred");
    assert_eq!(filter(&app), "");
}

#[test]
fn shortcuts_are_the_fields_while_it_has_the_keyboard() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Library);
    let first = app.desk_entries()[0].title();
    key(&mut app, DeskKey::Char('f'), Mods::CMD);
    // Down and Page Down would move the selection; here they stay in the
    // field (and the letters type).
    key(&mut app, DeskKey::Down, Mods::NONE);
    key(&mut app, DeskKey::PageDown, Mods::NONE);
    type_str(&mut app, "a");
    assert_eq!(filter(&app), "a");
    let entries = app.desk_entries();
    let sel = app
        .desk_selected_index(&entries)
        .map(|i| entries[i].title());
    assert!(sel.is_none() || sel == Some(first), "the list did not move");
    // ⌘ shortcuts that are not editing keys still work.
    key(&mut app, DeskKey::Char('1'), Mods::CMD);
    assert_eq!(app.desk_dest(), Some(Dest::Today));

    // On a text screen too: Space and the arrows never page.
    let mut app = source_search(dir.path());
    let depth = app.stack.len();
    key(&mut app, DeskKey::Space, Mods::NONE);
    key(&mut app, DeskKey::PageDown, Mods::NONE);
    type_str(&mut app, "q");
    assert_eq!((query(&app).as_str(), app.stack.len()), (" q", depth));
}

#[test]
fn a_password_is_masked() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Today);
    let frame_with = |app: &mut DeskApp, password: &str| {
        app.stack.push(Screen::AccountPassword {
            email: "me@example.com".into(),
            password: password.into(),
        });
        app.render_current(RefreshMode::Partial).unwrap();
        app.stack.pop();
        app.display.buffer.clone()
    };
    let secret = frame_with(&mut app, "hunter2");
    let other = frame_with(&mut app, "abcdefg");
    assert!(
        secret == other,
        "two passwords of one length draw the same dots"
    );
    let shorter = frame_with(&mut app, "abc");
    assert!(secret != shorter, "the dots follow the length");
}

#[test]
fn no_on_screen_keyboard_is_drawn_on_the_desktop() {
    // The Kobo's keyboard fills the bottom of the screen; the desktop's
    // text screen leaves that space empty.
    let dir = tempfile::tempdir().unwrap();
    let mut app = source_search(dir.path());
    app.render_current(RefreshMode::Partial).unwrap();
    let canvas = app.compose_final().unwrap();
    let l = &app.layout;
    let top = l.keyboard_top() + 4;
    let ink = (top..l.nav_top().min(canvas.height))
        .flat_map(|y| (0..canvas.width).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let i = ((y * canvas.width + x) * 3) as usize;
            canvas.pixels[i..i + 3].iter().any(|&c| c < 0xF0)
        })
        .count();
    assert_eq!(ink, 0, "no keys drawn");
}

#[test]
fn an_input_method_commit_types_its_text() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = source_search(dir.path());
    type_str(&mut app, "caf");
    // ⌥E then E on a US keyboard: the input method commits "é".
    done(&mut app, UiEvent::Text { ch: '\u{e9}' });
    for ch in "\u{65e5}\u{672c}".chars() {
        done(&mut app, UiEvent::Text { ch });
    }
    assert_eq!(query(&app), "caf\u{e9}\u{65e5}\u{672c}");
    // Arrows step over whole characters.
    key(&mut app, DeskKey::Left, Mods::NONE);
    key(&mut app, DeskKey::Backspace, Mods::NONE);
    assert_eq!(query(&app), "caf\u{e9}\u{672c}");
}

#[test]
fn tab_moves_from_the_email_to_the_password() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = desk_app(dir.path(), (1440, 900), StartScreen::Today);
    app.push(Screen::AccountEmail {
        email: String::new(),
    })
    .unwrap();
    type_str(&mut app, "me@example.com");
    key(&mut app, DeskKey::Tab, Mods::NONE);
    assert!(matches!(
        app.stack.last(),
        Some(Screen::AccountPassword { email, .. }) if email == "me@example.com"
    ));
    key(&mut app, DeskKey::Tab, SHIFT);
    assert!(matches!(
        app.stack.last(),
        Some(Screen::AccountEmail { .. })
    ));
}

#[test]
fn the_caret_is_kept_per_field() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = source_search(dir.path());
    type_str(&mut app, "ab");
    key(&mut app, DeskKey::Left, Mods::NONE);
    let owner = app.desk_field().unwrap();
    assert_eq!(
        app.desk_caret(owner, &query(&app)),
        Caret {
            pos: 1,
            anchor: None
        }
    );
}
