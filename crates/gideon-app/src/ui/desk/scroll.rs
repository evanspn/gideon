//! The Kobo's long lists (chapters, a source's listings, search results,
//! catalogues, sources, a book's contents and marks) scroll in the desktop
//! window, by the pixel, as any Mac list does: no "‹ 1/5 ›" pager.
//!
//! The screens are still the Kobo's own, composed page by page at the
//! content area's size; the window shows a viewport across them. A frame
//! composes the (at most three) pages the viewport overlaps and copies each
//! visible pixel row from the page that holds it. A click is mapped the
//! other way: to the page holding the row under the pointer, and to where
//! the row sits on that page, so the Kobo hit-testing runs unchanged.
//!
//! The scroll offset belongs to the screen at its depth in the stack: a
//! screen pushed on top starts at the top, and Back finds the list where
//! it was left.

use super::*;

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// How many rows the screen on top lists, when it is one of the lists
    /// that scroll on the desktop. `None` elsewhere, and always on a Kobo.
    pub(in crate::ui) fn desk_list_rows(&self) -> Option<usize> {
        self.desk.as_ref()?;
        Some(match self.stack.last()? {
            Screen::BookSeries { books, .. } => books.len(),
            Screen::BookContents { entries, .. } => entries.len(),
            Screen::BookBookmarks { entries, .. } => entries.len(),
            Screen::BookHighlights { entries, .. } => entries.len(),
            Screen::Sources { rows, .. } => rows.len(),
            // The trailing "Search more sources" row.
            Screen::SearchResults { results, .. } => results.len() + 1,
            Screen::Popular { mangas, .. } => mangas.len(),
            Screen::BookList { feed, .. } => book_rows(feed).len(),
            Screen::MangaList { mangas, .. } => mangas.len(),
            Screen::ChapterList { chapters, .. } => chapters.len(),
            Screen::DownloadedChapters { entries, .. } => entries.len(),
            _ => return None,
        })
    }

    /// The tallest the list's scroll goes: the last row, and half a row of
    /// margin under it, at the window's bottom edge.
    pub(in crate::ui) fn desk_list_max_scroll(&self) -> u32 {
        let Some(n) = self.desk_list_rows() else {
            return 0;
        };
        let l = &self.layout;
        (l.title_h + n as u32 * l.row_h + l.row_h / 2).saturating_sub(l.height)
    }

    /// How far the list on top is scrolled, in pixels.
    pub(in crate::ui) fn desk_list_scroll(&self) -> u32 {
        let depth = self.stack.len().saturating_sub(1);
        let at = self
            .desk
            .as_ref()
            .and_then(|d| d.list_scroll.get(depth).copied())
            .unwrap_or(0);
        at.min(self.desk_list_max_scroll())
    }

    pub(in crate::ui) fn desk_set_list_scroll(&mut self, scroll: u32) {
        let depth = self.stack.len().saturating_sub(1);
        let scroll = scroll.min(self.desk_list_max_scroll());
        if let Some(desk) = self.desk.as_mut() {
            if desk.list_scroll.len() <= depth {
                desk.list_scroll.resize(depth + 1, 0);
            }
            desk.list_scroll[depth] = scroll;
        }
    }

    /// A screen is about to be pushed: it starts at its top.
    pub(in crate::ui) fn desk_forget_scroll_above(&mut self, depth: usize) {
        if let Some(desk) = self.desk.as_mut() {
            desk.list_scroll.truncate(depth);
        }
    }

    /// Show page `page` of the list on top (the Kobo paging state the
    /// screens compose and hit-test by).
    fn desk_set_list_page(&mut self, to: usize) {
        if let Some(
            Screen::BookSeries { page, .. }
            | Screen::BookContents { page, .. }
            | Screen::BookBookmarks { page, .. }
            | Screen::BookHighlights { page, .. }
            | Screen::Sources { page, .. }
            | Screen::SearchResults { page, .. }
            | Screen::Popular { page, .. }
            | Screen::BookList { page, .. }
            | Screen::MangaList { page, .. }
            | Screen::ChapterList { page, .. }
            | Screen::DownloadedChapters { page, .. },
        ) = self.stack.last_mut()
        {
            *page = to;
        }
    }

    /// The list on top, scrolled: `None` when the screen is not one of the
    /// scrolling lists.
    pub(in crate::ui) fn compose_desk_list(&mut self) -> Result<Option<RgbPage>> {
        let Some(n) = self.desk_list_rows() else {
            return Ok(None);
        };
        let (width, height, title_h, row_h) = (
            self.layout.width,
            self.layout.height,
            self.layout.title_h,
            self.layout.row_h.max(1),
        );
        let per = self.layout.rows_per_page().max(1);
        let pages = n.div_ceil(per).max(1);
        let scroll = self.desk_list_scroll();
        let first_row = (scroll.saturating_sub(title_h) / row_h) as usize;
        let last_row = ((scroll + height).saturating_sub(title_h) / row_h) as usize;
        let (first, last) = (first_row / per, (last_row / per).min(pages - 1));
        let was = self.current_page();
        // The sheet goes over the finished frame, not over each page.
        let sheet = self.sheet.take();
        let mut composed = Vec::new();
        for p in first..=last.max(first) {
            self.desk_set_list_page(p);
            match self.compose_final() {
                Ok(page) => composed.push((p, page)),
                Err(e) => {
                    self.sheet = sheet;
                    self.desk_set_list_page(was);
                    return Err(e);
                }
            }
        }
        self.sheet = sheet;
        self.desk_set_list_page(was);

        let mut out = RgbPage::new_white(width, height);
        let stride = width as usize * 3;
        for y in 0..height {
            let gy = scroll + y;
            let src = if gy < title_h {
                // Only the first page's strip is ever in view.
                composed
                    .iter()
                    .find(|(p, _)| *p == 0)
                    .map(|(_, page)| (page, gy))
            } else {
                let k = ((gy - title_h) / row_h) as usize;
                let off = (gy - title_h) % row_h;
                if k >= n {
                    None
                } else {
                    let p = k / per;
                    composed
                        .iter()
                        .find(|(q, _)| *q == p)
                        .map(|(_, page)| (page, title_h + (k - p * per) as u32 * row_h + off))
                }
            };
            let Some((page, sy)) = src else {
                continue;
            };
            if sy >= page.height || page.width != width {
                continue;
            }
            let (d, s) = (y as usize * stride, sy as usize * stride);
            out.pixels[d..d + stride].copy_from_slice(&page.pixels[s..s + stride]);
        }
        self.overlay_sheet(&mut out);
        Ok(Some(out))
    }

    /// Where a point in the content area lands on the list's pages: the
    /// page that holds the row under it is made current and the point is
    /// returned in that page's coordinates. `None` below the last row.
    /// Points on a screen that is not a scrolling list come back as they
    /// were.
    pub(in crate::ui) fn desk_list_point(&mut self, x: u32, y: u32) -> Option<(u32, u32)> {
        let Some(n) = self.desk_list_rows() else {
            return Some((x, y));
        };
        let (title_h, row_h) = (self.layout.title_h, self.layout.row_h.max(1));
        let per = self.layout.rows_per_page().max(1);
        let gy = self.desk_list_scroll() + y;
        if gy < title_h {
            self.desk_set_list_page(0);
            return Some((x, gy));
        }
        let k = ((gy - title_h) / row_h) as usize;
        if k >= n {
            return None;
        }
        self.desk_set_list_page(k / per);
        let off = (gy - title_h) % row_h;
        Some((x, title_h + (k % per) as u32 * row_h + off))
    }

    /// A long press (or right-click) at `at` in the content area, mapped
    /// onto the list's page when it is a scrolling list.
    pub(in crate::ui) fn desk_list_press(&mut self, at: Option<(u32, u32)>) -> Routed {
        let mapped = match at {
            Some((x, y)) if self.sheet.is_none() => self.desk_list_point(x, y),
            other => other,
        };
        match mapped {
            Some((x, y)) => Routed::Pass(UiEvent::LongPress { x, y }),
            None => Routed::Done(Ok(Flow::Continue)),
        }
    }

    /// The wheel or a trackpad over the list: move it by `dy` pixels
    /// (positive shows what is below).
    pub(in crate::ui) fn desk_scroll_list(&mut self, dy: i32) -> Result<Flow> {
        let now = self.desk_list_scroll();
        let max = self.desk_list_max_scroll();
        let next = (i64::from(now) + i64::from(dy)).clamp(0, i64::from(max)) as u32;
        if next != now {
            self.desk_set_list_scroll(next);
            self.render_current(RefreshMode::Partial)?;
        }
        Ok(Flow::Continue)
    }

    /// The keyboard on a scrolling list: ↑↓ a row, Page Up/Down (and
    /// Space) a window less a row, Home and End to the ends. `None` for a
    /// key the list does not use.
    pub(in crate::ui) fn desk_list_key(&mut self, key: DeskKey) -> Option<Result<Flow>> {
        self.desk_list_rows()?;
        let l = &self.layout;
        let row = l.row_h as i32;
        let page = (l.height.saturating_sub(l.title_h + l.row_h) as i32).max(row);
        let max = self.desk_list_max_scroll() as i32;
        let dy = match key {
            DeskKey::Down => row,
            DeskKey::Up => -row,
            DeskKey::PageDown | DeskKey::Space => page,
            DeskKey::PageUp => -page,
            DeskKey::Home => -max,
            DeskKey::End => max,
            _ => return None,
        };
        Some(self.desk_scroll_list(dy))
    }
}
