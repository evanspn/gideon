//! The reader's MyAnimeList list in the Library.
//!
//! Every series on the MAL list (reading, on hold, plan to read,
//! completed) is in the Library of every signed-in device. Those on the
//! device show as themselves; the rest are listed after them, marked "not
//! downloaded", with MAL's progress ("Ch 12 of 40"). They come from the
//! cached list (`gideon_sync::mal_shelf`), so they are there offline, and a
//! sync that brings a new list refreshes them. A series leaving MAL loses
//! its row; nothing on the device is ever deleted for it.
//!
//! Opening one never downloads by itself. On the desktop, opening it
//! searches the installed sources at once ([`UiApp::mal_search`]): MAL's
//! title, then its English title and synonyms if that finds nothing, with
//! the source a device got it from before first and marked. Choosing a
//! result downloads MAL's chapter from it, reads it, and ties the series to
//! the MAL entry. On the Kobo it offers:
//!
//! - **Download chapter N** from the source some device got the series
//!   from (MAL's next chapter; a completed series' last one), then reads
//!   it. The download is tied to the MAL entry, and the series is brought
//!   level with MAL as any arriving series is (`sync::apply_cached_mal`).
//! - **All chapters** from that source.
//! - **Find a source…** — the global search, with the MAL title — when no
//!   source is known or the match it rests on is flagged (low confidence).
//!
//! Refresh: the sheet opens and swaps with Partial (it slides over a list
//! that does not move); closing it, a new screen, and a Library rebuilt by
//! a new list are Full. See docs/REFRESH.md.

use super::*;

/// The sheet's title: the series and where MAL has it.
pub(super) fn mal_sheet_title(entry: &MalItem) -> String {
    format!(
        "{} · MAL {} · {}",
        entry.title,
        entry.status_label(),
        entry.progress_label()
    )
}

/// The sheet's rows. Drawing and tap routing both read this list.
pub(super) fn mal_sheet_rows(entry: &MalItem) -> Vec<(String, String, bool)> {
    let mut rows = Vec::new();
    match (&entry.origin, entry.needs_pick()) {
        (Some(origin), false) => {
            rows.push((
                format!("Download chapter {}", entry.start_chapter()),
                origin.source_name.clone(),
                false,
            ));
            rows.push(("All chapters".into(), "›".into(), false));
            rows.push(("Choose another source…".into(), "›".into(), false));
        }
        _ => rows.push(("Find a source…".into(), "search".into(), false)),
    }
    rows.push(("Cancel".into(), String::new(), true));
    rows
}

/// What a sheet row does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MalAction {
    /// Search the installed sources for it (the desktop's "open").
    Search,
    Download,
    AllChapters,
    FindSource,
    Cancel,
}

/// The action of row `index` of [`mal_sheet_rows`].
pub(super) fn mal_action(entry: &MalItem, index: usize) -> MalAction {
    match (entry.needs_pick(), index) {
        (false, 0) => MalAction::Download,
        (false, 1) => MalAction::AllChapters,
        (false, 2) | (true, 0) => MalAction::FindSource,
        _ => MalAction::Cancel,
    }
}

/// What a MAL entry's source search is for: the results screen opens the
/// entry at MAL's chapter instead of the usual chapter list.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct MalSearch {
    pub entry: MalItem,
    /// The first result is the source a device got the series from before.
    pub pinned: bool,
}

impl MalSearch {
    /// The results screen's title: what was searched and where it opens.
    pub(super) fn title(&self, query: &str) -> String {
        format!(
            "\"{query}\" \u{00B7} opens at chapter {}",
            self.entry.start_chapter()
        )
    }

    /// The marker on the pinned result.
    pub(super) fn pin_label(&self) -> &'static str {
        if self.entry.flagged {
            "check the match"
        } else {
            "used before"
        }
    }
}

/// A MAL entry's search results with its known source first: the search's
/// own hit from that source moves to the top (keeping the source's current
/// title), or the remembered one is added there when the search missed it.
/// `true` when a result was pinned.
pub(super) fn mal_search_results(
    entry: &MalItem,
    mut found: Vec<(SourceEntry, MangaEntry)>,
) -> (Vec<(SourceEntry, MangaEntry)>, bool) {
    let Some((source, manga)) = mal_origin_parts(entry) else {
        return (found, false);
    };
    let pinned = match found
        .iter()
        .position(|(s, m)| s.id == source.id && m.id == manga.id)
    {
        Some(i) => found.remove(i),
        None => (source, manga),
    };
    found.insert(0, pinned);
    (found, true)
}

