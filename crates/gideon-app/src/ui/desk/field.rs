//! Text fields on the desktop: typed with the Mac's keyboard.
//!
//! On a Kobo every text entry is a screen with an on-screen keyboard
//! (`compose_keyboard`). The desktop layout draws the same screens without
//! the keyboard: a field with a caret and the screen's action button, and
//! the real keyboard types into it. The toolbar's Library search is a field
//! too. Whichever field is showing has the keyboard: letters, Space and the
//! arrow and page keys edit it instead of navigating, while ⌘ shortcuts
//! that are not editing keys keep working.
//!
//! Editing is a single line, the way an `NSTextField` edits: ←/→ by
//! character, ⌥ by word, ⌘ to either end (Home/End and ↑/↓ too), Shift
//! extends a selection, ⌘A selects everything, ⌘C/⌘X/⌘V use the pasteboard,
//! ⌫ and ⌦ delete (⌥ a word, ⌘ to the line's end), Return submits, Esc
//! cancels and Tab moves on. Text an input method composes (dead-key
//! accents, CJK) arrives as [`UiEvent::Text`].
//!
//! The Kobo never builds a [`DeskState`], so none of this runs there and its
//! keyboard screens are unchanged.

use std::io::Write as _;
use std::process::{Command, Stdio};

use super::*;
use crate::ui::book_search::{fill_gray, outline};

/// What masks a password's characters.
const MASK: char = '\u{2022}';

/// The pasteboard. The desktop build uses the Mac's; tests use a fake.
pub(in crate::ui) trait Clipboard {
    fn read(&mut self) -> Option<String>;
    fn write(&mut self, text: &str);
}

/// The macOS pasteboard, through `pbcopy` / `pbpaste` (in every macOS, so
/// the build needs no clipboard crate). UTF-8 is asked for explicitly: an
/// app launched from Finder has no `LANG`, and without it the tools fall
/// back to a legacy encoding for anything past ASCII.
pub(in crate::ui) struct SystemClipboard;

impl Clipboard for SystemClipboard {
    fn read(&mut self) -> Option<String> {
        let out = Command::new("pbpaste")
            .env("LANG", "en_US.UTF-8")
            .env("LC_ALL", "en_US.UTF-8")
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn write(&mut self, text: &str) {
        let child = Command::new("pbcopy")
            .env("LANG", "en_US.UTF-8")
            .env("LC_ALL", "en_US.UTF-8")
            .stdin(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(mut child) = child {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    }
}

/// The insertion point, as a byte offset into the field's text (always on
/// a character boundary), and the other end of a selection, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::ui) struct Caret {
    pub pos: usize,
    pub anchor: Option<usize>,
}

impl Caret {
    pub fn at_end(text: &str) -> Self {
        Self {
            pos: text.len(),
            anchor: None,
        }
    }

    /// Keep it inside `text` and on character boundaries.
    fn clamp(&mut self, text: &str) {
        self.pos = char_floor(text, self.pos);
        self.anchor = self.anchor.map(|a| char_floor(text, a));
    }

    /// The selected byte range, if anything is selected.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let a = self.anchor.filter(|&a| a != self.pos)?;
        Some((a.min(self.pos), a.max(self.pos)))
    }
}

/// Which field has the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) enum FieldOwner {
    /// The toolbar's Library search.
    Filter,
    /// The text-entry screen at this depth of the stack.
    Screen(usize),
}

/// What a key did to a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) enum FieldOutcome {
    /// The text changed.
    Edited,
    /// Only the caret or the selection moved.
    Moved,
    /// Return.
    Submit,
    /// Esc.
    Cancel,
    /// Tab (`back`: Shift-Tab).
    Next { back: bool },
    /// The field took the key and nothing changed.
    Ignored,
    /// Not an editing key: a ⌘ shortcut for the window.
    Unhandled,
}

/// `i`, inside `text` and moved back to a character boundary.
fn char_floor(text: &str, i: usize) -> usize {
    let mut i = i.min(text.len());
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric()
}

fn prev_char(text: &str, i: usize) -> usize {
    text[..i].char_indices().next_back().map_or(0, |(j, _)| j)
}

fn next_char(text: &str, i: usize) -> usize {
    text[i..].chars().next().map_or(i, |c| i + c.len_utf8())
}

