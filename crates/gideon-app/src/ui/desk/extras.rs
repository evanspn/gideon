//! The Library's desktop-only actions: Show in Finder, Mark series as
//! read, Download next N chapters, and files dropped on the window.

use super::*;

/// The batch sizes "Download next" offers.
pub(in crate::ui) const DOWNLOAD_NEXT: [usize; 2] = [5, 10];

#[cfg(test)]
thread_local! {
    /// What `open -R` would be asked to reveal; recorded instead in tests.
    pub(in crate::ui) static REVEALED: std::cell::RefCell<Vec<PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
thread_local! {
    /// What `open` would be asked to open; recorded instead in tests.
    pub(in crate::ui) static OPENED: std::cell::RefCell<Vec<PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Open `path` in the app the Mac opens its kind of file with (Preview,
/// for a PDF).
fn open_with_default_app(path: &Path) {
    #[cfg(test)]
    OPENED.with(|r| r.borrow_mut().push(path.to_path_buf()));
    #[cfg(all(not(test), target_os = "macos"))]
    {
        let _ = std::process::Command::new("open").arg(path).spawn();
    }
    #[cfg(all(not(test), not(target_os = "macos")))]
    let _ = path;
}

/// Select `path` in a Finder window.
fn reveal_in_finder(path: &Path) {
    #[cfg(test)]
    REVEALED.with(|r| r.borrow_mut().push(path.to_path_buf()));
    #[cfg(all(not(test), target_os = "macos"))]
    {
        let _ = std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn();
    }
    #[cfg(all(not(test), not(target_os = "macos")))]
    let _ = path;
}

/// `chapters` in reading order: by chapter number when every chapter has
/// one, else the source's list reversed (sources list newest first). The
/// same rule [`next_chapter`] walks by.
fn reading_order(chapters: &[ChapterEntry]) -> Vec<ChapterEntry> {
    let mut out = chapters.to_vec();
    if out.iter().all(|c| c.num.is_some()) {
        out.sort_by(|a, b| {
            a.num
                .partial_cmp(&b.num)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    } else {
        out.reverse();
    }
    out
}

/// The next `count` chapters to fetch: those after the furthest one on
/// disk, in reading order, that are not on disk yet.
pub(in crate::ui) fn next_to_download(
    chapters: &[ChapterEntry],
    downloaded: &dyn Fn(&str) -> bool,
    count: usize,
) -> Vec<ChapterEntry> {
    let ordered = reading_order(chapters);
    let start = ordered
        .iter()
        .rposition(|c| downloaded(&c.id))
        .map_or(0, |i| i + 1);
    ordered[start..]
        .iter()
        .filter(|c| !downloaded(&c.id))
        .take(count)
        .cloned()
        .collect()
}

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// The rows these actions add to an entry's context menu.
    pub(in crate::ui) fn desk_extra_rows(
        &self,
        entry: &Entry,
    ) -> Vec<(String, String, MenuAction)> {
        if matches!(entry, Entry::Series(card) if self.is_cloud_card(card)) {
            return Vec::new(); // these all act on files
        }
        let mut rows = vec![(
            "Show in Finder".to_string(),
            String::new(),
            MenuAction::ShowInFinder,
        )];
        if let Entry::Series(card) = entry {
            rows.push((
                "Mark series as read".to_string(),
                String::new(),
                MenuAction::MarkSeriesRead,
            ));
            // Only a series that came from a source can fetch more.
            let linked = card.series.as_deref().is_some_and(|dir| {
                gideon_core::SeriesIndex::load(&self.library_dir)
                    .get(dir)
                    .is_some()
            });
            if linked {
                for n in DOWNLOAD_NEXT {
                    rows.push((
                        format!("Download next {n} chapters"),
                        String::new(),
                        MenuAction::DownloadNext(n),
                    ));
                }
            }
        }
        rows
    }

    /// The file or folder an entry is on disk.
    pub(in crate::ui) fn desk_entry_path(&self, entry: &Entry) -> Option<PathBuf> {
        match entry {
            Entry::Series(card) => Some(match &card.series {
                Some(dir) => self.library_dir.join(dir),
                None => self.library_dir.join(&card.chapters.first()?.relative_path),
            }),
            Entry::Book(card) => card.books.first().map(|b| b.path.clone()),
        }
    }

    pub(in crate::ui) fn desk_show_in_finder(&mut self, entry: &Entry) -> Result<Flow> {
        if let Some(path) = self.desk_entry_path(entry) {
            reveal_in_finder(&path);
        }
        // The menu closed over a window that did not move.
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }

    /// A book gideon does not read (a PDF), in the Mac's own app for it.
    pub(in crate::ui) fn desk_open_file(&mut self, entry: &Entry) -> Result<Flow> {
        if let Some(path) = self.desk_entry_path(entry) {
            open_with_default_app(&path);
        }
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }

    /// Every chapter of the series, finished at its last page.
    pub(in crate::ui) fn desk_mark_series_read(&mut self, card: &SeriesCard) -> Result<Flow> {
        let path = progress_path(&self.library_dir);
        let mut store = ProgressStore::load(&path).unwrap_or_default();
        for chapter in &card.chapters {
            let total = CbzDocument::open(self.library_dir.join(&chapter.relative_path))
                .map(|d| d.page_count())
                .unwrap_or(1)
                .max(1);
            store.update(&chapter.relative_path, total - 1, total);
        }
        // Furthest page wins, so a sync that wrote meanwhile is kept.
        store.merge_save(&path)?;
        self.invalidate_progress_cache();
        self.refresh_library_in_place()?;
        self.desk_notice(format!("Marked {} as read", card.title()));
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }

    /// Queue the next `count` chapters of the series past the furthest one
    /// downloaded, on the background worker.
    pub(in crate::ui) fn desk_download_next(
        &mut self,
        card: &SeriesCard,
        count: usize,
    ) -> Result<Flow> {
        let index = gideon_core::SeriesIndex::load(&self.library_dir);
        let Some((dir, origin)) = card
            .series
            .as_deref()
            .and_then(|dir| index.get(dir).map(|o| (dir.to_string(), o.clone())))
        else {
            return Ok(Flow::Continue);
        };
        let source = SourceEntry {
            id: origin.source_id.clone(),
            name: origin.source_name.clone(),
        };
        let manga = MangaEntry {
            id: origin.manga_id.clone(),
            title: origin.manga_title.clone(),
            cover_url: origin.cover_url.clone(),
        };
        let chapters = match self.gateway.chapters(&source.id, &manga.id) {
            Ok(c) => c,
            Err(e) => {
                self.desk_notice(format!("Couldn't load chapters: {e:#}"));
                self.render_current(RefreshMode::Partial)?;
                return Ok(Flow::Continue);
            }
        };
        let library = self.library_dir.join(&dir);
        let on_disk = |id: &str| {
            origin
                .downloaded
                .get(id)
                .is_some_and(|file| library.join(file).exists())
        };
        let targets = next_to_download(&chapters, &on_disk, count);
        let queued = if targets.is_empty() {
            0
        } else {
            let all = targets.clone();
            self.queue_batch_download(&source, &manga, &all, 0, all.len())?
        };
        self.desk_notice(match queued {
            0 => format!("{} is up to date", card.title()),
            1 => format!("Downloading 1 chapter of {}", card.title()),
            n => format!("Downloading {n} chapters of {}", card.title()),
        });
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }

    /// Files dropped on the window have been copied in: show where they went.
    pub(in crate::ui) fn desk_imported(&mut self, manga: u32, books: u32) -> Result<Flow> {
        let plural = |n: u32, one: &str, many: &str| {
            if n == 1 {
                format!("1 {one}")
            } else {
                format!("{n} {many}")
            }
        };
        let notice = match (manga, books) {
            (0, 0) => "Nothing to add: gideon reads .cbz, .epub and .pdf".to_string(),
            (m, 0) => format!("Added {}", plural(m, "manga", "manga")),
            (0, b) => format!("Added {}", plural(b, "book", "books")),
            (m, b) => format!(
                "Added {} and {}",
                plural(m, "manga", "manga"),
                plural(b, "book", "books")
            ),
        };
        if manga > 0 || books > 0 {
            // Show what came: the shelf it is on, selected, in the inspector.
            #[cfg(any(test, feature = "desktop"))]
            let first = crate::import::take_last_import(&self.base_library);
            #[cfg(not(any(test, feature = "desktop")))]
            let first: Option<(bool, String)> = None;
            let to_manga = first.as_ref().map_or(manga > 0, |(m, _)| *m);
            self.desk_goto(if to_manga { Dest::Manga } else { Dest::Books })?;
            if let Some((_, key)) = first {
                if self.desk_entries().iter().any(|e| e.key() == key) {
                    self.desk_set_selected(Some(key));
                    self.desk_reveal_selection();
                    if let Some(desk) = self.desk.as_mut() {
                        desk.inspector = true;
                        desk.overlay_open = true;
                    }
                }
            }
        }
        self.desk_notice(notice);
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }

    /// A one-line note at the foot of the window until the next click or key.
    pub(in crate::ui) fn desk_notice(&mut self, text: String) {
        if let Some(desk) = self.desk.as_mut() {
            desk.notice = Some(text);
        }
    }

    pub(in crate::ui) fn draw_desk_notice(&self, frame: &mut RgbPage, g: &Geom) {
        let Some(note) = self.desk.as_ref().and_then(|d| d.notice.as_deref()) else {
            return;
        };
        let px = g.pxf(12.5);
        let w = (measure_text(px, note, false) + g.px(32.0)).min(g.content.w);
        let h = g.px(30.0);
        let r = Rect::new(
            g.content.x + g.content.w.saturating_sub(w) / 2,
            g.height.saturating_sub(h + g.px(20.0)),
            w,
            h,
        );
        fill_rect_rgb(frame, r.x, r.y, r.w, r.h, BLACK);
        centered_text(frame, r, px, note, false, WHITE);
    }
}
