//! What the desktop app asks of its window: the pointer's shape, hiding the
//! pointer while reading full screen, and full screen itself.
//!
//! The app runs on a worker thread and never touches the window; the
//! desktop build installs a [`DeskWindow`] that forwards each request to the
//! window's event loop (`desktop.rs`). Headless runs and tests have none, or
//! a fake that records what was asked. The Kobo never builds a
//! [`DeskState`], so none of this runs there.
//!
//! The pointer follows what is under it, hit-tested against the same layout
//! the frame was drawn from: the arrow by default, a pointing hand over
//! something clickable (a row, a button, a sidebar item), the I-beam over a
//! text field, and in the reader a magnifying glass over the page (zoom in,
//! or zoom out once zoomed). A shape is only sent when it changes.

use super::*;

/// A pointer shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeskCursor {
    Arrow,
    /// A pointing hand: a click here does something.
    Pointer,
    /// The I-beam, over a text field.
    Text,
    /// A magnifying glass with a plus: a click zooms the page in.
    ZoomIn,
    /// A magnifying glass with a minus: a click zooms back out.
    ZoomOut,
}

/// The window, as the app sees it.
pub trait DeskWindow {
    fn set_cursor(&self, cursor: DeskCursor);
    fn set_cursor_visible(&self, visible: bool);
    /// Enter (true) or leave macOS full screen.
    fn set_fullscreen(&self, on: bool);
    /// Whether the window is full screen (or on its way there).
    fn is_fullscreen(&self) -> bool;
}

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// Let the desktop layout drive its window (see [`DeskWindow`]).
    #[cfg_attr(not(all(feature = "desktop", target_os = "macos")), allow(dead_code))]
    pub fn with_desktop_window(mut self, window: Box<dyn DeskWindow>) -> Self {
        if let Some(desk) = self.desk.as_mut() {
            desk.window = Some(window);
        }
        self
    }

    /// Show `cursor`, unless it is already showing.
    pub(in crate::ui) fn desk_set_cursor(&mut self, cursor: DeskCursor) {
        let Some(desk) = self.desk.as_mut() else {
            return;
        };
        if desk.cursor == Some(cursor) {
            return;
        }
        desk.cursor = Some(cursor);
        if let Some(w) = desk.window.as_ref() {
            w.set_cursor(cursor);
        }
    }

    /// Show or hide the pointer, unless it already is.
    pub(in crate::ui) fn desk_set_cursor_visible(&mut self, visible: bool) {
        let Some(desk) = self.desk.as_mut() else {
            return;
        };
        if desk.cursor_hidden != visible {
            return;
        }
        desk.cursor_hidden = !visible;
        if let Some(w) = desk.window.as_ref() {
            w.set_cursor_visible(visible);
        }
    }

    pub(in crate::ui) fn desk_cursor_hidden(&self) -> bool {
        self.desk.as_ref().is_some_and(|d| d.cursor_hidden)
    }

    pub(in crate::ui) fn desk_fullscreen(&self) -> bool {
        self.desk
            .as_ref()
            .and_then(|d| d.window.as_ref())
            .is_some_and(|w| w.is_fullscreen())
    }

    pub(in crate::ui) fn desk_request_fullscreen(&self, on: bool) {
        if let Some(w) = self.desk.as_ref().and_then(|d| d.window.as_ref()) {
            w.set_fullscreen(on);
        }
    }

    /// The pointer for (x, y) outside the reader: the I-beam over a text
    /// field, a hand over anything a click acts on, else the arrow.
    pub(in crate::ui) fn desk_cursor_at(&self, g: &Geom, x: u32, y: u32) -> DeskCursor {
        match self.desk_hot_at(g, x, y) {
            Some(Hot::Tool(Tool::Search)) => return DeskCursor::Text,
            Some(_) => return DeskCursor::Pointer,
            None => {}
        }
        // A text-entry screen's field (the Kobo's keyboard screens, drawn
        // with a field the Mac keyboard types into).
        let menu_open = self.desk.as_ref().is_some_and(|d| d.menu.is_some());
        if !menu_open && self.sheet.is_none() && g.content.contains(x, y) {
            if let Some((action, _)) = self.stack.last().and_then(field::entry_spec) {
                let (field_rect, button) = field::entry_rects(&self.layout, action);
                let (lx, ly) = (x - g.content.x, y - g.content.y);
                if field_rect.contains(lx, ly) {
                    return DeskCursor::Text;
                }
                if button.contains(lx, ly) {
                    return DeskCursor::Pointer;
                }
            }
        }
        DeskCursor::Arrow
    }
}