/// The chapter a download for `entry` starts at: MAL's chapter number when
/// the source has it, else the first one past it, else the source's last.
pub(super) fn mal_start_chapter(chapters: &[ChapterEntry], target: u32) -> Option<ChapterEntry> {
    let target = target as f32;
    let numbered = chapters.iter().filter_map(|c| c.num.map(|n| (n, c)));
    if let Some((_, c)) = numbered.clone().find(|(n, _)| (*n - target).abs() < 1e-3) {
        return Some(c.clone());
    }
    if let Some((_, c)) = numbered
        .clone()
        .filter(|(n, _)| *n > target)
        .min_by(|a, b| a.0.total_cmp(&b.0))
    {
        return Some(c.clone());
    }
    numbered
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, c)| c.clone())
}

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// The MyAnimeList entries not on this device, for the Library.
    pub(super) fn scan_mal_shelf(&self) -> Vec<MalItem> {
        // The desktop's rows also show MAL's progress for the series that
        // are here; read it with the same list, once per scan.
        if self.desk.is_some() {
            *self.mal_local.borrow_mut() = crate::sync::mal_local_progress(&self.library_dir);
        }
        crate::sync::mal_shelf(&self.library_dir)
    }

    /// "MAL · Reading · Ch 8 of 30" for a series on this device that MAL
    /// lists (desktop rows); `None` otherwise.
    pub(super) fn mal_local_label(&self, series_dir: Option<&str>) -> Option<String> {
        let map = self.mal_local.borrow();
        let e = map.get(series_dir?)?;
        Some(format!(
            "MAL \u{00B7} {} \u{00B7} {}",
            e.status_label(),
            e.progress_label()
        ))
    }

    /// Open a MAL entry's sheet over the Library. Partial: the list behind
    /// it does not move.
    pub(super) fn open_mal_sheet(&mut self, entry: MalItem) -> Result<Flow> {
        if self.desk.is_some() {
            return self.desk_open_mal(&entry);
        }
        self.sheet = Some(Sheet::MalEntry {
            entry: Box::new(entry),
        });
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }

    pub(super) fn tap_mal_sheet(&mut self, index: usize, entry: MalItem) -> Result<Flow> {
        self.sheet = None;
        self.run_mal_action(mal_action(&entry, index), &entry)
    }

    /// Carry out a sheet (or desktop menu) action for `entry`.
    pub(super) fn run_mal_action(&mut self, action: MalAction, entry: &MalItem) -> Result<Flow> {
        match action {
            MalAction::Download => self.mal_download_and_read(entry),
            MalAction::AllChapters => {
                let Some((source, manga)) = mal_origin_parts(entry) else {
                    return self.mal_find_source(entry);
                };
                self.mal_link = Some(entry.mal_id);
                self.ensure_online()?;
                if let Err(e) = self.try_open_chapter_list(&source, &manga) {
                    self.mal_link = None;
                    return self.show_error(&e).map(|_| Flow::Continue);
                }
                Ok(Flow::Continue)
            }
            MalAction::FindSource => self.mal_find_source(entry),
            MalAction::Search => self.mal_search(entry),
            MalAction::Cancel => {
                // Closing reveals what the sheet covered: Full, as every
                // sheet dismissal.
                self.render_current(RefreshMode::Full)?;
                Ok(Flow::Continue)
            }
        }
    }

    /// The global search for the MAL title: its results are the picker. The
    /// series the reader then downloads is tied to this MAL entry.
    fn mal_find_source(&mut self, entry: &MalItem) -> Result<Flow> {
        self.mal_link = Some(entry.mal_id);
        if let Err(e) = self.run_global_search(&entry.title) {
            self.mal_link = None;
            self.show_error(&e)?;
        }
        Ok(Flow::Continue)
    }

    /// Download MAL's chapter from the entry's source and read it, carrying
    /// on chapter by chapter as any source read does.
    fn mal_download_and_read(&mut self, entry: &MalItem) -> Result<Flow> {
        let Some((source, manga)) = mal_origin_parts(entry) else {
            return self.mal_find_source(entry);
        };
        self.mal_read_from(entry, source, manga)
    }

    /// Download MAL's chapter of `entry` from `source`'s `manga`, read it,
    /// and tie the series to the entry. Back from the reader lands on the
    /// Library, where it is now a series on this device.
    fn mal_read_from(
        &mut self,
        entry: &MalItem,
        source: SourceEntry,
        manga: MangaEntry,
    ) -> Result<Flow> {
        self.ensure_online()?;
        self.show_status(&[&format!("Loading chapters of {}…", manga.title)])?;
        let chapters = match self.gateway.chapters(&source.id, &manga.id) {
            Ok(c) if !c.is_empty() => c,
            Ok(_) => {
                self.show_error(&anyhow::anyhow!(
                    "{} returned no chapters for {}",
                    source.name,
                    manga.title
                ))?;
                return Ok(Flow::Continue);
            }
            Err(e) => {
                self.show_error(&e)?;
                return Ok(Flow::Continue);
            }
        };
        let Some(chapter) = mal_start_chapter(&chapters, entry.start_chapter()) else {
            // No numbered chapters to aim at: let the reader pick.
            self.mal_link = Some(entry.mal_id);
            self.push(Screen::ChapterList {
                source,
                manga,
                chapters,
                page: 0,
                sort: ChapterSort::default(),
            })?;
            return Ok(Flow::Continue);
        };
        self.mal_link = Some(entry.mal_id);
        let flow = self.download_and_read(&source, &manga, &chapter, &chapters);
        self.mal_link = None;
        // Back to a Library that now has the series on the device (from a
        // search, the results go too: the pick is made).
        if self.stack.len() > 1 && matches!(self.stack[0], Screen::Library { .. }) {
            self.stack.truncate(1);
        }
        self.refresh_library_in_place()?;
        self.render_current(RefreshMode::Full)?;
        flow
    }

    /// Search the installed sources for a MAL entry: its title first, then
    /// (nothing found) its English title and synonyms, one at a time. The
    /// source a device got it from before leads the results, marked; it is
    /// listed even when the search finds nothing (offline, a renamed
    /// series). Choosing a result reads MAL's chapter from it
    /// ([`Self::tap_mal_result`]). Nothing downloads here.
    pub(super) fn mal_search(&mut self, entry: &MalItem) -> Result<Flow> {
        self.mal_link = Some(entry.mal_id);
        if let Err(e) = self.ensure_online() {
            self.mal_link = None;
            self.show_error(&e)?;
            return Ok(Flow::Continue);
        }
        let titles = entry.search_titles();
        let sources = match self.gateway.installed_sources() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("gideon: couldn't list sources: {e:#}");
                Vec::new()
            }
        };
        let mut found = Vec::new();
        let mut used = titles.first().cloned().unwrap_or_default();
        let mut tried: Vec<String> = sources.iter().map(|s| s.id.clone()).collect();
        tried.dedup();
        'titles: for title in &titles {
            for (i, source) in sources.iter().enumerate() {
                self.show_status(&[
                    &format!("Searching for \"{title}\"\u{2026}"),
                    &format!("{}/{}: {}\u{2026}", i + 1, sources.len(), source.name),
                ])?;
                match self.gateway.search_manga(&source.id, title) {
                    Ok(mangas) => found.extend(mangas.into_iter().map(|m| (source.clone(), m))),
                    Err(e) => eprintln!("gideon: search on {} failed: {e:#}", source.name),
                }
            }
            if !found.is_empty() {
                used = title.clone();
                break 'titles;
            }
        }
        let (results, pinned) = mal_search_results(entry, found);
        self.push(Screen::SearchResults {
            query: used,
            results,
            tried,
            page: 0,
            mal: Some(Box::new(MalSearch {
                entry: entry.clone(),
                pinned,
            })),
        })?;
        Ok(Flow::Continue)
    }

    /// A result picked from a MAL entry's search: read MAL's chapter from it.
    pub(super) fn tap_mal_result(
        &mut self,
        entry: &MalItem,
        source: SourceEntry,
        manga: MangaEntry,
    ) -> Result<Flow> {
        self.mal_read_from(entry, source, manga)
    }

    /// A chapter just downloaded while a MAL entry was being opened: pin the
    /// series to that entry (the reader chose it) and level it with MAL.
    pub(super) fn link_download_to_mal(&mut self, cbz_path: &Path) {
        let Some(mal_id) = self.mal_link else {
            return;
        };
        let Some(dir) = cbz_path.parent().and_then(|p| p.file_name()) else {
            return;
        };
        let dir = dir.to_string_lossy().to_string();
        {
            let _g = self.index_guard.lock().unwrap_or_else(|e| e.into_inner());
            let mut index = gideon_core::SeriesIndex::load(&self.library_dir);
            if index.get(&dir).and_then(|r| r.mal_override).is_none() {
                index.set_mal_override(&dir, Some(mal_id));
                if let Err(e) = index.save(&self.library_dir) {
                    eprintln!("gideon: couldn't save the series index: {e}");
                }
            }
        }
        crate::sync::apply_cached_mal(&self.library_dir, &dir);
        self.invalidate_progress_cache();
    }

    /// A new MyAnimeList list arrived (a sync finished): rebuild the
    /// Library's MAL entries if it is on screen. Full when what is shown
    /// changed — rows move, so it is a screen change — and no repaint at all
    /// when it did not. A sheet or a deeper screen waits for the next
    /// rebuild (going back to the Library always rescans).
    pub(super) fn refresh_mal_if_new(&mut self) -> Result<()> {
        let generation = crate::sync::mal_list_generation();
        if generation == self.mal_list_seen {
            return Ok(());
        }
        self.mal_list_seen = generation;
        if self.stack.len() != 1 || self.sheet.is_some() {
            return Ok(());
        }
        let Some(Screen::Library { mal, .. }) = self.stack.last() else {
            return Ok(());
        };
        let fresh = self.scan_mal_shelf();
        if *mal == fresh {
            return Ok(());
        }
        self.refresh_library_in_place()?;
        self.render_current(RefreshMode::Full)
    }

    /// A MAL entry's cover at `cell`: the cached MyAnimeList picture,
    /// lightened and framed in a dashed line, or — none cached — a white
    /// card with the title, the same dashed frame and "not downloaded". The
    /// frame is the mark either way, so it holds on a mono panel.
    pub(super) fn mal_cover(
        &self,
        entry: &MalItem,
        cell: (u32, u32),
        capacity: usize,
    ) -> image::DynamicImage {
        let (w, h) = (cell.0.max(8), cell.1.max(8));
        let cached =
            crate::sync::mal_cover_path(&self.library_dir, entry.mal_id).filter(|p| p.exists());
        let key_path = cached
            .clone()
            .unwrap_or_else(|| PathBuf::from(format!("mal-placeholder:{}", entry.mal_id)));
        let mtime = cached
            .as_ref()
            .and_then(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
            .unwrap_or(std::time::UNIX_EPOCH);
        let key = (key_path, mtime, (w, h));
        {
            let mut cache = self.cover_cache.borrow_mut();
            cache.tick += 1;
            let tick = cache.tick;
            if let Some((stamp, image)) = cache.entries.get_mut(&key) {
                *stamp = tick;
                return image.clone();
            }
        }
        let picture = cached.and_then(|p| {
            image::ImageReader::open(p)
                .ok()?
                .with_guessed_format()
                .ok()?
                .decode()
                .ok()
        });
        let mut rgb = match picture {
            Some(img) => {
                let mut rgb = img
                    .resize_to_fill(w, h, image::imageops::FilterType::Triangle)
                    .to_rgb8();
                // Lighten toward the paper: there, but not here.
                for p in rgb.pixels_mut() {
                    for c in p.0.iter_mut() {
                        *c = 0xFF - ((0xFF - *c as u32) * 55 / 100) as u8;
                    }
                }
                rgb
            }
            None => {
                let mut page = GrayPage::new_white(w, h);
                let px = (w as f32 / 7.0).clamp(10.0, 28.0);
                let pad = (w / 10).max(3);
                let mut y = pad;
                for line in wrap_words(&entry.title, px, w.saturating_sub(pad * 2), 4) {
                    draw_text(&mut page, pad, y, px, &line, w - pad * 2, true);
                    y += (px * 1.25) as u32;
                }
                // Too narrow to say it whole (a list thumbnail): the dashed
                // frame and the row's own chip say it instead.
                let small = (px * 0.8).max(9.0);
                if measure_text(small, "not downloaded", false) <= w - pad * 2 {
                    draw_text(
                        &mut page,
                        pad,
                        h.saturating_sub(pad + (small * 1.3) as u32),
                        small,
                        "not downloaded",
                        w - pad * 2,
                        false,
                    );
                }
                image::RgbImage::from_fn(w, h, |x, y| {
                    let v = page.pixels[(y * w + x) as usize];
                    image::Rgb([v, v, v])
                })
            }
        };
        dashed_frame(&mut rgb, (w / 60).max(1));
        let image = image::DynamicImage::ImageRgb8(rgb);
        let mut cache = self.cover_cache.borrow_mut();
        while cache.entries.len() >= 2 * capacity.max(1) {
            let Some(oldest) = cache
                .entries
                .iter()
                .min_by_key(|(_, (stamp, _))| *stamp)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            cache.entries.remove(&oldest);
        }
        let tick = cache.tick;
        cache.entries.insert(key, (tick, image.clone()));
        image
    }

    /// The text of a MAL entry's library row: the same row as a series,
    /// with MAL's status, "not downloaded", and MAL's chapter count.
    pub(super) fn mal_row_text(&self, entry: &MalItem) -> SeriesRowText {
        SeriesRowText {
            title: entry.title.clone(),
            score: None,
            status: Some(format!("MAL · {}", entry.status_label())),
            genres: "not downloaded".to_string(),
            downloads: match &entry.origin {
                Some(o) if !entry.needs_pick() => format!("from {}", o.source_name),
                _ => "pick a source".to_string(),
            },
            when: "on MyAnimeList".to_string(),
            read: entry.progress_label(),
            pct: entry.pct(),
            next: entry.next_label(),
            finished: false,
            remote: true,
            mal: None,
        }
    }

    /// One MAL row of the Kobo list, at `y`.
    pub(super) fn draw_mal_list_row(
        &self,
        canvas: &mut RgbPage,
        entry: &MalItem,
        y: u32,
        row_h: u32,
        per_page: usize,
        theme: &widgets::Theme,
    ) {
        let l = &self.layout;
        let inset = l.pad;
        let cover_h = row_h.saturating_sub(inset * 2);
        let cover_w = cover_h * 2 / 3;
        let thumb = self.mal_cover(entry, (cover_w, cover_h), per_page);
        blit_thumb(
            canvas,
            &thumb,
            (inset, y + inset, cover_w, cover_h),
            self.desk_dark(),
        );
        let text = self.mal_row_text(entry);
        let text_x = inset + cover_w + inset;
        widgets::draw_library_row(
            canvas,
            text_x,
            y,
            l.width.saturating_sub(text_x),
            row_h,
            &text.row(),
            l.text_px,
            theme,
        );
    }
}