/// ⌥←: back over any spaces and punctuation, then to the word's start.
fn word_start(text: &str, mut i: usize) -> usize {
    while i > 0 && !text[..i].chars().next_back().is_some_and(is_word) {
        i = prev_char(text, i);
    }
    while i > 0 && text[..i].chars().next_back().is_some_and(is_word) {
        i = prev_char(text, i);
    }
    i
}

/// ⌥→: past any spaces and punctuation, then to the word's end.
fn word_end(text: &str, mut i: usize) -> usize {
    while i < text.len() && !text[i..].chars().next().is_some_and(is_word) {
        i = next_char(text, i);
    }
    while i < text.len() && text[i..].chars().next().is_some_and(is_word) {
        i = next_char(text, i);
    }
    i
}

/// Remove the selection, if any; `true` when something was removed.
fn delete_selection(text: &mut String, caret: &mut Caret) -> bool {
    match caret.selection() {
        Some((a, b)) => {
            text.replace_range(a..b, "");
            *caret = Caret {
                pos: a,
                anchor: None,
            };
            true
        }
        None => {
            caret.anchor = None;
            false
        }
    }
}

/// Type `s` at the caret, over the selection. Line breaks and tabs become
/// spaces (a field is one line); other control characters are dropped.
pub(in crate::ui) fn field_insert(text: &mut String, caret: &mut Caret, s: &str) -> FieldOutcome {
    caret.clamp(text);
    let clean: String = s
        .chars()
        .map(|c| {
            if matches!(c, '\n' | '\r' | '\t') {
                ' '
            } else {
                c
            }
        })
        .filter(|c| !c.is_control())
        .collect();
    let removed = delete_selection(text, caret);
    if clean.is_empty() {
        return if removed {
            FieldOutcome::Edited
        } else {
            FieldOutcome::Ignored
        };
    }
    text.insert_str(caret.pos, &clean);
    caret.pos += clean.len();
    FieldOutcome::Edited
}

/// Apply a key to a field. `masked` fields (passwords) never copy out.
pub(in crate::ui) fn field_key(
    text: &mut String,
    caret: &mut Caret,
    key: DeskKey,
    mods: Mods,
    masked: bool,
    clipboard: &mut dyn Clipboard,
) -> FieldOutcome {
    caret.clamp(text);
    let before = *caret;
    // Where a movement key goes from here.
    let target = |text: &str, pos: usize, forward: bool| -> usize {
        match (forward, mods.cmd, mods.alt) {
            (false, true, _) => 0,
            (true, true, _) => text.len(),
            (false, _, true) => word_start(text, pos),
            (true, _, true) => word_end(text, pos),
            (false, _, _) => prev_char(text, pos),
            (true, _, _) => next_char(text, pos),
        }
    };
    let moved = |caret: &Caret| {
        if *caret == before {
            FieldOutcome::Ignored
        } else {
            FieldOutcome::Moved
        }
    };
    let go = |caret: &mut Caret, to: usize, extend: bool| {
        if extend {
            caret.anchor = Some(caret.anchor.unwrap_or(caret.pos));
        } else {
            caret.anchor = None;
        }
        caret.pos = to;
    };
    match key {
        DeskKey::Enter => FieldOutcome::Submit,
        DeskKey::Escape => FieldOutcome::Cancel,
        DeskKey::Tab => FieldOutcome::Next { back: mods.shift },
        DeskKey::Char(c) if mods.cmd => match c.to_ascii_lowercase() {
            'a' => {
                *caret = Caret {
                    pos: text.len(),
                    anchor: Some(0),
                };
                moved(caret)
            }
            'c' | 'x' => {
                let Some((a, b)) = caret.selection() else {
                    return FieldOutcome::Ignored;
                };
                if masked {
                    return FieldOutcome::Ignored;
                }
                clipboard.write(&text[a..b]);
                if c.eq_ignore_ascii_case(&'x') {
                    delete_selection(text, caret);
                    FieldOutcome::Edited
                } else {
                    FieldOutcome::Ignored
                }
            }
            'v' => match clipboard.read() {
                Some(s) => field_insert(text, caret, &s),
                None => FieldOutcome::Ignored,
            },
            _ => FieldOutcome::Unhandled,
        },
        // The Mac's Emacs keys: ⌃A and ⌃E go to the ends.
        DeskKey::Char(c) if mods.ctrl => {
            match c.to_ascii_lowercase() {
                'a' => go(caret, 0, mods.shift),
                'e' => go(caret, text.len(), mods.shift),
                _ => {}
            }
            moved(caret)
        }
        DeskKey::Char(c) => field_insert(text, caret, c.encode_utf8(&mut [0; 4])),
        DeskKey::Space if mods.cmd => FieldOutcome::Unhandled,
        DeskKey::Space => field_insert(text, caret, " "),
        DeskKey::Backspace | DeskKey::Delete => {
            if delete_selection(text, caret) {
                return FieldOutcome::Edited;
            }
            let forward = key == DeskKey::Delete;
            let to = target(text, caret.pos, forward);
            let (a, b) = (to.min(caret.pos), to.max(caret.pos));
            if a == b {
                return FieldOutcome::Ignored;
            }
            text.replace_range(a..b, "");
            caret.pos = a;
            FieldOutcome::Edited
        }
        DeskKey::Left | DeskKey::Right => {
            let forward = key == DeskKey::Right;
            match caret.selection() {
                // A plain arrow collapses a selection to its edge.
                Some((a, b)) if !mods.shift && !mods.cmd && !mods.alt => {
                    go(caret, if forward { b } else { a }, false);
                }
                _ => {
                    let to = target(text, caret.pos, forward);
                    go(caret, to, mods.shift);
                }
            }
            moved(caret)
        }
        // One line: up and Home go to the start, down and End to the end.
        DeskKey::Up | DeskKey::Home => {
            go(caret, 0, mods.shift);
            moved(caret)
        }
        DeskKey::Down | DeskKey::End => {
            go(caret, text.len(), mods.shift);
            moved(caret)
        }
        DeskKey::PageUp | DeskKey::PageDown => FieldOutcome::Ignored,
    }
}

