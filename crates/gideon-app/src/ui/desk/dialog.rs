//! The typed screens and the alerts as Mac sheets.
//!
//! Typed: naming a new profile, naming the default profile, signing in
//! (email, then password), a highlight's note, a manga search and a book
//! catalogue's search (the Internet Archive's with its recent searches).
//! Alerts: an error or info message, the update prompt (a progress bar
//! and Cancel while its download runs, see `update`) and the confirmation
//! before a source is removed.
//!
//! On a Kobo each is a full screen (with an on-screen keyboard, or a
//! message and a Back row). In the desktop window the screen is still
//! pushed (so its Kobo handler runs the action, from the same text), but it
//! is drawn as a small sheet dropped from the toolbar over the dimmed
//! window that was showing: a title, a line or two saying what it is about,
//! the field (the desktop field from `field`: caret, selection, ⌘C/⌘V,
//! masked for a password) when it has one, and Cancel beside the default
//! button in the accent. Return is the default button, Esc is Cancel, and
//! the window behind takes no clicks or shortcuts until it closes.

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
const RECENT_H_PT: f32 = 26.0;
/// The most lines of an alert's text the sheet shows.
const ALERT_LINES: usize = 12;

/// Whether `screen` is drawn as a sheet on the desktop.
pub(in crate::ui) fn is_dialog(screen: &Screen) -> bool {
    is_alert(screen)
        || matches!(
            screen,
            Screen::NewProfile { .. }
                | Screen::ConvertDefault { .. }
                | Screen::AccountEmail { .. }
                | Screen::AccountPassword { .. }
                | Screen::HighlightNote { .. }
                | Screen::Search { .. }
                | Screen::BookSearch { .. }
        )
}

/// Whether `screen` is an alert: words and buttons, no field.
pub(in crate::ui) fn is_alert(screen: &Screen) -> bool {
    matches!(
        screen,
        Screen::Message { .. } | Screen::UpdatePrompt { .. } | Screen::ConfirmRemoveSource { .. }
    )
}

/// The sheet's parts, in frame pixels. A part the sheet does not have (an
/// alert's field, a message's Cancel) is an empty rect.
pub(in crate::ui) struct DialogLayout {
    pub panel: Rect,
    pub title: Rect,
    pub note: Rect,
    /// The note, wrapped to the sheet.
    pub note_lines: Vec<String>,
    /// An update download's progress bar, between the title and the note.
    pub progress: Rect,
    pub field: Rect,
    /// A catalogue search's recent searches, one row each, and their label.
    pub recent_label: Rect,
    pub recent: Vec<(Rect, String)>,
    pub cancel: Rect,
    pub action: Rect,
}

/// The sheet's words: its title, the text under it, the default button's
/// label and the cancel button's (none: the default button is the only
/// one).
fn dialog_words(screen: &Screen) -> (String, String, &'static str, Option<&'static str>) {
    let action = entry_spec(screen).map_or("OK", |(a, _)| a);
    let cancel = Some("Cancel");
    match screen {
        Screen::NewProfile { .. } => (
            "New profile".into(),
            "Its own library, reading progress and settings.".into(),
            action,
            cancel,
        ),
        Screen::ConvertDefault { .. } => (
            "Name the default profile".into(),
            "It becomes an ordinary profile under this name.".into(),
            action,
            cancel,
        ),
        Screen::AccountEmail { .. } => (
            "Sign in to sync".into(),
            "The email of your gideon account.".into(),
            action,
            cancel,
        ),
        Screen::AccountPassword { email, .. } => (
            "Sign in to sync".into(),
            format!("The password for {email}."),
            action,
            cancel,
        ),
        Screen::Search {
            source: Some(source),
            ..
        } => (
            format!("Search {}", source.name),
            "Titles in this source.".into(),
            action,
            cancel,
        ),
        Screen::Search { source: None, .. } => (
            "Search all sources".into(),
            "Titles in every installed source.".into(),
            action,
            cancel,
        ),
        Screen::BookSearch { title, search, .. } => (
            title.clone(),
            if gideon_sources::archive::is_archive_search(search) {
                "Gutenberg, Open Library and the Internet Archive at once \u{B7} free EPUBs.".into()
            } else {
                "Titles in this catalogue.".into()
            },
            action,
            cancel,
        ),
        Screen::HighlightNote { .. } => (
            "Note".into(),
            "A note on this highlight.".into(),
            action,
            cancel,
        ),
        Screen::Message { title, body } => (title.clone(), body.clone(), "OK", None),
        // The Kobo's second line says how to answer it there.
        Screen::UpdatePrompt { body } => (
            "Update available".into(),
            body.lines().next().unwrap_or(body).to_string(),
            "Download",
            Some("Not now"),
        ),
        Screen::ConfirmRemoveSource { source } => (
            format!("Remove \u{201C}{}\u{201D}?", source.name),
            "Its downloaded chapters and your reading progress stay in the library.".into(),
            "Remove",
            cancel,
        ),
        _ => (String::new(), String::new(), action, cancel),
    }
}

