//! The source lists with covers: MyAnimeList's Popular, a search's results
//! and a source's listing (Popular, Latest…) are drawn as the Library's
//! list is, a cover beside each title, instead of the Kobo's text rows.
//!
//! The rows are the desktop's own; the scrolling, the clicks and what a
//! click does are the Kobo list's (`scroll`: a row of the window maps onto
//! the row of the Kobo page under it). A cover is the series' own when it
//! is already in the library, else the source's cover image, fetched once
//! into a cache beside the library and thumbnailed through the shelf's
//! cover cache. Fetching never holds a frame up: the covers in view are
//! fetched off the UI thread, and the list repaints as they arrive.

use std::collections::HashSet;
use std::sync::mpsc;

use super::*;

/// A cover fetch the list started and has not heard back from.
pub(in crate::ui) struct CoverFetch {
    /// Cover URLs already asked for this run (fetched or failed: a failure
    /// is not retried until the next launch).
    tried: HashSet<String>,
    /// Fetches still out.
    pending: usize,
    tx: mpsc::Sender<()>,
    rx: mpsc::Receiver<()>,
}

impl Default for CoverFetch {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tried: HashSet::new(),
            pending: 0,
            tx,
            rx,
        }
    }
}

/// One row of a source list.
pub(in crate::ui) struct CoverRow {
    pub title: String,
    pub detail: String,
    pub source_id: Option<String>,
    pub manga: MangaEntry,
}

/// What a source list shows: its title (the toolbar's), its rows, and a
/// trailing action row (a search's "Search more sources").
pub(in crate::ui) struct CoverList {
    pub title: String,
    pub rows: Vec<CoverRow>,
    pub more: Option<&'static str>,
}