/// What a text-entry screen's field submits with, and whether it masks.
pub(in crate::ui) fn entry_spec(screen: &Screen) -> Option<(&'static str, bool)> {
    Some(match screen {
        Screen::Search { .. } | Screen::BookSearch { .. } => ("Search", false),
        Screen::NewProfile { .. } => ("Create", false),
        Screen::ConvertDefault { .. } => ("Convert", false),
        Screen::AccountEmail { .. } => ("Next", false),
        Screen::AccountPassword { .. } => ("Sign in", true),
        Screen::WifiPassword { .. } => ("Connect", true),
        Screen::HighlightNote { .. } => ("Save", false),
        _ => return None,
    })
}

/// The text a text-entry screen edits.
pub(super) fn entry_text(screen: &mut Screen) -> Option<&mut String> {
    match screen {
        Screen::Search { query, .. } | Screen::BookSearch { query, .. } => Some(query),
        Screen::NewProfile { name } | Screen::ConvertDefault { name } => Some(name),
        Screen::AccountEmail { email } => Some(email),
        Screen::AccountPassword { password, .. } | Screen::WifiPassword { password, .. } => {
            Some(password)
        }
        Screen::HighlightNote { note, .. } => Some(note),
        _ => None,
    }
}

/// What a field shows: its text, or a password's mask.
pub(super) fn shown(text: &str, masked: bool) -> String {
    if masked {
        text.chars().map(|_| MASK).collect()
    } else {
        text.to_string()
    }
}

/// `byte` in `text` as the matching byte offset in `shown` (the same
/// character count; a mask is one character per character).
pub(super) fn shown_offset(text: &str, shown: &str, byte: usize) -> usize {
    let n = text[..byte.min(text.len())].chars().count();
    shown.char_indices().nth(n).map_or(shown.len(), |(i, _)| i)
}

/// The part of `shown` a field of width `room` shows, as a byte range, so
/// the caret at `caret` (a byte offset into `shown`) stays in view: the
/// start while it fits, else scrolled just far enough.
pub(super) fn visible(px: f32, shown: &str, caret: usize, room: u32) -> (usize, usize) {
    let mut start = 0;
    while start < caret && measure_text(px, &shown[start..caret], false) > room {
        start = next_char(shown, start);
    }
    let mut end = start;
    while end < shown.len() {
        let next = next_char(shown, end);
        if measure_text(px, &shown[start..next], false) > room {
            break;
        }
        end = next;
    }
    (start, end.max(caret.min(shown.len())))
}