/// The recent searches a catalogue search offers.
fn dialog_recent(screen: &Screen) -> &[String] {
    match screen {
        Screen::BookSearch { search, recent, .. }
            if gideon_sources::archive::is_archive_search(search) =>
        {
            recent
        }
        _ => &[],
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
        let screen = self.stack.last()?;
        let alert = is_alert(screen);
        let downloading = self.desk_update_sheet();
        let (_, note, action, cancel) = self.dialog_words_now(screen);
        let pad = g.px(PAD_PT);
        let w = g.px(PANEL_W_PT).min(g.width.saturating_sub(g.px(16.0)));
        let x = g.width.saturating_sub(w) / 2;
        let y = g.toolbar.bottom();
        let inner = w.saturating_sub(pad * 2);
        let title = Rect::new(x + pad, y + pad, inner, g.px(20.0));
        // An alert's text is what it says, so all of it (wrapped); a field's
        // is one line about the field.
        let note_px = g.pxf(NOTE_PX_PT);
        let line_h = g.px(18.0);
        let note_lines: Vec<String> = if alert && !downloading {
            note.lines()
                .flat_map(|line| wrap_text(note_px, line, inner))
                .take(ALERT_LINES)
                .collect()
        } else {
            vec![note]
        };
        // A download's bar sits under the title, the bytes so far under it.
        let progress = if downloading {
            Rect::new(x + pad, title.bottom() + g.px(12.0), inner, g.px(6.0))
        } else {
            Rect::new(x + pad, title.bottom(), inner, 0)
        };
        let note_top = if downloading {
            progress.bottom() + g.px(8.0)
        } else {
            title.bottom() + g.px(4.0)
        };
        let note = Rect::new(
            x + pad,
            note_top,
            inner,
            line_h * note_lines.len().max(1) as u32,
        );
        let field = if alert {
            Rect::new(x + pad, note.bottom(), inner, 0)
        } else {
            Rect::new(x + pad, note.bottom() + g.px(12.0), inner, g.px(FIELD_H_PT))
        };
        let recents = dialog_recent(screen);
        let (recent_label, recent, below) = if recents.is_empty() {
            (
                Rect::new(field.x, field.bottom(), 0, 0),
                Vec::new(),
                field.bottom(),
            )
        } else {
            let label = Rect::new(x + pad, field.bottom() + g.px(14.0), inner, g.px(16.0));
            let rh = g.px(RECENT_H_PT);
            let rows: Vec<(Rect, String)> = recents
                .iter()
                .enumerate()
                .map(|(i, q)| {
                    (
                        Rect::new(
                            x + pad,
                            label.bottom() + g.px(4.0) + i as u32 * rh,
                            inner,
                            rh,
                        ),
                        q.clone(),
                    )
                })
                .collect();
            let below = rows.last().map_or(label.bottom(), |(r, _)| r.bottom());
            (label, rows, below)
        };
        let by = below + g.px(20.0);
        let bw = |s: &str| (measure_text(g.pxf(13.0), s, true) + g.px(32.0)).max(g.px(84.0));
        // A download's sheet has no default button: Cancel stands alone.
        let action = if action.is_empty() {
            Rect::new((x + w).saturating_sub(pad), by, 0, g.px(BUTTON_H_PT))
        } else {
            Rect::new(
                (x + w).saturating_sub(pad + bw(action)),
                by,
                bw(action),
                g.px(BUTTON_H_PT),
            )
        };
        let gap = if action.is_empty() { 0 } else { g.px(10.0) };
        let cancel = match cancel {
            Some(label) => Rect::new(
                action.x.saturating_sub(gap + bw(label)),
                by,
                bw(label),
                g.px(BUTTON_H_PT),
            ),
            None => Rect::new(action.x, by, 0, 0),
        };
        let panel = Rect::new(x, y, w, action.bottom() + pad - y);
        Some(DialogLayout {
            panel,
            title,
            note,
            note_lines,
            progress,
            field,
            recent_label,
            recent,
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
        let (title, _, action, cancel_label) = self.dialog_words_now(screen);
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
        let note_px = g.pxf(NOTE_PX_PT);
        let line_h = lay.note.h / lay.note_lines.len().max(1) as u32;
        // An alert's text is the message itself: black, not a muted aside
        // (a download's byte count is an aside).
        let note_color = if is_alert(screen) && lay.progress.is_empty() {
            BLACK
        } else {
            MUTED
        };
        self.draw_desk_dialog_progress(frame, &lay);
        for (i, line) in lay.note_lines.iter().enumerate() {
            text(
                frame,
                lay.note.x,
                lay.note.y + i as u32 * line_h,
                note_px,
                line,
                lay.note.w,
                false,
                note_color,
            );
        }
        self.draw_desk_dialog_recent(frame, g, &lay);
        self.draw_desk_dialog_buttons(frame, g, &lay, action, cancel_label);
        if lay.field.is_empty() {
            return;
        }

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
    }

    /// A catalogue search's recent searches, under its field: a label, then
    /// one row each, washed under the pointer.
    fn draw_desk_dialog_recent(&self, frame: &mut RgbPage, g: &Geom, lay: &DialogLayout) {
        if lay.recent.is_empty() {
            return;
        }
        let t = self.desk_theme();
        let hover = self.desk.as_ref().and_then(|d| d.hover);
        let l = lay.recent_label;
        text(
            frame,
            l.x,
            l.y,
            g.pxf(11.0),
            "Recent searches",
            l.w,
            true,
            MUTED,
        );
        let px = g.pxf(FIELD_PX_PT);
        for (i, (r, q)) in lay.recent.iter().enumerate() {
            if hover == Some(Hot::DialogRecent(i)) {
                fill_rect_rgb(frame, r.x, r.y, r.w, r.h, t.accent_wash());
            }
            let ty = r.y + r.h.saturating_sub((px * 1.25) as u32) / 2;
            // A clock-less Mac list: the query, and a return arrow at the
            // right saying a click runs it.
            text(
                frame,
                r.x + g.px(8.0),
                ty,
                px,
                q,
                r.w.saturating_sub(g.px(40.0)),
                false,
                BLACK,
            );
            let arrow = "\u{21A9}";
            let aw = measure_text(px, arrow, false);
            text(
                frame,
                r.right().saturating_sub(aw + g.px(8.0)),
                ty,
                px,
                arrow,
                aw + 1,
                false,
                MUTED,
            );
            fill_rect_rgb(frame, r.x, r.bottom().saturating_sub(1), r.w, 1, ROW_RULE);
        }
    }

    /// An update download's bar: a track, filled in the accent to the
    /// share received, or a sliding segment while the size is unknown.
    fn draw_desk_dialog_progress(&self, frame: &mut RgbPage, lay: &DialogLayout) {
        let b = lay.progress;
        if b.is_empty() {
            return;
        }
        let Some((received, total)) = self.desk_update_progress() else {
            return;
        };
        let t = self.desk_theme();
        fill_rect_rgb(frame, b.x, b.y, b.w, b.h, [0xE4; 3]);
        stroke_rect_color(frame, b, 1, [0xC4; 3]);
        match super::update::share(received, total) {
            Some(share) => {
                let fill = (u64::from(b.w) * u64::from(share) / 1000) as u32;
                fill_rect_rgb(frame, b.x, b.y, fill, b.h, t.accent);
            }
            None => {
                let step = self
                    .desk
                    .as_ref()
                    .and_then(|d| d.update.as_ref())
                    .map_or(0, |u| u.step);
                let seg = b.w / 4;
                let travel = b.w + seg;
                let end = travel * (step + 1) / super::update::STEPS;
                let start = end.saturating_sub(seg);
                let end = end.min(b.w);
                if end > start {
                    fill_rect_rgb(frame, b.x + start, b.y, end - start, b.h, t.accent);
                }
            }
        }
    }

    /// The sheet's words, with an update download's in place of the
    /// update alert's while one runs.
    pub(in crate::ui) fn dialog_words_now(
        &self,
        screen: &Screen,
    ) -> (String, String, &'static str, Option<&'static str>) {
        match screen {
            Screen::UpdatePrompt { body } if self.desk_update_sheet() => {
                let (received, total) = self.desk_update_progress().unwrap_or((0, None));
                (
                    super::update::download_title(body),
                    super::update::progress_line(received, total),
                    "",
                    Some("Cancel"),
                )
            }
            _ => dialog_words(screen),
        }
    }

    /// Cancel (when the sheet has one), and the default button in the
    /// accent.
    fn draw_desk_dialog_buttons(
        &self,
        frame: &mut RgbPage,
        g: &Geom,
        lay: &DialogLayout,
        action: &str,
        cancel: Option<&str>,
    ) {
        let t = self.desk_theme();
        let hover = self.desk.as_ref().and_then(|d| d.hover);
        let c = lay.cancel;
        if let Some(label) = cancel.filter(|_| !c.is_empty()) {
            let cancel_fill = if hover == Some(Hot::DialogCancel) {
                t.accent_wash()
            } else {
                WHITE
            };
            fill_rect_rgb(frame, c.x, c.y, c.w, c.h, cancel_fill);
            stroke_rect_color(frame, c, 1, BLACK);
            centered_text(frame, c, g.pxf(13.0), label, false, BLACK);
        }
        let a = lay.action;
        if a.is_empty() {
            return;
        }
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
                    return self.desk_dialog_default();
                }
                if lay.cancel.contains(x, y) {
                    return self.desk_dialog_cancel();
                }
                if let Some(i) = lay.recent.iter().position(|(r, _)| r.contains(x, y)) {
                    return self.desk_dialog_recent(i);
                }
                if lay.field.contains(x, y) {
                    self.desk_dialog_place_caret(g, lay.field, x);
                    self.render_current(RefreshMode::Partial)?;
                }
                Ok(Flow::Continue)
            }
            UiEvent::Hover { x, y } => {
                let hot = if lay.cancel.contains(x, y) {
                    Some(Hot::DialogCancel)
                } else {
                    lay.recent
                        .iter()
                        .position(|(r, _)| r.contains(x, y))
                        .map(Hot::DialogRecent)
                };
                let before = self.desk.as_ref().and_then(|d| d.hover);
                if hot != before {
                    if let Some(desk) = self.desk.as_mut() {
                        desk.hover = hot;
                    }
                    self.render_current(RefreshMode::Partial)?;
                }
                Ok(Flow::Continue)
            }
            // An alert has no field: Return is its default button, Esc
            // (or ⌘W, or ⌘.) its Cancel.
            UiEvent::Key { key, mods } if lay.field.is_empty() => match key {
                DeskKey::Enter if !mods.cmd => self.desk_dialog_default(),
                DeskKey::Escape => self.desk_dialog_cancel(),
                DeskKey::Char('w' | '.') if mods.cmd => self.desk_dialog_cancel(),
                _ => Ok(Flow::Continue),
            },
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

    /// The default button: a typed screen's action, as its keyboard's
    /// action key; an alert's answer.
    fn desk_dialog_default(&mut self) -> Result<Flow> {
        // A download's sheet has only Cancel: Return does nothing.
        if self.desk_update_sheet() {
            return Ok(Flow::Continue);
        }
        match self.stack.last().cloned() {
            // Leaving it, without a Forward back into it.
            Some(Screen::Message { .. }) => self.pop().map(|_| Flow::Continue),
            Some(Screen::UpdatePrompt { .. }) => self.install_update(),
            Some(Screen::ConfirmRemoveSource { source }) => {
                self.remove_source(&source).map(|_| Flow::Continue)
            }
            _ => self.desk_entry_submit(),
        }
    }

    /// Cancel: an alert is left (no Forward back into it), a typed screen
    /// goes Back.
    fn desk_dialog_cancel(&mut self) -> Result<Flow> {
        if self.desk_update_sheet() {
            return self.desk_cancel_update();
        }
        if self.stack.last().is_some_and(is_alert) {
            return self.pop().map(|_| Flow::Continue);
        }
        self.desk_back()
    }

    /// Recent search `i` was clicked: it goes in the field and runs, as its
    /// chip does on the Kobo.
    fn desk_dialog_recent(&mut self, i: usize) -> Result<Flow> {
        let Some(Screen::BookSearch { search, recent, .. }) = self.stack.last().cloned() else {
            return Ok(Flow::Continue);
        };
        let Some(query) = recent.get(i).cloned() else {
            return Ok(Flow::Continue);
        };
        if let Some(Screen::BookSearch { query: q, .. }) = self.stack.last_mut() {
            *q = query.clone();
        }
        if let Some(desk) = self.desk.as_mut() {
            desk.hover = None;
        }
        self.run_archive_search(&search, &query)?;
        Ok(Flow::Continue)
    }
}
