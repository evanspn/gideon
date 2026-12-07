//! The Kobo's bottom sheets, as Mac menus at the click.
//!
//! On a Kobo a sheet slides up from the bottom edge: a book file's actions,
//! a delete to confirm, a word's definition, the highlight's colours. In
//! the desktop window the same sheet opens as a menu where the click was
//! (the row that was double-clicked, the end of the selection, the word):
//! a [`Menu`], so it hovers, takes the arrow keys, Return and Esc, and
//! closes on a click outside like every other menu here.
//!
//! The sheet's own code still decides everything: the menu's rows are
//! `sheet_rows` (or the highlight's choices), and choosing one restores the
//! sheet and runs the row exactly as the Kobo's tap does
//! (`tap_sheet_row`, `highlight_pick`).

use super::*;

/// [`Menu::key`] of a menu standing in for a sheet.
pub(in crate::ui) const SHEET_MENU: &str = "\u{0}sheet";

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// Whether the open sheet is one the desktop shows as a menu.
    fn desk_sheet_is_menu(&self) -> bool {
        match &self.sheet {
            Some(Sheet::Highlight { .. }) => true,
            Some(
                Sheet::BookFile { .. }
                | Sheet::ConfirmDelete { .. }
                | Sheet::ConfirmDeleteBook { .. }
                | Sheet::CleanFinishedBooks { .. }
                | Sheet::Definition { .. }
                | Sheet::NoDictionary
                | Sheet::Book { .. }
                | Sheet::Profiles { .. },
            ) => !self.sheet_rows().1.is_empty(),
            _ => false,
        }
    }

    /// Before a desktop frame: a sheet the Kobo code just opened becomes a
    /// menu at the last click. Nothing on a Kobo.
    pub(in crate::ui) fn desk_sheet_to_menu(&mut self) {
        if self.desk.is_none() || !self.desk_sheet_is_menu() {
            return;
        }
        let Some(g) = self.desk_geom() else {
            return;
        };
        let (title, rows) = match self.sheet {
            Some(Sheet::Highlight { existing }) => {
                let now = self.highlight_color_now(existing);
                let rows = self
                    .highlight_choices(existing)
                    .into_iter()
                    .enumerate()
                    .map(|(i, label)| {
                        let on = gideon_core::HIGHLIGHT_COLORS
                            .get(i)
                            .is_some_and(|c| now.as_deref() == Some(*c));
                        let mark = if on { "\u{2713}" } else { "" };
                        (label, mark.to_string(), MenuAction::Highlight(i))
                    })
                    .collect::<Vec<_>>();
                ("Highlight".to_string(), rows)
            }
            _ => {
                let (title, rows) = self.sheet_rows();
                let rows = rows
                    .into_iter()
                    .enumerate()
                    // "Close" is what a click outside does.
                    .filter(|(_, (label, _, dismiss))| !(*dismiss && label == "Close"))
                    .map(|(i, (label, value, _))| (label, value, MenuAction::SheetRow(i)))
                    .collect::<Vec<_>>();
                (title, rows)
            }
        };
        let (x, y) = self
            .desk
            .as_ref()
            .and_then(|d| d.last_press)
            .unwrap_or((g.content.x + g.content.w / 2, g.content.y + g.content.h / 3));
        let rect = super::menu_rect(&g, x, y, &title, &rows);
        let sheet = self.sheet.take();
        if let Some(desk) = self.desk.as_mut() {
            desk.menu = Some(Menu {
                key: SHEET_MENU.to_string(),
                title,
                rows,
                rect,
                hot: None,
            });
            desk.menu_sheet = sheet;
            desk.searching = false;
        }
    }

    /// A row of a menu standing in for a sheet: put the sheet back and run
    /// the row. `None` for any other menu's rows.
    pub(in crate::ui) fn desk_sheet_menu_action(
        &mut self,
        action: &MenuAction,
    ) -> Option<Result<Flow>> {
        if let MenuAction::ScreenRow(i) = *action {
            return Some(self.desk_screen_menu_row(i));
        }
        let (MenuAction::SheetRow(i) | MenuAction::Highlight(i)) = *action else {
            return None;
        };
        let sheet = self.desk.as_mut().and_then(|d| d.menu_sheet.take());
        Some(match (sheet, action) {
            (Some(Sheet::Highlight { existing }), MenuAction::Highlight(_)) => {
                self.sheet = Some(Sheet::Highlight { existing });
                self.highlight_pick(i, existing)
            }
            (Some(sheet), MenuAction::SheetRow(_)) => {
                self.sheet = Some(sheet);
                let flow = self.tap_sheet_row(i);
                // A row that is not a button (a definition's lines) leaves
                // the sheet open: it is shown again as the menu.
                if flow.is_ok() && self.desk_sheet_is_menu() {
                    if let Err(e) = self.render_current(RefreshMode::Partial) {
                        return Some(Err(e));
                    }
                }
                flow
            }
            _ => self
                .render_current(RefreshMode::Partial)
                .map(|_| Flow::Continue),
        })
    }

    /// A menu closed without a choice: the sheet it stood for is dismissed,
    /// with the selection it was about (a menu screen it stood for is
    /// already off the stack).
    pub(in crate::ui) fn desk_menu_dismissed(&mut self) {
        if let Some(desk) = self.desk.as_mut() {
            desk.menu_screen = None;
        }
        let had = self
            .desk
            .as_mut()
            .and_then(|d| d.menu_sheet.take())
            .is_some();
        if had {
            self.selection = None;
        }
    }

    /// Where a Library item sits in the window, when it is in view: the
    /// menu for a PDF opens under it.
    pub(in crate::ui) fn desk_entry_anchor(&self, entry: &Entry) -> Option<(u32, u32)> {
        let g = self.desk_geom()?;
        if !self.desk_library_active() {
            return None;
        }
        let entries = self.desk_entries();
        let i = entries.iter().position(|e| e.key() == entry.key())?;
        let lib = self.desk_library_geom(&g);
        let items = Items::new(self.desk_view(), lib.list, entries.len(), &g);
        let scroll = self.desk_scroll().min(items.max_scroll());
        let cell = items.cell(i);
        let top = cell.y.checked_sub(scroll)?;
        if top + cell.h > lib.list.bottom() {
            return None;
        }
        Some((
            g.content.x + cell.x + g.px(60.0).min(cell.w / 2),
            g.content.y + top + cell.h.min(g.px(40.0)),
        ))
    }

    /// A book gideon cannot read (a PDF) was opened: its actions, as a
    /// menu at the item, led by opening it in the Mac's own app.
    pub(in crate::ui) fn desk_open_book_file(&mut self, entry: &Entry) -> Result<Flow> {
        let Some(g) = self.desk_geom() else {
            return Ok(Flow::Continue);
        };
        let mut rows = vec![(
            "Open with Default App".to_string(),
            "\u{21B5}".to_string(),
            MenuAction::OpenFile,
        )];
        rows.extend(
            self.desk_menu_rows(entry)
                .into_iter()
                .filter(|(_, _, a)| *a != MenuAction::Open),
        );
        let (x, y) = self
            .desk_entry_anchor(entry)
            .or_else(|| self.desk.as_ref().and_then(|d| d.last_press))
            .unwrap_or((g.content.x + g.content.w / 2, g.content.y + g.content.h / 3));
        let title = entry.title();
        let rect = super::menu_rect(&g, x, y, &title, &rows);
        if let Some(desk) = self.desk.as_mut() {
            desk.menu = Some(Menu {
                key: entry.key(),
                title,
                rows,
                rect,
                hot: Some(0),
            });
            desk.searching = false;
        }
        // The menu lies over a window that has not moved.
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }
}

