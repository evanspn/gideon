//! The window's own menus for what the Kobo shows as screens and sheets:
//! the profile picker (the sidebar's profile row), the queue the web sent
//! here (the toolbar's bell), and a chapter list's order (the toolbar's
//! Sort button). Menus are the Library's context menu ([`Menu`]), so they
//! draw, hover, take the arrow keys and close on a click outside the same
//! way.

use super::*;

/// [`Menu::key`] of the menus that act on no Library item.
pub(in crate::ui) const PROFILE_MENU: &str = "\u{0}profiles";
pub(in crate::ui) const SENDS_MENU: &str = "\u{0}sends";

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// The order the chapter list on top is in, for the toolbar.
    pub(in crate::ui) fn desk_chapter_sort_label(&self) -> &'static str {
        match self.stack.last() {
            Some(Screen::ChapterList { sort, .. } | Screen::DownloadedChapters { sort, .. }) => {
                match sort {
                    ChapterSort::Source => "Source order",
                    ChapterSort::Ascending => "Chapter 1 first",
                    ChapterSort::Descending => "Latest first",
                }
            }
            _ => "",
        }
    }

    /// The next order, without a repaint (the caller paints once).
    pub(in crate::ui) fn cycle_chapter_sort_quiet(&mut self) {
        if let Some(
            Screen::ChapterList { sort, page, .. } | Screen::DownloadedChapters { sort, page, .. },
        ) = self.stack.last_mut()
        {
            *sort = sort.next();
            *page = 0;
        }
    }

    fn desk_show_menu(
        &mut self,
        key: &str,
        title: &str,
        rows: Vec<(String, String, MenuAction)>,
        rect: Rect,
    ) -> Result<Flow> {
        if let Some(desk) = self.desk.as_mut() {
            desk.menu = Some(Menu {
                key: key.to_string(),
                title: title.to_string(),
                rows,
                rect,
                hot: None,
            });
            desk.searching = false;
        }
        // A menu lies over a window that has not moved.
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }

    /// The profile menu, rising from the sidebar's profile row.
    pub(in crate::ui) fn desk_open_profiles(&mut self, g: &Geom) -> Result<Flow> {
        let names = self.known_profiles();
        let mut rows: Vec<(String, String, MenuAction)> = names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let mark = if *name == self.active_profile {
                    "\u{2713}"
                } else {
                    ""
                };
                (name.clone(), mark.to_string(), MenuAction::Profile(i))
            })
            .collect();
        rows.push((
            "New profile\u{2026}".to_string(),
            String::new(),
            MenuAction::NewProfile,
        ));
        if names.iter().any(|p| p == gideon_core::DEFAULT_PROFILE) {
            rows.push((
                "Name the default profile\u{2026}".to_string(),
                String::new(),
                MenuAction::NameDefault,
            ));
        }
        let anchor = self
            .desk_sidebar_layout(g)
            .into_iter()
            .find(|(h, _)| *h == Hot::Profile)
            .map(|(_, r)| r)
            .unwrap_or(g.sidebar);
        let mut rect = menu_rect(g, anchor.x + g.px(8.0), anchor.y, "Profiles", &rows);
        rect.y = anchor.y.saturating_sub(rect.h + g.px(4.0));
        self.desk_show_menu(PROFILE_MENU, "Profiles", rows, rect)
    }

    /// The bell's menu: what the web queued, under the bell.
    pub(in crate::ui) fn desk_open_sends(&mut self, g: &Geom) -> Result<Flow> {
        let sends = crate::sync::cached_sends(&self.library_dir);
        if sends.is_empty() {
            return Ok(Flow::Continue);
        }
        let rows: Vec<(String, String, MenuAction)> = sends
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let value = match s.kind {
                    gideon_sync::supabase::SendKind::Title => "find & add",
                    gideon_sync::supabase::SendKind::File => "next sync",
                };
                (s.title.clone(), value.to_string(), MenuAction::Send(i))
            })
            .collect();
        let bell = self
            .desk_toolbar_layout(g)
            .into_iter()
            .find(|(t, _)| *t == Tool::Sends)
            .map(|(_, r)| r)
            .unwrap_or(g.toolbar);
        let title = "Sent to this Mac";
        let mut rect = menu_rect(g, bell.x, bell.bottom() + g.px(4.0), title, &rows);
        rect.x = bell.right().saturating_sub(rect.w);
        self.desk_show_menu(SENDS_MENU, title, rows, rect)
    }

    /// A row of one of the window's own menus. `None` for the Library's
    /// item actions.
    pub(in crate::ui) fn desk_window_menu_action(
        &mut self,
        action: &MenuAction,
    ) -> Option<Result<Flow>> {
        Some(match *action {
            MenuAction::Profile(i) => (|| {
                let Some(name) = self.known_profiles().into_iter().nth(i) else {
                    return self
                        .render_current(RefreshMode::Partial)
                        .map(|_| Flow::Continue);
                };
                if name == self.active_profile {
                    return self
                        .render_current(RefreshMode::Partial)
                        .map(|_| Flow::Continue);
                }
                self.switch_profile(&name)?;
                Ok(Flow::Continue)
            })(),
            MenuAction::NewProfile | MenuAction::NameDefault => (|| {
                self.keyboard_paints = 0;
                self.keyboard_shift = false;
                self.push(if *action == MenuAction::NewProfile {
                    Screen::NewProfile {
                        name: String::new(),
                    }
                } else {
                    Screen::ConvertDefault {
                        name: String::new(),
                    }
                })?;
                Ok(Flow::Continue)
            })(),
            MenuAction::Send(i) => (|| {
                let Some(item) = crate::sync::cached_sends(&self.library_dir)
                    .into_iter()
                    .nth(i)
                else {
                    return self
                        .render_current(RefreshMode::Partial)
                        .map(|_| Flow::Continue);
                };
                // A file send still listed is one whose download failed on
                // the network; the next sync retries it.
                if item.kind == gideon_sync::supabase::SendKind::File {
                    self.desk_notice(format!("{} arrives with the next sync", item.title));
                    return self
                        .render_current(RefreshMode::Partial)
                        .map(|_| Flow::Continue);
                }
                // As the Kobo's list does: mark it handled so the bell
                // clears, then search the sources for it.
                crate::sync::mark_send_opened_bg(&self.library_dir, &item.id);
                crate::sync::forget_cached_send(&self.library_dir, &item.id);
                self.run_global_search(&item.title)?;
                Ok(Flow::Continue)
            })(),
            _ => return None,
        })
    }
}