/// Where a cover image fetched for `url` is kept: one file per URL.
fn cache_name(url: &str) -> String {
    // FNV-1a 64: stable across runs and platforms.
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for b in url.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    format!("{h:016x}.jpg")
}

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// How tall a source list's row is: the Library list's.
    pub(in crate::ui) fn desk_cover_row_h(&self) -> u32 {
        self.desk_geom()
            .map_or(self.layout.row_h, |g| g.px(LIST_ROW_PT))
    }

    /// Whether the screen on top is a source list the desktop draws with
    /// covers.
    pub(in crate::ui) fn desk_cover_list_on_top(&self) -> bool {
        self.desk.is_some()
            && matches!(
                self.stack.last(),
                Some(
                    Screen::Popular { .. }
                        | Screen::SearchResults { .. }
                        | Screen::MangaList { .. }
                )
            )
    }

    /// The source list on top, as rows. `None` on any other screen, and
    /// always on a Kobo.
    pub(in crate::ui) fn desk_cover_list(&self) -> Option<CoverList> {
        if !self.desk_cover_list_on_top() {
            return None;
        }
        let index = gideon_core::SeriesIndex::load(&self.library_dir);
        let row = |source: Option<&SourceEntry>, manga: &MangaEntry| {
            let owned = source.is_some_and(|s| index.find_manga(&s.id, &manga.id).is_some());
            let from = source.map_or_else(|| "MyAnimeList".to_string(), |s| s.name.clone());
            CoverRow {
                title: manga.title.clone(),
                detail: if owned {
                    format!("{from} \u{B7} In your library")
                } else {
                    from
                },
                source_id: source.map(|s| s.id.clone()),
                manga: manga.clone(),
            }
        };
        Some(match self.stack.last()? {
            Screen::Popular { mangas, .. } => CoverList {
                title: "Popular manga".to_string(),
                rows: mangas.iter().map(|m| row(None, m)).collect(),
                more: None,
            },
            Screen::SearchResults { query, results, .. } => CoverList {
                title: if results.is_empty() {
                    format!("\u{201C}{query}\u{201D} \u{2014} none in your sources")
                } else {
                    format!("\u{201C}{query}\u{201D}")
                },
                rows: results.iter().map(|(s, m)| row(Some(s), m)).collect(),
                more: Some("Search more sources\u{2026}"),
            },
            Screen::MangaList {
                source,
                listing,
                mangas,
                ..
            } => CoverList {
                title: format!("{} \u{2014} {listing}", source.name),
                rows: mangas.iter().map(|m| row(Some(source), m)).collect(),
                more: None,
            },
            _ => return None,
        })
    }

    /// The file fetched covers are kept in, for `url`.
    pub(in crate::ui) fn desk_cover_cache_path(&self, url: &str) -> PathBuf {
        self.library_dir
            .join(".gideon")
            .join("covers")
            .join(cache_name(url))
    }

    /// The cover file a row shows, when there is one on disk: the series'
    /// own when it is in the library, else the one fetched for its URL.
    fn desk_cover_file(&self, index: &gideon_core::SeriesIndex, row: &CoverRow) -> Option<PathBuf> {
        if let Some(source) = &row.source_id {
            if let Some((dir, _)) = index.find_manga(source, &row.manga.id) {
                let own = self.library_dir.join(dir).join(".cover.jpg");
                if own.exists() {
                    return Some(own);
                }
            }
        }
        let cached = self.desk_cover_cache_path(row.manga.cover_url.as_deref()?);
        cached.exists().then_some(cached)
    }

    /// Ask for the covers of `rows` that are not on disk yet (each URL once
    /// a run). With a gateway that can work off the UI thread they come in
    /// the background; otherwise (the tests' gateways) right here.
    pub(in crate::ui) fn desk_request_covers(&mut self, wanted: Vec<String>) {
        let Some(desk) = self.desk.as_mut() else {
            return;
        };
        let wanted: Vec<String> = wanted
            .into_iter()
            .filter(|u| desk.covers.tried.insert(u.clone()))
            .collect();
        if wanted.is_empty() {
            return;
        }
        let jobs: Vec<(String, PathBuf)> = wanted
            .into_iter()
            .map(|u| {
                let dest = self.desk_cover_cache_path(&u);
                (u, dest)
            })
            .collect();
        if let Some(dir) = jobs.first().and_then(|(_, d)| d.parent()) {
            let _ = std::fs::create_dir_all(dir);
        }
        let fetch = |gateway: &dyn SourceGateway, url: &str, dest: &Path| {
            // Into a part file, then into place: a frame never reads half a
            // cover.
            let part = dest.with_extension("part");
            match gateway.download_cover(url, &part) {
                Ok(()) => {
                    let _ = std::fs::rename(&part, dest);
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&part);
                    eprintln!("gideon: couldn't fetch a cover: {e:#}");
                }
            }
        };
        match self.gateway.background_clone() {
            Some(gateway) => {
                let Some(desk) = self.desk.as_mut() else {
                    return;
                };
                desk.covers.pending += jobs.len();
                let tx = desk.covers.tx.clone();
                std::thread::spawn(move || {
                    for (url, dest) in jobs {
                        fetch(gateway.as_ref(), &url, &dest);
                        let _ = tx.send(());
                    }
                });
            }
            None => {
                for (url, dest) in jobs {
                    fetch(&self.gateway, &url, &dest);
                }
            }
        }
    }

    /// Whether covers are still being fetched for a source list.
    pub(in crate::ui) fn desk_covers_pending(&self) -> bool {
        self.desk.as_ref().is_some_and(|d| d.covers.pending > 0)
    }

    /// Take the covers that came in since the last look; the list on top
    /// repaints when any did.
    pub(in crate::ui) fn desk_covers_arrived(&mut self) -> Result<()> {
        let Some(desk) = self.desk.as_mut() else {
            return Ok(());
        };
        let mut came = 0;
        while desk.covers.rx.try_recv().is_ok() {
            came += 1;
        }
        desk.covers.pending = desk.covers.pending.saturating_sub(came);
        let shows_covers = self.desk_cover_list_on_top() || self.desk_library_active();
        if came > 0 && shows_covers && self.sheet.is_none() {
            self.render_current(RefreshMode::Partial)?;
        }
        Ok(())
    }

    /// The source list on top, scrolled, a cover beside each title.
    pub(in crate::ui) fn compose_desk_cover_list(
        &mut self,
        lg: scroll::ListGeom,
    ) -> Result<RgbPage> {
        let g = self.desk_geom().expect("desktop layout");
        let list = self.desk_cover_list().expect("a source list on top");
        set_screen_title(&list.title);
        let (width, height) = (self.layout.width, self.layout.height);
        let scroll = self.desk_list_scroll();
        let rh = lg.vrow_h.max(1);
        let first = (scroll / rh) as usize;
        let last = ((scroll + height) / rh) as usize;
        let n = list.rows.len() + usize::from(list.more.is_some());
        let shown = first..(last + 1).min(n);

        // The covers in view that are not on disk yet.
        let index = gideon_core::SeriesIndex::load(&self.library_dir);
        let wanted: Vec<String> = shown
            .clone()
            .filter_map(|i| list.rows.get(i))
            .filter(|r| self.desk_cover_file(&index, r).is_none())
            .filter_map(|r| r.manga.cover_url.clone())
            .collect();
        self.desk_request_covers(wanted);

        let t = self.desk_theme();
        let capacity = (height / rh) as usize + 2;
        let mut out = RgbPage::new_white(width.max(1), height.max(1));
        for i in shown {
            let mut page = RgbPage::new_white(width.max(1), rh);
            fill_rect_rgb(&mut page, 0, rh - 1, width, 1, ROW_RULE);
            let cover = Rect::new(g.px(10.0), g.px(9.0), g.px(44.0), g.px(62.0));
            let text_x = cover.right() + g.px(14.0);
            let room = width.saturating_sub(text_x + g.px(40.0));
            match list.rows.get(i) {
                Some(row) => {
                    let image = self
                        .desk_cover_file(&index, row)
                        .map(|p| self.cover_file_thumb(p, (cover.w, cover.h), capacity));
                    match image {
                        Some(image) if image.width() > 4 && !is_flat(&image) => {
                            fill_rect_rgb(
                                &mut page,
                                cover.x,
                                cover.y,
                                cover.w,
                                cover.h,
                                COVER_BLANK,
                            );
                            blit_fill(&mut page, &image, cover, self.desk_dark());
                        }
                        _ => draw_cover_placeholder(&mut page, cover, &row.title),
                    }
                    text(
                        &mut page,
                        text_x,
                        g.px(20.0),
                        g.pxf(15.0),
                        &row.title,
                        room,
                        true,
                        BLACK,
                    );
                    text(
                        &mut page,
                        text_x,
                        g.px(44.0),
                        g.pxf(12.5),
                        &row.detail,
                        room,
                        false,
                        MUTED,
                    );
                    let chevron = "\u{203A}";
                    let cw = measure_text(g.pxf(17.0), chevron, false);
                    text(
                        &mut page,
                        width.saturating_sub(cw + g.px(18.0)),
                        rh.saturating_sub(g.px(24.0)) / 2,
                        g.pxf(17.0),
                        chevron,
                        cw + 1,
                        false,
                        MUTED,
                    );
                }
                // The trailing action: a row of its own, in the accent.
                None => {
                    if let Some(label) = list.more {
                        text(
                            &mut page,
                            text_x,
                            rh.saturating_sub(g.px(20.0)) / 2,
                            g.pxf(15.0),
                            label,
                            room,
                            true,
                            t.accent,
                        );
                    }
                }
            }
            blit_clipped(&mut out, &page, 0, i as i64 * rh as i64 - scroll as i64);
        }
        self.overlay_sheet(&mut out);
        Ok(out)
    }
}
