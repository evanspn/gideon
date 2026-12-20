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
//!
//! The Kobo's title strip over the rows held the pager; with the pager
//! gone it is blank, so the window starts at the first row. A list whose
//! strip carries something of its own (Saved words' tabs) keeps it as a
//! header that scrolls away with the rows. The Internet Archive's results
//! and Saved words are two rows tall, and are paged from a footer on the
//! Kobo: here they scroll like the rest, and the results fetch the next
//! page of the search when the end comes into view.

use super::*;

/// How a scrolling list's rows sit on the Kobo pages it is composed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) struct ListGeom {
    /// How many rows.
    pub n: usize,
    /// A strip of the first page kept over the rows (0: none).
    pub head: u32,
    /// Where the first row sits on a page.
    pub top: u32,
    pub row_h: u32,
    /// Rows to a page.
    pub per: usize,
    /// How tall a row is in the window: the page's `row_h`, or taller for
    /// a list the desktop draws itself (`covers`), whose rows are mapped
    /// onto the page's for its hit-testing.
    pub vrow_h: u32,
}

impl ListGeom {
    /// Where virtual row pixel `gy` (scrolled list coordinates) is drawn:
    /// the page and the y on it. `None` past the last row.
    fn locate(&self, gy: u32) -> Option<(usize, u32)> {
        if gy < self.head {
            return Some((0, gy));
        }
        let k = ((gy - self.head) / self.vrow_h) as usize;
        if k >= self.n {
            return None;
        }
        let off = (gy - self.head) % self.vrow_h * self.row_h / self.vrow_h;
        Some((
            k / self.per,
            self.top + (k % self.per) as u32 * self.row_h + off,
        ))
    }
}

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// How the screen on top lays out its rows, when it is one of the lists
    /// that scroll on the desktop. `None` elsewhere, and always on a Kobo.
    pub(in crate::ui) fn desk_list_geom(&self) -> Option<ListGeom> {
        self.desk.as_ref()?;
        let l = &self.layout;
        let plain = |n: usize| ListGeom {
            n,
            head: 0,
            top: l.title_h,
            row_h: l.row_h.max(1),
            per: l.rows_per_page().max(1),
            vrow_h: l.row_h.max(1),
        };
        // The source lists draw their own rows, with covers (`covers`).
        let covered = |n: usize| ListGeom {
            vrow_h: self.desk_cover_row_h(),
            ..plain(n)
        };
        Some(match self.stack.last()? {
            Screen::BookSeries { books, .. } => plain(books.len()),
            Screen::BookContents { entries, .. } => plain(entries.len()),
            Screen::BookBookmarks { entries, .. } => plain(entries.len()),
            Screen::BookHighlights { entries, .. } => plain(entries.len()),
            Screen::Sources { rows, .. } => plain(rows.len()),
            Screen::Listings { .. } => plain(3),
            // The trailing "Search more sources" row.
            Screen::SearchResults { results, .. } => covered(results.len() + 1),
            Screen::Popular { mangas, .. } => covered(mangas.len()),
            Screen::BookList { feed, .. } => plain(book_rows(feed).len()),
            Screen::MangaList { mangas, .. } => covered(mangas.len()),
            Screen::ChapterList { chapters, .. } => plain(chapters.len()),
            Screen::DownloadedChapters { entries, .. } => plain(entries.len()),
            // The empty and error states are a message and a button.
            Screen::BookResults { feed, error, .. }
                if error.is_none() && !feed.entries.is_empty() =>
            {
                ListGeom {
                    n: feed.entries.len(),
                    head: 0,
                    top: l.content_top(),
                    row_h: book_search::result_row_h(l).max(1),
                    per: book_search::results_per_page(l),
                    vrow_h: book_search::result_row_h(l).max(1),
                }
            }
            Screen::Words {
                entries,
                book,
                this_book,
                ..
            } => {
                let n = entries
                    .iter()
                    .filter(|w| !*this_book || book.as_deref() == Some(w.book.as_str()))
                    .count();
                if n == 0 {
                    return None;
                }
                ListGeom {
                    n,
                    // The tabs and the count.
                    head: l.title_h,
                    top: l.content_top(),
                    row_h: words::word_row_h(l).max(1),
                    per: words::words_per_page(l),
                    vrow_h: words::word_row_h(l).max(1),
                }
            }
            _ => return None,
        })
    }

    /// How many rows the scrolling list on top has.
    pub(in crate::ui) fn desk_list_rows(&self) -> Option<usize> {
        self.desk_list_geom().map(|g| g.n)
    }

    /// The tallest the list's scroll goes: the last row, and half a row of
    /// margin under it, at the window's bottom edge.
    pub(in crate::ui) fn desk_list_max_scroll(&self) -> u32 {
        let Some(lg) = self.desk_list_geom() else {
            return 0;
        };
        (lg.head + lg.n as u32 * lg.vrow_h + lg.vrow_h / 2).saturating_sub(self.layout.height)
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
            | Screen::DownloadedChapters { page, .. }
            | Screen::BookResults { page, .. }
            | Screen::Words { page, .. },
        ) = self.stack.last_mut()
        {
            *page = to;
        }
    }

    /// The list on top, scrolled: `None` when the screen is not one of the
    /// scrolling lists.
    pub(in crate::ui) fn compose_desk_list(&mut self) -> Result<Option<RgbPage>> {
        let Some(lg) = self.desk_list_geom() else {
            return Ok(None);
        };
        if self.desk_cover_list_on_top() {
            return self.compose_desk_cover_list(lg).map(Some);
        }
        let (width, height) = (self.layout.width, self.layout.height);
        let scroll = self.desk_list_scroll();
        let pages: Vec<usize> = {
            let mut v: Vec<usize> = (0..height)
                .step_by(lg.row_h.max(1) as usize / 2 + 1)
                .chain(std::iter::once(height - 1))
                .filter_map(|y| lg.locate(scroll + y).map(|(p, _)| p))
                .collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        let was = self.current_page();
        // The sheet goes over the finished frame, not over each page.
        let sheet = self.sheet.take();
        let mut composed = Vec::new();
        for &p in &pages {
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
            let Some((p, sy)) = lg.locate(scroll + y) else {
                continue;
            };
            let Some((_, page)) = composed.iter().find(|(q, _)| *q == p) else {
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
        let Some(lg) = self.desk_list_geom() else {
            return Some((x, y));
        };
        let (page, y) = lg.locate(self.desk_list_scroll() + y)?;
        self.desk_set_list_page(page);
        Some((x, y))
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
        // The Internet Archive's results: the end in view fetches the next
        // page of the search, under it.
        if dy > 0 && next + self.layout.row_h * 2 >= max && self.load_more_book_results()? {
            self.render_current(RefreshMode::Partial)?;
        }
        Ok(Flow::Continue)
    }

    /// The keyboard on a scrolling list: ↑↓ a row, Page Up/Down (and
    /// Space) a window less a row, Home and End to the ends. `None` for a
    /// key the list does not use.
    pub(in crate::ui) fn desk_list_key(&mut self, key: DeskKey) -> Option<Result<Flow>> {
        let lg = self.desk_list_geom()?;
        let l = &self.layout;
        let row = lg.vrow_h as i32;
        let page = (l.height.saturating_sub(lg.vrow_h) as i32).max(row);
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

/// Discover scrolls too: its cards, then every installed source as a row.
/// The page is composed as tall as it needs (the Kobo clips the sources at
/// its nav bar) and the window shows it from just under the blank strip.
impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    fn desk_discover_active(&self) -> bool {
        self.desk.is_some()
            && self.sheet.is_none()
            && matches!(self.stack.last(), Some(Screen::Home))
    }

    /// How tall Discover's page is, the blank strip included.
    fn desk_discover_height(&self) -> u32 {
        let l = &self.layout;
        let n = self
            .gateway
            .installed_sources()
            .map(|s| s.len())
            .unwrap_or(0)
            .max(1) as u32;
        let head_h = l.row_h * 2 / 3;
        self.discover_sources_top() + head_h + l.pad / 2 + n * self.discover_source_line_h() + l.pad
    }

    pub(in crate::ui) fn desk_discover_max_scroll(&self) -> u32 {
        self.desk_discover_height()
            .saturating_sub(self.layout.title_h + self.layout.height)
    }

    pub(in crate::ui) fn desk_discover_scroll(&self) -> u32 {
        self.desk
            .as_ref()
            .map_or(0, |d| d.discover_scroll)
            .min(self.desk_discover_max_scroll())
    }

    /// Discover, scrolled: `None` on any other screen.
    pub(in crate::ui) fn compose_desk_discover(&mut self) -> Option<RgbPage> {
        if !self.desk_discover_active() {
            return None;
        }
        let (width, height) = (self.layout.width, self.layout.height);
        let tall = self.desk_discover_height() + self.layout.nav_h;
        let saved = self.layout;
        self.layout.height = tall.max(height);
        let page = self.compose_discover();
        self.layout = saved;
        let origin = self.layout.title_h + self.desk_discover_scroll();
        let mut out = RgbPage::new_white(width, height);
        let stride = width as usize * 3;
        let end = self.desk_discover_height();
        for y in 0..height {
            let sy = origin + y;
            // Past the last row: the nav bar the Kobo draws stays out.
            if sy >= end || sy >= page.height {
                break;
            }
            let (d, s) = (y as usize * stride, sy as usize * stride);
            out.pixels[d..d + stride].copy_from_slice(&page.pixels[s..s + stride]);
        }
        Some(out)
    }

    /// A click on Discover at (`x`, `y`) in the content area: a source row
    /// opens its listings here; anything else goes to the Kobo screen at
    /// the point on its page.
    pub(in crate::ui) fn desk_discover_tap(&mut self, x: u32, y: u32) -> Option<Routed> {
        if !self.desk_discover_active() {
            return None;
        }
        let vy = y + self.layout.title_h + self.desk_discover_scroll();
        if vy >= self.desk_discover_height() {
            return Some(Routed::Done(Ok(Flow::Continue)));
        }
        if let Some(source) = self.discover_source_at(vy) {
            return Some(Routed::Done(
                self.push(Screen::Listings { source })
                    .map(|_| Flow::Continue),
            ));
        }
        if vy >= self.layout.nav_top() {
            return Some(Routed::Done(Ok(Flow::Continue)));
        }
        Some(Routed::Pass(UiEvent::Tap { x, y: vy }))
    }

    /// The wheel (or a key) over Discover. `None` on any other screen.
    pub(in crate::ui) fn desk_discover_scroll_by(&mut self, dy: i32) -> Option<Result<Flow>> {
        if !self.desk_discover_active() {
            return None;
        }
        let now = self.desk_discover_scroll();
        let max = self.desk_discover_max_scroll();
        let next = (i64::from(now) + i64::from(dy)).clamp(0, i64::from(max)) as u32;
        if next == now {
            return Some(Ok(Flow::Continue));
        }
        if let Some(desk) = self.desk.as_mut() {
            desk.discover_scroll = next;
        }
        Some(
            self.render_current(RefreshMode::Partial)
                .map(|_| Flow::Continue),
        )
    }

    /// ↑↓, Page Up/Down, Space, Home and End on Discover.
    pub(in crate::ui) fn desk_discover_key(&mut self, key: DeskKey) -> Option<Result<Flow>> {
        if !self.desk_discover_active() {
            return None;
        }
        let l = &self.layout;
        let row = l.row_h as i32;
        let page = (l.height.saturating_sub(l.row_h) as i32).max(row);
        let max = self.desk_discover_max_scroll() as i32;
        let dy = match key {
            DeskKey::Down => row,
            DeskKey::Up => -row,
            DeskKey::PageDown | DeskKey::Space => page,
            DeskKey::PageUp => -page,
            DeskKey::Home => -max,
            DeskKey::End => max,
            _ => return None,
        };
        self.desk_discover_scroll_by(dy)
    }
}