/// The Text popover (the book's Aa): the Kobo Text sheet and font list,
/// drawn in a popover anchored under the toolbar button rather than across
/// the page, so the page re-flows beside it. Its controls are the sheet's
/// own (`text_sheet`), laid out in the popover's frame.
impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// Where the popover sits in the window, when it is open.
    pub(in crate::ui) fn desk_text_popover_rect(&self, g: &Geom) -> Option<Rect> {
        if !self.text_popover_open() {
            return None;
        }
        let l = self.text_sheet_frame();
        let anchor = self
            .desk_toolbar_layout(g)
            .into_iter()
            .find(|(t, _)| *t == Tool::TextSettings)
            .map(|(_, r)| r);
        let right = anchor.map_or(g.width.saturating_sub(g.px(12.0)), |r| r.right());
        let top = anchor.map_or(0, |r| r.bottom()).max(g.toolbar.bottom()) + g.px(6.0);
        let w = l.width.min(g.width);
        Some(Rect::new(
            right
                .saturating_sub(w)
                .max(g.px(8.0).min(right.saturating_sub(w))),
            top,
            w,
            l.height.min(g.height.saturating_sub(top)),
        ))
    }

    pub(in crate::ui) fn draw_desk_text_popover(&self, frame: &mut RgbPage, g: &Geom) {
        let Some(r) = self.desk_text_popover_rect(g) else {
            return;
        };
        let mut pop = RgbPage::new_white(r.w.max(1), r.h.max(1));
        match self.sheet {
            Some(Sheet::BookText { preview }) => self.overlay_text_sheet(&mut pop, preview),
            Some(Sheet::BookFonts) => self.overlay_font_sheet(&mut pop),
            _ => return,
        }
        // A short shadow, then the popover in a hairline frame.
        let sh = g.px(4.0);
        for i in 0..sh {
            let shade = [(0x50 + i * 0x60 / sh.max(1)) as u8; 3];
            fill_rect_rgb(frame, r.x + i + 1, r.bottom() + i, r.w, 1, shade);
            fill_rect_rgb(frame, r.right() + i, r.y + i + 1, 1, r.h, shade);
        }
        copy_into_rgb(frame, &pop, r.x, r.y);
        stroke_rect_color(frame, r, 1, BLACK);
    }

    /// A click while the popover is open: its controls inside it; anywhere
    /// else closes it (and does nothing more), as a Mac popover does.
    pub(in crate::ui) fn desk_tap_text_popover(&mut self, r: Rect, x: u32, y: u32) -> Result<Flow> {
        if !r.contains(x, y) {
            self.sheet = None;
            // The page under it has not moved.
            self.render_current(RefreshMode::Partial)?;
            return Ok(Flow::Continue);
        }
        let (px, py) = (x - r.x, y - r.y);
        if matches!(self.sheet, Some(Sheet::BookFonts)) {
            self.tap_font_sheet(px, py)
        } else {
            self.tap_text_sheet(px, py)
        }
    }

    /// The size slider, dragged.
    pub(in crate::ui) fn desk_drag_text_popover(
        &mut self,
        r: Rect,
        x0: u32,
        y0: u32,
        x1: u32,
        released: bool,
    ) -> Result<Flow> {
        if r.contains(x0, y0) {
            self.drag_text_slider(x0 - r.x, y0 - r.y, x1.clamp(r.x, r.right()) - r.x, released)?;
        }
        Ok(Flow::Continue)
    }
}
