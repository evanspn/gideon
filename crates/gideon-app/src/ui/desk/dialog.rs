//! The typed screens as Mac sheets: naming a new profile, naming the
//! default profile, signing in (email, then password), a highlight's note
//! and a manga search.
//!
//! On a Kobo each is a full screen with an on-screen keyboard. In the
//! desktop window the screen is still pushed (so its Kobo handler runs the
//! action, from the same text), but it is drawn as a small sheet dropped
//! from the toolbar over the dimmed window that was showing: a title, a
//! line saying what the field is for, the field (the desktop field from
//! `field`: caret, selection, ⌘C/⌘V, masked for a password), and Cancel
//! beside the default button. Return is the default button, Esc is Cancel,
//! and the window behind takes no clicks or shortcuts until it closes.

use super::field::{
    entry_spec, entry_text, offset_at, shown, shown_offset, text_offset, visible, Caret, FieldOwner,
};
use super::*;

const PANEL_W_PT: f32 = 440.0;
const PAD_PT: f32 = 20.0;
const FIELD_H_PT: f32 = 28.0;
const BUTTON_H_PT: f32 = 28.0;
const TITLE_PX_PT: f32 = 14.0;
const NOTE_PX_PT: f32 = 12.5;
const FIELD_PX_PT: f32 = 13.5;

/// Whether `screen` is drawn as a sheet on the desktop.
pub(in crate::ui) fn is_dialog(screen: &Screen) -> bool {
    matches!(
        screen,
        Screen::NewProfile { .. }
            | Screen::ConvertDefault { .. }
            | Screen::AccountEmail { .. }
            | Screen::AccountPassword { .. }
            | Screen::HighlightNote { .. }
            | Screen::Search { .. }
    )
}

/// The sheet's parts, in frame pixels.
pub(in crate::ui) struct DialogLayout {
    pub panel: Rect,
    pub title: Rect,
    pub note: Rect,
    pub field: Rect,
    pub cancel: Rect,
    pub action: Rect,
}