/// The caret position nearest `x` pixels into a field's visible text.
pub(super) fn offset_at(px: f32, shown: &str, start: usize, x: u32) -> usize {
    let mut best = start;
    let mut i = start;
    while i < shown.len() {
        let next = next_char(shown, i);
        let left = measure_text(px, &shown[start..i], false);
        let right = measure_text(px, &shown[start..next], false);
        if x < (left + right) / 2 {
            return i;
        }
        best = next;
        i = next;
    }
    best
}

/// A field's text in `shown` back to the byte offset in `text`.
pub(super) fn text_offset(text: &str, shown: &str, byte: usize) -> usize {
    let n = shown[..byte.min(shown.len())].chars().count();
    text.char_indices().nth(n).map_or(text.len(), |(i, _)| i)
}

/// A text-entry screen's field and action button, in its own coordinates:
/// one row under the title, the button at its right end.
pub(in crate::ui) fn entry_rects(l: &UiLayout, action: &str) -> (Rect, Rect) {
    let inset = (l.row_h / 10).max(2);
    let y = l.row_top(0) + inset;
    let h = l.row_h.saturating_sub(2 * inset);
    let left = l.pad / 2;
    let right = l.width.saturating_sub(l.pad / 2);
    let bw = (measure_text(l.text_px, action, true) + 4 * l.pad).min(right / 2);
    let button = Rect::new(right.saturating_sub(bw), y, bw, h);
    let field = Rect::new(
        left,
        y,
        button.x.saturating_sub(l.pad / 2).saturating_sub(left),
        h,
    );
    (field, button)
}

/// Where a field's text starts and how much of it shows.
fn entry_text_box(l: &UiLayout, field: Rect) -> (u32, u32, u32) {
    let x = field.x + l.pad / 2 + 2;
    let y = field.y + field.h.saturating_sub(l.text_px as u32 + 4) / 2;
    let room = field.w.saturating_sub(l.pad + 4);
    (x, y, room)
}

/// The desktop's text-entry screen: the title, then the field (caret,
/// selection, masked if a password) and the action button. No keyboard:
/// the Mac's types into it.
pub(in crate::ui) fn compose_entry(
    l: &UiLayout,
    title: &str,
    text: &str,
    action: &str,
    masked: bool,
    caret: Caret,
) -> GrayPage {
    let mut canvas = compose_chrome(l, title, 0, 1);
    let (field, button) = entry_rects(l, action);
    outline(&mut canvas, (field.x, field.y, field.w, field.h), 2, 0x00);
    let (tx, ty, room) = entry_text_box(l, field);
    let s = shown(text, masked);
    let pos = shown_offset(text, &s, caret.pos);
    let (start, end) = visible(l.text_px, &s, pos, room);
    let x_of = |i: usize| tx + measure_text(l.text_px, &s[start..i.clamp(start, end)], false);
    let line_h = (l.text_px * 1.25) as u32;
    if let Some((a, b)) = caret.selection() {
        let (a, b) = (shown_offset(text, &s, a), shown_offset(text, &s, b));
        let (xa, xb) = (x_of(a), x_of(b));
        fill_gray(&mut canvas, (xa, ty, xb.saturating_sub(xa), line_h), 0xC8);
    }
    if start < end {
        draw_text(
            &mut canvas,
            tx,
            ty,
            l.text_px,
            &s[start..end],
            room + 2,
            false,
        );
    }
    if caret.selection().is_none() {
        let w = (l.text_px / 14.0).round().max(2.0) as u32;
        fill_gray(&mut canvas, (x_of(pos), ty, w, line_h), 0x00);
    }
    outline(
        &mut canvas,
        (button.x, button.y, button.w, button.h),
        2,
        0x00,
    );
    let lw = measure_text(l.text_px, action, true).min(button.w);
    draw_text(
        &mut canvas,
        button.x + button.w.saturating_sub(lw) / 2,
        button.y + button.h.saturating_sub(l.text_px as u32 + 4) / 2,
        l.text_px,
        action,
        button.w,
        true,
    );
    canvas
}