/// The Kobo sheets that are panels of controls rather than rows (an
/// Internet Archive book's Download / Read now, a saved word's Remove /
/// Go to page): a popover at the click instead, as the Text popover is. The
/// panel is the sheet's own drawing, laid out at the popover's width; a
/// click on one of its buttons is the same button's click on the Kobo
/// sheet.
const POPOVER_W_PT: f32 = 440.0;
const POPOVER_TOP_PT: f32 = 8.0;

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    fn desk_popover_sheet(&self) -> bool {
        self.desk.is_some()
            && matches!(
                self.sheet,
                Some(Sheet::BookDownload { .. } | Sheet::SavedWord { .. })
            )
    }

    /// The open sheet's buttons, under the current layout.
    fn desk_popover_buttons(&self) -> Vec<book_search::Rect> {
        match &self.sheet {
            Some(Sheet::BookDownload { state, .. }) => {
                if Self::book_sheet_buttons(state).is_none() {
                    return Vec::new();
                }
                self.download_sheet_layout().buttons.to_vec()
            }
            Some(Sheet::SavedWord { word }) => {
                let (def, ctx) = self.word_sheet_text(word);
                self.word_sheet_layout(def.len(), ctx.len()).2.to_vec()
            }
            _ => Vec::new(),
        }
    }

    /// The layout the popover's sheet is drawn in: the popover's width,
    /// and exactly the sheet's height (so the sheet fills it).
    fn desk_popover_layout(&mut self, g: &Geom) -> UiLayout {
        let real = self.layout;
        let mut l = real;
        l.width = g.px(POPOVER_W_PT).min(real.width);
        self.layout = l;
        let h = self.sheet_bounds().map_or(l.height, |(_, h)| h);
        self.layout = real;
        // Room above the sheet, whose own top is a Kobo rule.
        l.height = h.max(1) + g.px(POPOVER_TOP_PT);
        l
    }

    /// Where the popover sits in the window: under the click, kept inside
    /// the window (above the click when there is no room under it).
    pub(in crate::ui) fn desk_popover_rect(&mut self, g: &Geom) -> Option<(Rect, UiLayout)> {
        if !self.desk_popover_sheet() {
            return None;
        }
        let l = self.desk_popover_layout(g);
        let (px, py) = self
            .desk
            .as_ref()
            .and_then(|d| d.last_press)
            .unwrap_or((g.content.x + g.content.w / 2, g.content.y + g.content.h / 3));
        let x = px.min(g.width.saturating_sub(l.width + g.px(8.0)));
        let below = py + g.px(6.0);
        let y = if below + l.height <= g.height {
            below
        } else {
            py.saturating_sub(l.height + g.px(6.0))
                .max(g.toolbar.bottom())
        };
        Some((Rect::new(x, y, l.width, l.height), l))
    }

    pub(in crate::ui) fn draw_desk_sheet_popover(&mut self, frame: &mut RgbPage, g: &Geom) {
        let Some((r, l)) = self.desk_popover_rect(g) else {
            return;
        };
        let real = self.layout;
        self.layout = l;
        let mut pop = RgbPage::new_white(r.w.max(1), r.h.max(1));
        match self.sheet {
            Some(Sheet::BookDownload { .. }) => self.overlay_book_download(&mut pop),
            Some(Sheet::SavedWord { .. }) => self.overlay_word_sheet(&mut pop),
            _ => {}
        }
        self.layout = real;
        // The Kobo sheet's heavy top rule goes; the popover has its accent edge.
        let rule = g.px(POPOVER_TOP_PT);
        fill_rect_rgb(
            &mut pop,
            0,
            rule,
            r.w,
            3.min(r.h.saturating_sub(rule)),
            WHITE,
        );
        let sh = g.px(4.0);
        for i in 0..sh {
            let shade = [(0x50 + i * 0x60 / sh.max(1)) as u8; 3];
            fill_rect_rgb(frame, r.x + i + 1, r.bottom() + i, r.w, 1, shade);
            fill_rect_rgb(frame, r.right() + i, r.y + i + 1, 1, r.h, shade);
        }
        copy_into_rgb(frame, &pop, r.x, r.y);
        stroke_rect_color(frame, r, 1, BLACK);
        let t = self.desk_theme();
        fill_rect_rgb(frame, r.x, r.y, r.w, g.px(3.0), t.accent);
    }

    /// A click while the popover is open: its buttons act as the Kobo
    /// sheet's; anywhere else closes it. `None` when none is open.
    pub(in crate::ui) fn desk_tap_sheet_popover(
        &mut self,
        g: &Geom,
        x: u32,
        y: u32,
    ) -> Option<Result<Flow>> {
        let (r, l) = self.desk_popover_rect(g)?;
        if !r.contains(x, y) {
            self.sheet = None;
            return Some(
                self.render_current(RefreshMode::Full)
                    .map(|_| Flow::Continue),
            );
        }
        let real = self.layout;
        self.layout = l;
        let hit = self
            .desk_popover_buttons()
            .iter()
            .position(|b| book_search::hit(*b, x - r.x, y - r.y));
        self.layout = real;
        let Some(i) = hit else {
            return Some(Ok(Flow::Continue));
        };
        // The same button on the sheet as the Kobo layout draws it.
        let b = self.desk_popover_buttons()[i];
        Some(self.tap_sheet(b.0 + b.2 / 2, b.1 + b.3 / 2))
    }
}