/// The sheet's words: its title, the line under it, and the default
/// button's label.
fn dialog_words(screen: &Screen) -> (String, String, &'static str) {
    let action = entry_spec(screen).map_or("OK", |(a, _)| a);
    match screen {
        Screen::NewProfile { .. } => (
            "New profile".into(),
            "Its own library, reading progress and settings.".into(),
            action,
        ),
        Screen::ConvertDefault { .. } => (
            "Name the default profile".into(),
            "It becomes an ordinary profile under this name.".into(),
            action,
        ),
        Screen::AccountEmail { .. } => (
            "Sign in to sync".into(),
            "The email of your gideon account.".into(),
            action,
        ),
        Screen::AccountPassword { email, .. } => (
            "Sign in to sync".into(),
            format!("The password for {email}."),
            action,
        ),
        Screen::Search {
            source: Some(source),
            ..
        } => (
            format!("Search {}", source.name),
            "Titles in this source.".into(),
            action,
        ),
        Screen::Search { source: None, .. } => (
            "Search all sources".into(),
            "Titles in every installed source.".into(),
            action,
        ),
        Screen::HighlightNote { .. } => ("Note".into(), "A note on this highlight.".into(), action),
        _ => (String::new(), String::new(), action),
    }
}

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// The typed screen on top is shown as a sheet (desktop only).
    pub(in crate::ui) fn desk_dialog_open(&self) -> bool {
        self.desk.is_some() && self.stack.len() > 1 && self.stack.last().is_some_and(is_dialog)
    }

    pub(in crate::ui) fn desk_dialog_layout(&self, g: &Geom) -> Option<DialogLayout> {
        if !self.desk_dialog_open() {
            return None;
        }
        let pad = g.px(PAD_PT);
        let w = g.px(PANEL_W_PT).min(g.width.saturating_sub(g.px(16.0)));
        let x = g.width.saturating_sub(w) / 2;
        let y = g.toolbar.bottom();
        let inner = w.saturating_sub(pad * 2);
        let title = Rect::new(x + pad, y + pad, inner, g.px(20.0));
        let note = Rect::new(x + pad, title.bottom() + g.px(4.0), inner, g.px(18.0));
        let field = Rect::new(x + pad, note.bottom() + g.px(12.0), inner, g.px(FIELD_H_PT));
        let by = field.bottom() + g.px(20.0);
        let (_, _, action) = dialog_words(self.stack.last()?);
        let bw = |s: &str| (measure_text(g.pxf(13.0), s, true) + g.px(32.0)).max(g.px(84.0));
        let action = Rect::new(
            (x + w).saturating_sub(pad + bw(action)),
            by,
            bw(action),
            g.px(BUTTON_H_PT),
        );
        let cancel = Rect::new(
            action.x.saturating_sub(g.px(10.0) + bw("Cancel")),
            by,
            bw("Cancel"),
            g.px(BUTTON_H_PT),
        );
        let panel = Rect::new(x, y, w, action.bottom() + pad - y);
        Some(DialogLayout {
            panel,
            title,
            note,
            field,
            cancel,
            action,
        })
    }

    /// Where the field's text starts and how wide it may run.
    fn dialog_text_box(&self, g: &Geom, field: Rect) -> (u32, u32, u32) {
        let px = g.pxf(FIELD_PX_PT);
        let x = field.x + g.px(8.0);
        let y = field.y + field.h.saturating_sub((px * 1.25) as u32) / 2;
        (x, y, field.w.saturating_sub(g.px(16.0)))
    }

    /// Draw the sheet over the finished frame (light terms; dark mode maps
    /// it with the rest).
    pub(in crate::ui) fn draw_desk_dialog(&self, frame: &mut RgbPage, g: &Geom) {
        let Some(lay) = self.desk_dialog_layout(g) else {
            return;
        };
        let Some(screen) = self.stack.last() else {
            return;
        };
        let t = self.desk_theme();
        let (title, note, action) = dialog_words(screen);
        let p = lay.panel;
        fill_rect_rgb(frame, p.x, p.y, p.w, p.h, WHITE);
        stroke_rect_color(frame, p, 1, [0x88; 3]);
        // A sheet hangs from the toolbar: its top edge is the accent.
        fill_rect_rgb(frame, p.x, p.y, p.w, g.px(3.0), t.accent);
        text(
            frame,
            lay.title.x,
            lay.title.y,
            g.pxf(TITLE_PX_PT),
            &title,
            lay.title.w,
            true,
            BLACK,
        );
        text(
            frame,
            lay.note.x,
            lay.note.y,
            g.pxf(NOTE_PX_PT),
            &note,
            lay.note.w,
            false,
            MUTED,
        );

        // The field, with the focus ring: it always has the keyboard.
        let f = lay.field;
        fill_rect_rgb(frame, f.x, f.y, f.w, f.h, WHITE);
        stroke_rect_color(frame, f, g.px(2.0), t.accent);
        let mut owned = screen.clone();
        let raw = entry_text(&mut owned).cloned().unwrap_or_default();
        let masked = entry_spec(screen).is_some_and(|(_, m)| m);
        let caret = self.desk_caret(FieldOwner::Screen(self.stack.len()), &raw);
        let px = g.pxf(FIELD_PX_PT);
        let s = shown(&raw, masked);
        let pos = shown_offset(&raw, &s, caret.pos);
        let (tx, ty, room) = self.dialog_text_box(g, f);
        let (start, end) = visible(px, &s, pos, room);
        let x_of = |i: usize| tx + measure_text(px, &s[start..i.clamp(start, end)], false);
        let line_h = (px * 1.25) as u32;
        if let Some((a, b)) = caret.selection() {
            let (a, b) = (shown_offset(&raw, &s, a), shown_offset(&raw, &s, b));
            let (xa, xb) = (x_of(a), x_of(b));
            fill_rect_rgb(
                frame,
                xa,
                ty,
                xb.saturating_sub(xa),
                line_h,
                t.accent_wash(),
            );
        }
        if start < end {
            text(frame, tx, ty, px, &s[start..end], room + 2, false, BLACK);
        }
        if caret.selection().is_none() {
            fill_rect_rgb(frame, x_of(pos), ty, g.px(1.5).max(1), line_h, BLACK);
        }

        // Cancel, and the default button in the accent.
        let hover = self.desk.as_ref().and_then(|d| d.hover);
        let c = lay.cancel;
        let cancel_fill = if hover == Some(Hot::DialogCancel) {
            t.accent_wash()
        } else {
            WHITE
        };
        fill_rect_rgb(frame, c.x, c.y, c.w, c.h, cancel_fill);
        stroke_rect_color(frame, c, 1, BLACK);
        centered_text(frame, c, g.pxf(13.0), "Cancel", false, BLACK);
        let a = lay.action;
        fill_rect_rgb(frame, a.x, a.y, a.w, a.h, t.accent);
        centered_text(frame, a, g.pxf(13.0), action, true, WHITE);
    }

    /// Dim everything but the sheet, after any dark mapping.
    pub(in crate::ui) fn draw_desk_dialog_backdrop(&self, frame: &mut RgbPage, g: &Geom) {
        let Some(lay) = self.desk_dialog_layout(g) else {
            return;
        };
        let p = lay.panel;
        for y in 0..frame.height {
            for x in 0..frame.width {
                if p.contains(x, y) {
                    continue;
                }
                let i = ((y * frame.width + x) * 3) as usize;
                for c in &mut frame.pixels[i..i + 3] {
                    *c = (u32::from(*c) * 3 / 5) as u8;
                }
            }
        }
        let sh = g.px(6.0);
        for i in 0..sh {
            let shade = [(0x20 + i * 0x40 / sh.max(1)) as u8; 3];
            fill_rect_rgb(frame, p.x + i, p.bottom() + i, p.w, 1, shade);
        }
    }

    /// Everything while the sheet is open: it is modal. Keys go to the
    /// field (Return submits, Esc cancels); a click places the caret or
    /// presses a button; the window behind takes nothing.
    pub(in crate::ui) fn desk_dialog_event(&mut self, g: &Geom, event: UiEvent) -> Result<Flow> {
        let Some(lay) = self.desk_dialog_layout(g) else {
            return Ok(Flow::Continue);
        };
        match event {
            UiEvent::Tap { x, y } => {
                if lay.action.contains(x, y) {
                    return self.desk_entry_submit();
                }
                if lay.cancel.contains(x, y) {
                    return self.desk_back();
                }
                if lay.field.contains(x, y) {
                    self.desk_dialog_place_caret(g, lay.field, x);
                    self.render_current(RefreshMode::Partial)?;
                }
                Ok(Flow::Continue)
            }
            UiEvent::Hover { x, y } => {
                let hot = lay.cancel.contains(x, y).then_some(Hot::DialogCancel);
                let before = self.desk.as_ref().and_then(|d| d.hover);
                if hot != before {
                    if let Some(desk) = self.desk.as_mut() {
                        desk.hover = hot;
                    }
                    self.render_current(RefreshMode::Partial)?;
                }
                Ok(Flow::Continue)
            }
            UiEvent::Key { key, mods } => match self.desk_field_key(key, mods) {
                Some(result) => result,
                // ⌘W closes it, as Cancel; other shortcuts wait.
                None if mods.cmd && key == DeskKey::Char('w') => self.desk_back(),
                None => Ok(Flow::Continue),
            },
            UiEvent::Text { ch } => self.desk_text(ch),
            UiEvent::Appearance { dark } => self.desk_system_appearance(dark),
            _ => Ok(Flow::Continue),
        }
    }

    /// A click `x` in the field: the caret goes to the character there.
    fn desk_dialog_place_caret(&mut self, g: &Geom, field: Rect, x: u32) {
        let Some(screen) = self.stack.last().cloned() else {
            return;
        };
        let mut owned = screen.clone();
        let Some(raw) = entry_text(&mut owned).cloned() else {
            return;
        };
        let masked = entry_spec(&screen).is_some_and(|(_, m)| m);
        let owner = FieldOwner::Screen(self.stack.len());
        let caret = self.desk_caret(owner, &raw);
        let s = shown(&raw, masked);
        let px = g.pxf(FIELD_PX_PT);
        let (tx, _, room) = self.dialog_text_box(g, field);
        let (start, _) = visible(px, &s, shown_offset(&raw, &s, caret.pos), room);
        let at = offset_at(px, &s, start, x.saturating_sub(tx));
        let pos = text_offset(&raw, &s, at);
        if let Some(desk) = self.desk.as_mut() {
            desk.field = Some((owner, Caret { pos, anchor: None }));
        }
    }
}