/// The Library search's text in the toolbar: what shows of `filter`, and
/// where the caret and any selection sit, as x offsets from the text's
/// left edge. Shared by the painter and the click that places the caret.
pub(in crate::ui) struct FilterView {
    pub shown: String,
    pub caret_x: u32,
    pub selection: Option<(u32, u32)>,
}

pub(in crate::ui) fn filter_view(px: f32, filter: &str, caret: Caret, room: u32) -> FilterView {
    let (start, end) = visible(px, filter, caret.pos, room);
    let x_of = |i: usize| measure_text(px, &filter[start..i.clamp(start, end)], false);
    FilterView {
        shown: filter[start..end].to_string(),
        caret_x: x_of(caret.pos),
        selection: caret.selection().map(|(a, b)| (x_of(a), x_of(b))),
    }
}

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// The field that has the keyboard, if one is showing.
    pub(in crate::ui) fn desk_field(&self) -> Option<FieldOwner> {
        let desk = self.desk.as_ref()?;
        if desk.menu.is_some() || self.sheet.is_some() {
            return None;
        }
        if self.desk_library_active() {
            return desk.searching.then_some(FieldOwner::Filter);
        }
        entry_spec(self.stack.last()?)?;
        Some(FieldOwner::Screen(self.stack.len()))
    }

    /// The caret of `owner`'s field: where it was left, or the end.
    pub(in crate::ui) fn desk_caret(&self, owner: FieldOwner, text: &str) -> Caret {
        let mut caret = self
            .desk
            .as_ref()
            .and_then(|d| d.field)
            .filter(|(o, _)| *o == owner)
            .map_or_else(|| Caret::at_end(text), |(_, c)| c);
        caret.clamp(text);
        caret
    }

    /// The text-entry screen on top, as the desktop draws it.
    pub(in crate::ui) fn compose_text_entry(
        &self,
        l: &UiLayout,
        title: &str,
        text: &str,
        action: &str,
        shift: bool,
    ) -> GrayPage {
        if self.desk.is_none() {
            return compose_keyboard(l, title, text, action, shift);
        }
        let masked = self
            .stack
            .last()
            .and_then(entry_spec)
            .is_some_and(|(_, m)| m);
        let caret = self.desk_caret(FieldOwner::Screen(self.stack.len()), text);
        compose_entry(l, title, text, action, masked, caret)
    }

    /// Edit `owner`'s field with `edit` (given its text, caret, whether it
    /// masks, and the pasteboard); keeps the caret for next time.
    fn desk_edit_field(
        &mut self,
        owner: FieldOwner,
        edit: impl FnOnce(&mut String, &mut Caret, bool, &mut dyn Clipboard) -> FieldOutcome,
    ) -> FieldOutcome {
        let current = match owner {
            FieldOwner::Filter => self.desk.as_ref().map(|d| d.filter.clone()),
            FieldOwner::Screen(_) => self.stack.last_mut().and_then(entry_text).cloned(),
        };
        let Some(current) = current else {
            return FieldOutcome::Unhandled;
        };
        let mut caret = self.desk_caret(owner, &current);
        let masked = matches!(owner, FieldOwner::Screen(_))
            && self
                .stack
                .last()
                .and_then(entry_spec)
                .is_some_and(|(_, m)| m);
        let Some(desk) = self.desk.as_mut() else {
            return FieldOutcome::Unhandled;
        };
        let outcome = match owner {
            FieldOwner::Filter => edit(&mut desk.filter, &mut caret, false, &mut *desk.clipboard),
            FieldOwner::Screen(_) => {
                let Some(text) = self.stack.last_mut().and_then(entry_text) else {
                    return FieldOutcome::Unhandled;
                };
                edit(text, &mut caret, masked, &mut *desk.clipboard)
            }
        };
        desk.field = Some((owner, caret));
        if owner == FieldOwner::Filter && outcome == FieldOutcome::Edited {
            // Live search: the list filters as you type, from its top.
            desk.manga_scroll = 0;
            desk.book_scroll = 0;
        }
        outcome
    }

    /// A key while a field has the keyboard: `None` when no field does, or
    /// the key is a ⌘ shortcut the window should still act on.
    pub(in crate::ui) fn desk_field_key(
        &mut self,
        key: DeskKey,
        mods: Mods,
    ) -> Option<Result<Flow>> {
        let owner = self.desk_field()?;
        let outcome = self.desk_edit_field(owner, |text, caret, masked, clip| {
            field_key(text, caret, key, mods, masked, clip)
        });
        self.desk_field_outcome(owner, outcome)
    }

    /// Typed text (an input method's commit). With no field showing, typing
    /// on the Library starts a search with it, as Finder's type-select does.
    pub(in crate::ui) fn desk_text(&mut self, ch: char) -> Result<Flow> {
        let owner = match self.desk_field() {
            Some(owner) => owner,
            None if self.desk_can_type_select() => {
                self.desk_focus_filter();
                FieldOwner::Filter
            }
            None => return Ok(Flow::Continue),
        };
        let outcome = self.desk_edit_field(owner, |text, caret, _, _| {
            field_insert(text, caret, ch.encode_utf8(&mut [0; 4]))
        });
        self.desk_field_outcome(owner, outcome)
            .unwrap_or(Ok(Flow::Continue))
    }

    /// Whether a typed character should start a Library search.
    pub(in crate::ui) fn desk_can_type_select(&self) -> bool {
        self.desk_library_active()
            && self.sheet.is_none()
            && self
                .desk
                .as_ref()
                .is_some_and(|d| d.menu.is_none() && !d.searching)
    }

    /// Give the Library search the keyboard, the caret at the end.
    pub(in crate::ui) fn desk_focus_filter(&mut self) {
        if let Some(desk) = self.desk.as_mut() {
            desk.searching = true;
            desk.field = Some((FieldOwner::Filter, Caret::at_end(&desk.filter)));
        }
    }

    fn desk_field_outcome(
        &mut self,
        owner: FieldOwner,
        outcome: FieldOutcome,
    ) -> Option<Result<Flow>> {
        let repaint = |app: &mut Self| -> Result<Flow> {
            app.render_current(RefreshMode::Partial)?;
            Ok(Flow::Continue)
        };
        Some(match outcome {
            FieldOutcome::Unhandled => return None,
            FieldOutcome::Ignored => Ok(Flow::Continue),
            FieldOutcome::Edited | FieldOutcome::Moved => repaint(self),
            FieldOutcome::Cancel => self.desk_back(),
            FieldOutcome::Submit => match owner {
                // The list already shows the matches: Return just stops
                // typing into the search, keeping it.
                FieldOwner::Filter => {
                    if let Some(desk) = self.desk.as_mut() {
                        desk.searching = false;
                    }
                    repaint(self)
                }
                FieldOwner::Screen(_) => self.desk_entry_submit(),
            },
            FieldOutcome::Next { back } => match (owner, self.stack.last()) {
                (FieldOwner::Filter, _) => {
                    if let Some(desk) = self.desk.as_mut() {
                        desk.searching = false;
                    }
                    repaint(self)
                }
                // Sign-in is two fields, one per screen: Tab goes on to the
                // password, Shift-Tab back to the email.
                (_, Some(Screen::AccountEmail { .. })) if !back => self.desk_entry_submit(),
                (_, Some(Screen::AccountPassword { .. })) if back => self.desk_back(),
                _ => Ok(Flow::Continue),
            },
        })
    }

    /// Run the screen's action, exactly as its on-screen keyboard's action
    /// key does (the Kobo handler reads the same text).
    pub(in crate::ui) fn desk_entry_submit(&mut self) -> Result<Flow> {
        let key = self
            .layout
            .keyboard_keys()
            .into_iter()
            .find(|k| k.0 == Key::Search);
        match key {
            Some((_, x, y, w, h)) => self.handle_tap(x + w / 2, y + h / 2),
            None => Ok(Flow::Continue),
        }
    }

    /// A click on a text-entry screen, in its own coordinates: the field
    /// places the caret, the button submits, and the space the Kobo's
    /// keyboard takes is empty here. Anything else is the screen's.
    pub(in crate::ui) fn desk_tap_entry(&mut self, x: u32, y: u32) -> Option<Result<Flow>> {
        let (action, masked) = entry_spec(self.stack.last()?)?;
        let (field, button) = entry_rects(&self.layout, action);
        if button.contains(x, y) {
            return Some(self.desk_entry_submit());
        }
        if field.contains(x, y) {
            let owner = FieldOwner::Screen(self.stack.len());
            let text = self.stack.last_mut().and_then(entry_text)?.clone();
            let caret = self.desk_caret(owner, &text);
            let s = shown(&text, masked);
            let (tx, _, room) = entry_text_box(&self.layout, field);
            let (start, _) = visible(
                self.layout.text_px,
                &s,
                shown_offset(&text, &s, caret.pos),
                room,
            );
            let at = offset_at(self.layout.text_px, &s, start, x.saturating_sub(tx));
            let pos = text_offset(&text, &s, at);
            if let Some(desk) = self.desk.as_mut() {
                desk.field = Some((owner, Caret { pos, anchor: None }));
            }
            return Some(
                self.render_current(RefreshMode::Partial)
                    .map(|_| Flow::Continue),
            );
        }
        if y >= self.layout.keyboard_top() {
            return Some(Ok(Flow::Continue));
        }
        None
    }

    /// A click in the toolbar's search box `x` pixels into its text: the
    /// search gets the keyboard, the caret goes there.
    pub(in crate::ui) fn desk_click_filter(&mut self, px: f32, room: u32, x: u32) {
        let Some(filter) = self.desk.as_ref().map(|d| d.filter.clone()) else {
            return;
        };
        let was = self.desk.as_ref().is_some_and(|d| d.searching);
        let caret = if was {
            self.desk_caret(FieldOwner::Filter, &filter)
        } else {
            Caret::at_end(&filter)
        };
        let (start, _) = visible(px, &filter, caret.pos, room);
        let pos = offset_at(px, &filter, start, x);
        if let Some(desk) = self.desk.as_mut() {
            desk.searching = true;
            desk.field = Some((FieldOwner::Filter, Caret { pos, anchor: None }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Board(Option<String>);

    impl Clipboard for Board {
        fn read(&mut self) -> Option<String> {
            self.0.clone()
        }
        fn write(&mut self, text: &str) {
            self.0 = Some(text.to_string());
        }
    }

    fn keys(text: &str, caret: usize, seq: &[(DeskKey, Mods)]) -> (String, Caret) {
        let mut t = text.to_string();
        let mut c = Caret {
            pos: caret,
            anchor: None,
        };
        let mut board = Board::default();
        for &(k, m) in seq {
            field_key(&mut t, &mut c, k, m, false, &mut board);
        }
        (t, c)
    }

    const NONE: Mods = Mods {
        cmd: false,
        shift: false,
        alt: false,
        ctrl: false,
    };
    const ALT: Mods = Mods { alt: true, ..NONE };
    const CMD: Mods = Mods { cmd: true, ..NONE };
    const SHIFT: Mods = Mods {
        shift: true,
        ..NONE
    };

    #[test]
    fn words_are_runs_of_letters_and_digits() {
        let s = "one, two  three";
        assert_eq!(word_start(s, s.len()), 10);
        assert_eq!(word_start(s, 10), 5);
        assert_eq!(word_start(s, 5), 0);
        assert_eq!(word_end(s, 0), 3);
        assert_eq!(word_end(s, 3), 8);
        assert_eq!(word_end(s, 8), s.len());
    }

    #[test]
    fn arrows_move_by_character_word_and_line() {
        let s = "héllo wörld";
        let (_, c) = keys(s, s.len(), &[(DeskKey::Left, NONE)]);
        assert_eq!(c.pos, s.len() - 1);
        let (_, c) = keys(s, s.len(), &[(DeskKey::Left, ALT)]);
        assert_eq!(&s[c.pos..], "wörld");
        let (_, c) = keys(s, s.len(), &[(DeskKey::Left, CMD)]);
        assert_eq!(c.pos, 0);
        let (_, c) = keys(s, 0, &[(DeskKey::Right, NONE), (DeskKey::Right, NONE)]);
        assert_eq!(&s[..c.pos], "hé", "é is one step, not two bytes");
        let (_, c) = keys(s, 0, &[(DeskKey::Right, CMD)]);
        assert_eq!(c.pos, s.len());
    }

    #[test]
    fn backspace_and_delete_by_character_word_and_line() {
        let (t, _) = keys("abc def", 7, &[(DeskKey::Backspace, NONE)]);
        assert_eq!(t, "abc de");
        let (t, _) = keys("abc def", 7, &[(DeskKey::Backspace, ALT)]);
        assert_eq!(t, "abc ");
        let (t, _) = keys("abc def", 5, &[(DeskKey::Backspace, CMD)]);
        assert_eq!(t, "ef");
        let (t, c) = keys("abc def", 0, &[(DeskKey::Delete, NONE)]);
        assert_eq!((t.as_str(), c.pos), ("bc def", 0));
        let (t, _) = keys("abc def", 3, &[(DeskKey::Delete, ALT)]);
        assert_eq!(t, "abc");
        let (t, _) = keys("abc", 0, &[(DeskKey::Backspace, NONE)]);
        assert_eq!(t, "abc", "nothing before the caret");
    }

    #[test]
    fn shift_selects_and_typing_replaces_the_selection() {
        let (t, c) = keys(
            "hello world",
            11,
            &[
                (DeskKey::Left, Mods { alt: true, ..SHIFT }),
                (DeskKey::Char('X'), SHIFT),
            ],
        );
        assert_eq!(t, "hello X");
        assert_eq!(c.pos, 7);
        let (t, _) = keys(
            "hello",
            0,
            &[(DeskKey::Char('a'), CMD), (DeskKey::Backspace, NONE)],
        );
        assert_eq!(t, "", "⌘A then ⌫ clears");
        // A plain arrow collapses the selection to its edge.
        let (_, c) = keys(
            "hello",
            0,
            &[(DeskKey::Char('a'), CMD), (DeskKey::Left, NONE)],
        );
        assert_eq!(
            c,
            Caret {
                pos: 0,
                anchor: None
            }
        );
    }

    #[test]
    fn copy_cut_and_paste_use_the_pasteboard_but_never_copy_a_password() {
        let mut board = Board(Some("pasted\nline".to_string()));
        let mut t = "ab".to_string();
        let mut c = Caret::at_end(&t);
        field_key(&mut t, &mut c, DeskKey::Char('v'), CMD, false, &mut board);
        assert_eq!(t, "abpasted line", "a line break pastes as a space");
        field_key(&mut t, &mut c, DeskKey::Char('a'), CMD, false, &mut board);
        field_key(&mut t, &mut c, DeskKey::Char('x'), CMD, false, &mut board);
        assert_eq!(
            (t.as_str(), board.0.as_deref()),
            ("", Some("abpasted line"))
        );

        let mut secret = "hunter2".to_string();
        let mut c = Caret::at_end(&secret);
        let mut board = Board(Some("kept".to_string()));
        field_key(
            &mut secret,
            &mut c,
            DeskKey::Char('a'),
            CMD,
            true,
            &mut board,
        );
        field_key(
            &mut secret,
            &mut c,
            DeskKey::Char('c'),
            CMD,
            true,
            &mut board,
        );
        assert_eq!(board.0.as_deref(), Some("kept"));
    }

    #[test]
    fn command_shortcuts_that_are_not_editing_keys_go_to_the_window() {
        let mut board = Board::default();
        let mut t = String::new();
        let mut c = Caret::default();
        for k in ['1', 'f', '['] {
            assert_eq!(
                field_key(&mut t, &mut c, DeskKey::Char(k), CMD, false, &mut board),
                FieldOutcome::Unhandled
            );
        }
        for k in [DeskKey::Down, DeskKey::PageDown, DeskKey::Char('j')] {
            assert_ne!(
                field_key(&mut t, &mut c, k, NONE, false, &mut board),
                FieldOutcome::Unhandled,
                "{k:?} is the field's"
            );
        }
    }

    #[test]
    fn a_long_text_scrolls_to_keep_the_caret_in_view() {
        let s = "the quick brown fox jumps over the lazy dog";
        let room = measure_text(20.0, "the quick", false);
        let (start, end) = visible(20.0, s, s.len(), room);
        assert_eq!(end, s.len());
        assert!(start > 0);
        assert!(measure_text(20.0, &s[start..end], false) <= room);
        assert_eq!(visible(20.0, s, 0, room).0, 0);
    }
}
