//! The desktop layout's book reader.
//!
//! A book is read with the Kobo's own reader (pagination, the footer,
//! highlights, the dictionary, the text sheet), laid out for a reading
//! column instead of the content area: the sidebar goes, the toolbar shows
//! the book, its chapter and the page, with "Aa" for the text settings, and
//! a window wide enough sets two pages side by side. The text size is read
//! in points and scaled for the screen (see `book_page_metrics`), so it
//! stays the same physical size on a Retina display and does not grow with
//! the window: a wider window gets a second column, not longer lines.

use super::*;

/// The longest line a single column allows, in points (about 75
/// characters at the default size).
const COLUMN_MAX_PT: f32 = 680.0;
/// Each of two columns, at most.
const TWO_COLUMN_MAX_PT: f32 = 560.0;
/// Two columns need a window this wide.
const TWO_COLUMN_MIN_PT: f32 = 1000.0;
/// The space between two columns.
const GUTTER_PT: f32 = 56.0;
/// The least space left and right of the text.
const SIDE_PT: f32 = 40.0;

impl Geom {
    /// The window while a book is open: the toolbar, no sidebar, and the
    /// content area set to the (first) reading column, centred.
    pub fn reading(width: u32, height: u32, scale: f32, two: bool) -> Self {
        let mut g = Geom::new(width, height, scale, true);
        let points = width as f32 / g.scale;
        let avail = width.saturating_sub(g.px(SIDE_PT) * 2);
        let (columns, col_w, gap) = if two && points >= TWO_COLUMN_MIN_PT {
            let gap = g.px(GUTTER_PT);
            let col = (avail.saturating_sub(gap) / 2).min(g.px(TWO_COLUMN_MAX_PT));
            (2, col, gap)
        } else {
            (1, avail.min(g.px(COLUMN_MAX_PT)), 0)
        };
        let total = col_w * columns + gap * (columns - 1);
        g.content = Rect::new(
            width.saturating_sub(total) / 2,
            g.content.y,
            col_w.max(1),
            g.content.h,
        );
        g.columns = columns;
        g.gap = gap;
        g
    }
}

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// A book is open (or opening), in the desktop layout.
    pub(in crate::ui) fn desk_reading_book(&self) -> bool {
        self.desk.as_ref().is_some_and(|d| d.opening_book)
            || (self.desk.is_some()
                && self
                    .stack
                    .iter()
                    .any(|s| matches!(s, Screen::BookReader { .. })))
    }

    pub(in crate::ui) fn desk_book_two_columns(&self) -> bool {
        let Some(desk) = self.desk.as_ref() else {
            return false;
        };
        if let Some(two) = desk.book_two.get() {
            return two;
        }
        let two = self.desk_prefs().book_columns != "one";
        desk.book_two.set(Some(two));
        two
    }

    /// How many pages one turn moves: two when they are side by side.
    pub(in crate::ui) fn desk_book_step(&self) -> usize {
        if self.desk.is_none() {
            return 1;
        }
        self.desk_geom().map_or(1, |g| g.columns.max(1) as usize)
    }

    /// Lay the screens out again when the content area changed size under
    /// them: opening or closing a book changes it.
    pub(in crate::ui) fn desk_sync_layout(&mut self) {
        let Some((w, h)) = self.desk_content_size() else {
            return;
        };
        if (self.layout.width, self.layout.height) == (w, h) {
            return;
        }
        self.rebuild_layout();
        if let Some(i) = self
            .stack
            .iter()
            .rposition(|s| matches!(s, Screen::BookReader { .. }))
        {
            self.reflow_book_pages(i);
        }
    }

    /// Two pages side by side: the open spread's left page, then the one
    /// after it. `None` when the book is not open at the top, or one column.
    pub(in crate::ui) fn compose_desk_book_spread(&mut self) -> Result<Option<RgbPage>> {
        let Some(g) = self.desk_geom() else {
            return Ok(None);
        };
        if g.columns < 2 {
            return Ok(None);
        }
        let Some(Screen::BookReader { page, pages, .. }) = self.stack.last() else {
            return Ok(None);
        };
        let (shown, count) = (*page, pages.len());
        let left = shown - shown % 2;
        self.desk_set_book_page(left);
        let first = self.compose_final();
        let second = if left + 1 < count {
            // The second page carries no sheet: a sheet sits over the first.
            let sheet = self.sheet.take();
            let selection = self.selection.take();
            self.desk_set_book_page(left + 1);
            let second = self.compose_final();
            self.sheet = sheet;
            self.selection = selection;
            Some(second)
        } else {
            None
        };
        self.desk_set_book_page(shown);
        let first = first?;
        let (cw, ch) = (first.width * 2 + g.gap, first.height);
        let mut canvas = RgbPage::new_white(cw, ch);
        if self.load_settings().book_night {
            fill_rect_rgb(&mut canvas, 0, 0, cw, ch, BLACK);
        }
        copy_into_rgb(&mut canvas, &first, 0, 0);
        if let Some(second) = second {
            copy_into_rgb(&mut canvas, &second?, first.width + g.gap, 0);
        }
        Ok(Some(canvas))
    }

    fn desk_set_book_page(&mut self, to: usize) {
        if let Some(Screen::BookReader { page, .. }) = self.stack.last_mut() {
            *page = to;
        }
    }

    /// A click on the page: the left third back, the right third on; the
    /// middle does nothing (on the Kobo it closes the book, which the
    /// toolbar's back button and Esc do here).
    pub(in crate::ui) fn desk_book_tap(&mut self, g: &Geom, x: u32) -> Result<Flow> {
        let third = g.width / 3;
        if x < third {
            self.flip_page(-1)?;
        } else if x >= g.width - third {
            self.flip_page(1)?;
        }
        Ok(Flow::Continue)
    }

    /// "Aa": the text settings (size, spacing, margins, font, night), the
    /// Kobo reader's own sheet, over the page. Again closes it.
    pub(in crate::ui) fn desk_book_text_settings(&mut self) -> Result<Flow> {
        if matches!(self.sheet, Some(Sheet::BookText { .. } | Sheet::BookFonts)) {
            self.sheet = None;
        } else if matches!(self.stack.last(), Some(Screen::BookReader { .. })) {
            self.sheet = Some(Sheet::BookText { preview: None });
        } else {
            return Ok(Flow::Continue);
        }
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }

    /// The toolbar while reading: the book's title, then the chapter and
    /// the page(s).
    pub(in crate::ui) fn draw_desk_book_title(
        &self,
        frame: &mut RgbPage,
        g: &Geom,
        x: u32,
        right: u32,
    ) {
        let reader = self
            .stack
            .iter()
            .rev()
            .find(|s| matches!(s, Screen::BookReader { .. }));
        let Some(Screen::BookReader {
            book,
            text: book_text,
            chapter,
            pages,
            page,
        }) = reader
        else {
            return;
        };
        let bar = g.toolbar;
        let px = g.pxf(14.0);
        let ty = bar.y + bar.h.saturating_sub(px as u32) / 2;
        let room = right.saturating_sub(x);
        let w = text(frame, x, ty, px, &book.title, room * 3 / 5, true, BLACK);
        let chapter_name = book_text
            .contents()
            .iter()
            .rev()
            .find(|e| e.chapter <= *chapter)
            .map(|e| e.title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| format!("Chapter {}", chapter + 1));
        let count = pages.len().max(1);
        let step = g.columns.max(1) as usize;
        let left = page - page % step;
        let page_label = if step == 2 && left + 1 < count {
            format!("pages {}\u{2013}{} of {count}", left + 1, left + 2)
        } else {
            format!("page {} of {count}", left + 1)
        };
        let cx = x + w + g.px(10.0);
        text(
            frame,
            cx,
            ty + g.px(1.5),
            g.pxf(12.5),
            &format!("{chapter_name} \u{00B7} {page_label}"),
            right.saturating_sub(cx),
            false,
            MUTED,
        );
    }
}