/// The source and manga a MAL entry downloads from, when known.
fn mal_origin_parts(entry: &MalItem) -> Option<(SourceEntry, MangaEntry)> {
    let o = entry.origin.as_ref()?;
    Some((
        SourceEntry {
            id: o.source_id.clone(),
            name: o.source_name.clone(),
        },
        MangaEntry {
            id: o.manga_id.clone(),
            title: if o.manga_title.is_empty() {
                entry.title.clone()
            } else {
                o.manga_title.clone()
            },
            cover_url: o.cover_url.clone(),
        },
    ))
}

/// Up to `max_lines` lines of `text` that fit `width` at `px`.
fn wrap_words(text: &str, px: f32, width: u32, max_lines: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let candidate = if line.is_empty() {
            word.to_string()
        } else {
            format!("{line} {word}")
        };
        if measure_text(px, &candidate, true) <= width || line.is_empty() {
            line = candidate;
        } else {
            lines.push(std::mem::take(&mut line));
            line = word.to_string();
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines.truncate(max_lines);
    lines
}

/// A dashed black frame `t` pixels thick around the image.
fn dashed_frame(img: &mut image::RgbImage, t: u32) {
    let (w, h) = img.dimensions();
    let dash = (t * 4).max(4);
    let on = |i: u32| (i / dash).is_multiple_of(2);
    for x in 0..w {
        for k in 0..t.min(h) {
            if on(x) {
                img.put_pixel(x, k, image::Rgb([0, 0, 0]));
                img.put_pixel(x, h - 1 - k, image::Rgb([0, 0, 0]));
            }
        }
    }
    for y in 0..h {
        for k in 0..t.min(w) {
            if on(y) {
                img.put_pixel(k, y, image::Rgb([0, 0, 0]));
                img.put_pixel(w - 1 - k, y, image::Rgb([0, 0, 0]));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gideon_sync::mal_shelf::SeriesOrigin;

    fn chapter(n: f32) -> ChapterEntry {
        ChapterEntry {
            id: format!("c{n}"),
            num: Some(n),
            title: None,
            lang: None,
        }
    }

    fn entry(origin: bool, flagged: bool) -> MalItem {
        MalItem {
            mal_id: 1,
            title: "T".into(),
            status: "reading".into(),
            chapters_read: 12,
            num_chapters: Some(40),
            cover_url: None,
            origin: origin.then(|| SeriesOrigin {
                series: "T".into(),
                mal_id: Some(1),
                source_id: "s".into(),
                source_name: "S".into(),
                manga_id: "m".into(),
                manga_title: "T".into(),
                cover_url: None,
            }),
            flagged,
            alt_titles: Vec::new(),
        }
    }

    fn hit(source: &str, manga: &str) -> (SourceEntry, MangaEntry) {
        (
            SourceEntry {
                id: source.into(),
                name: source.to_uppercase(),
            },
            MangaEntry {
                id: manga.into(),
                title: format!("{manga} title"),
                cover_url: None,
            },
        )
    }

    #[test]
    fn the_known_source_leads_the_search_marked() {
        // The search found it on the known source, third: it moves to the
        // top, keeping the title the source gives it now.
        let found = vec![hit("a", "x"), hit("b", "y"), hit("s", "m")];
        let (results, pinned) = mal_search_results(&entry(true, false), found);
        assert!(pinned);
        let ids: Vec<_> = results
            .iter()
            .map(|(s, m)| (s.id.as_str(), m.id.as_str()))
            .collect();
        assert_eq!(ids, [("s", "m"), ("a", "x"), ("b", "y")]);
        assert_eq!(results[0].1.title, "m title");
        // The search missed it (offline, renamed): it is listed anyway.
        let (results, pinned) = mal_search_results(&entry(true, false), vec![hit("a", "x")]);
        assert!(pinned);
        assert_eq!(results[0].0.name, "S");
        assert_eq!(results.len(), 2);
        // No source known: the results as found, nothing marked.
        let (results, pinned) = mal_search_results(&entry(false, false), vec![hit("a", "x")]);
        assert!(!pinned);
        assert_eq!(results.len(), 1);
        // The marker says what the pin rests on.
        let search = |flagged| MalSearch {
            entry: entry(true, flagged),
            pinned: true,
        };
        assert_eq!(search(false).pin_label(), "used before");
        assert_eq!(search(true).pin_label(), "check the match");
        assert_eq!(
            search(false).title("T"),
            "\"T\" \u{00B7} opens at chapter 13"
        );
    }

    #[test]
    fn the_start_chapter_is_mals_next_or_the_nearest_after_it() {
        let list = [chapter(14.0), chapter(13.0), chapter(12.5), chapter(1.0)];
        assert_eq!(mal_start_chapter(&list, 13).unwrap().id, "c13");
        // No 13: the next one up.
        let gap = [chapter(14.0), chapter(12.0)];
        assert_eq!(mal_start_chapter(&gap, 13).unwrap().id, "c14");
        // Past the end (MAL ahead of the source): the newest there is.
        assert_eq!(mal_start_chapter(&gap, 99).unwrap().id, "c14");
        // Nothing numbered: the reader picks.
        let unnumbered = [ChapterEntry {
            num: None,
            ..chapter(0.0)
        }];
        assert!(mal_start_chapter(&unnumbered, 3).is_none());
    }

    #[test]
    fn a_matched_entry_offers_the_download_and_others_the_picker() {
        let matched = entry(true, false);
        let labels: Vec<_> = mal_sheet_rows(&matched).into_iter().map(|r| r.0).collect();
        assert_eq!(
            labels,
            [
                "Download chapter 13",
                "All chapters",
                "Choose another source\u{2026}",
                "Cancel"
            ]
        );
        assert_eq!(mal_action(&matched, 0), MalAction::Download);
        assert_eq!(mal_action(&matched, 1), MalAction::AllChapters);
        assert_eq!(mal_action(&matched, 2), MalAction::FindSource);
        assert_eq!(mal_action(&matched, 3), MalAction::Cancel);
        for unsure in [entry(false, false), entry(true, true)] {
            let labels: Vec<_> = mal_sheet_rows(&unsure).into_iter().map(|r| r.0).collect();
            assert_eq!(labels, ["Find a source\u{2026}", "Cancel"]);
            assert_eq!(mal_action(&unsure, 0), MalAction::FindSource);
            assert_eq!(mal_action(&unsure, 1), MalAction::Cancel);
        }
    }
}