/// The Kobo's menu *screens* (a chapter's ⋮ menu and its "download from
/// here" picker): on a Kobo a full-screen list, here a context menu at the
/// click, as a sheet's actions are. The screen is pushed by the Kobo code
/// as ever; before the frame it comes off the stack into the menu, and a
/// row puts it back and runs the screen's own row (`activate`).
const SCREEN_MENU: &str = "\u{0}screen";

/// Whether `screen` is a Kobo menu screen the desktop shows as a menu.
pub(in crate::ui) fn is_menu_screen(screen: &Screen) -> bool {
    matches!(
        screen,
        Screen::ChapterMenu { .. } | Screen::DownloadAheadMenu { .. }
    )
}

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// The screen on top is drawn as something over the one under it: a
    /// sheet (`dialog`), or a menu screen whose row is running.
    pub(in crate::ui) fn desk_covered(&self) -> bool {
        self.desk_dialog_open()
            || (self.desk.is_some()
                && self.stack.len() > 1
                && self.stack.last().is_some_and(is_menu_screen))
    }

    /// Before a desktop frame: a menu screen the Kobo code just pushed
    /// becomes a menu at the last click. Nothing on a Kobo. Whether it
    /// did.
    pub(in crate::ui) fn desk_screen_to_menu(&mut self) -> bool {
        let Some(desk) = self.desk.as_ref() else {
            return false;
        };
        if desk.running_screen_menu
            || self.stack.len() < 2
            || !self.stack.last().is_some_and(is_menu_screen)
        {
            return false;
        }
        let Some(g) = self.desk_geom() else {
            return false;
        };
        let Some(screen) = self.stack.pop() else {
            return false;
        };
        let (title, rows) = match &screen {
            Screen::ChapterMenu {
                title,
                key,
                finished,
                download,
            } => {
                let all = chapter_menu_rows(download, key, *finished);
                // A row the Kobo greys out is left out; with nothing left,
                // the one hint row says why.
                let any = all.iter().any(|r| r.1);
                let rows = all
                    .into_iter()
                    .enumerate()
                    .filter(|(_, r)| r.1 || !any)
                    .map(|(i, r)| (r.0, String::new(), MenuAction::ScreenRow(i)))
                    .collect::<Vec<_>>();
                (title.clone(), rows)
            }
            Screen::DownloadAheadMenu {
                chapters, index, ..
            } => {
                let remaining = chapters.len().saturating_sub(*index);
                let rows = download_ahead_rows(remaining)
                    .into_iter()
                    .enumerate()
                    .map(|(i, (label, _))| (label, String::new(), MenuAction::ScreenRow(i)))
                    .collect::<Vec<_>>();
                ("Download from here".to_string(), rows)
            }
            _ => return false,
        };
        let (x, y) = self
            .desk
            .as_ref()
            .and_then(|d| d.last_press)
            .unwrap_or((g.content.x + g.content.w / 2, g.content.y + g.content.h / 3));
        let rect = super::menu_rect(&g, x, y, &title, &rows);
        if let Some(desk) = self.desk.as_mut() {
            desk.menu = Some(Menu {
                key: SCREEN_MENU.to_string(),
                title,
                rows,
                rect,
                hot: None,
            });
            desk.menu_screen = Some(screen);
            desk.searching = false;
        }
        true
    }

    /// Row `i` of a menu standing in for a menu screen: the screen goes
    /// back on top and its own row runs, drawn over the screen under it.
    fn desk_screen_menu_row(&mut self, i: usize) -> Result<Flow> {
        let Some(screen) = self.desk.as_mut().and_then(|d| d.menu_screen.take()) else {
            return self
                .render_current(RefreshMode::Partial)
                .map(|_| Flow::Continue);
        };
        self.stack.push(screen);
        if let Some(desk) = self.desk.as_mut() {
            desk.running_screen_menu = true;
        }
        let flow = self.activate(i, 0, 0);
        if let Some(desk) = self.desk.as_mut() {
            desk.running_screen_menu = false;
        }
        let flow = flow?;
        // What the row led to: another menu screen (the picker) opens as a
        // menu at the row; a menu screen left over is closed.
        if self.stack.last().is_some_and(is_menu_screen) {
            self.render_current(RefreshMode::Partial)?;
        }
        Ok(flow)
    }
}
