//! Series the account has read that are not on this Mac.
//!
//! Reading progress follows the account, but it is keyed by file
//! ("Berserk/Chapter 337.cbz") and the files stay on the device that
//! downloaded them. Here such a series is an ordinary card on the shelf, and
//! opening it turns its last file back into a chapter of an online source:
//!
//! 1. **Which chapter**: the furthest one logged; the one after it when that
//!    was finished.
//! 2. **Which source**: the origin the account holds for the folder
//!    (`gideon_sync::links`), installed here if it isn't. Without one, or
//!    when that source no longer has the chapter, the installed sources are
//!    searched for exactly the same title.
//! 3. **Which online chapter**: the one a download would have given that
//!    file name ([`chapter_for_file`]).
//! 4. The chapter is downloaded under the *same folder name*, so its
//!    progress key is the one every other device already uses.
//!
//! Desktop only: on a Kobo the shelf is what is on the device.

use std::collections::HashMap;

use gideon_core::natsort::natural_cmp;
use gideon_sync::links::{load_cloud, SeriesLink};
use gideon_sync::mal::{clean_series, title_key};

use super::*;

/// The chapter number of a downloaded file ("Chapter 116.5.cbz" → 116.5).
/// `None` for a source that doesn't number its chapters.
fn file_number(file: &str) -> Option<f32> {
    file_stem(file).strip_prefix("Chapter ")?.parse().ok()
}

fn file_stem(file: &str) -> &str {
    file.strip_suffix(".cbz")
        .or_else(|| file.strip_suffix(".CBZ"))
        .unwrap_or(file)
}

fn file_of(key: &str) -> &str {
    key.rsplit('/').next().unwrap_or(key)
}

/// The online chapter a downloaded file is: the inverse of how
/// `manga::download_chapter` names one (its number, else its title, else its
/// id).
pub(in crate::ui) fn chapter_for_file<'a>(
    chapters: &'a [ChapterEntry],
    file: &str,
) -> Option<&'a ChapterEntry> {
    let stem = file_stem(file);
    if let Some(n) = file_number(file) {
        return chapters.iter().find(|c| c.num == Some(n));
    }
    chapters.iter().find(|c| {
        c.num.is_none()
            && gideon_core::sanitize_filename(c.title.as_deref().unwrap_or(&c.id)) == stem
    })
}

/// Chapters of one folder in reading order. Files without numbers carry
/// nothing to order by except when they were read.
fn in_reading_order(keys: &mut [String], store: &ProgressStore) {
    if keys.iter().all(|k| file_number(file_of(k)).is_some()) {
        keys.sort_by(|a, b| natural_cmp(a, b));
    } else {
        keys.sort_by_key(|k| store.get(k).map_or(0, |p| p.last_read_at));
    }
}

/// Every folder with logged chapters, each in reading order.
fn logged_series(store: &ProgressStore) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut out = std::collections::BTreeMap::<String, Vec<String>>::new();
    for (key, _) in store.entries() {
        if let Some((dir, file)) = key.split_once('/') {
            if !dir.is_empty() && !file.contains('/') {
                out.entry(dir.to_string())
                    .or_default()
                    .push(key.to_string());
            }
        }
    }
    for keys in out.values_mut() {
        in_reading_order(keys, store);
    }
    out
}

/// Whether `a` is further into a series than `b`, the two possibly in
/// differently named folders.
fn further(a: &str, b: &str, store: &ProgressStore) -> bool {
    match (file_number(file_of(a)), file_number(file_of(b))) {
        (Some(a), Some(b)) => a > b,
        _ => {
            let at = |k: &str| store.get(k).map_or(0, |p| p.last_read_at);
            at(a) > at(b)
        }
    }
}

/// What two folders of one series have in common. A title with nothing
/// [`title_key`] can compare (all kanji) is only ever itself.
fn same_series(dir: &str) -> String {
    match title_key(dir) {
        key if key.is_empty() => dir.to_string(),
        key => key,
    }
}

/// A series found online for a folder.
struct Found {
    source: SourceEntry,
    manga: MangaEntry,
    chapters: Vec<ChapterEntry>,
    /// Standing in for the folder's own source, which didn't answer.
    stand_in: bool,
}

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// Whether nothing of this card is on this Mac.
    pub(in crate::ui) fn is_cloud_card(&self, card: &SeriesCard) -> bool {
        self.desk.is_some() && !card.chapters[0].path.exists()
    }

    /// Cards for the series read on this account that `on_disk` doesn't
    /// have. Empty on a Kobo and when signed out.
    pub(in crate::ui) fn cloud_cards(
        &self,
        on_disk: &[SeriesCard],
        store: &ProgressStore,
    ) -> Vec<SeriesCard> {
        if self.desk.is_none() || !self.account().is_some_and(|a| a.is_signed_in()) {
            return Vec::new();
        }
        let logged = logged_series(store);
        // One series can sit in two folders ("Vagabond" and "_______Vagabond",
        // from two sources): show the one read furthest, and neither beside
        // a downloaded copy that is as far.
        let mut furthest: HashMap<String, &str> = HashMap::new();
        let mut on_shelf: HashSet<&str> = HashSet::new();
        for card in on_disk {
            let Some(dir) = card.series.as_deref() else {
                continue;
            };
            on_shelf.insert(dir);
            if let Some(last) = logged.get(dir).and_then(|keys| keys.last()) {
                let best = furthest.entry(same_series(dir)).or_insert(last);
                if further(last, best, store) {
                    *best = last;
                }
            }
        }
        let mut cloud: Vec<(&String, &Vec<String>)> = logged
            .iter()
            .filter(|(dir, _)| !on_shelf.contains(dir.as_str()))
            .collect();
        for (dir, keys) in &cloud {
            let Some(last) = keys.last() else { continue };
            let best = furthest.entry(same_series(dir)).or_insert(last);
            if further(last, best, store) {
                *best = last;
            }
        }
        cloud.retain(|(dir, keys)| {
            keys.last().map(String::as_str) == furthest.get(&same_series(dir)).copied()
        });
        cloud
            .into_iter()
            .map(|(dir, keys)| SeriesCard {
                series: Some(dir.clone()),
                chapters: keys
                    .iter()
                    .map(|key| LibraryEntry {
                        path: self.library_dir.join(key),
                        relative_path: key.clone(),
                    })
                    .collect(),
            })
            .collect()
    }

    /// The chapter to carry on from when it is one this Mac doesn't have:
    /// the furthest the account got, if that is past where this Mac would
    /// resume and was read since. `None` means the files here are enough.
    pub(in crate::ui) fn carry_on_key(
        &self,
        card: &SeriesCard,
        store: &ProgressStore,
    ) -> Option<String> {
        self.desk.as_ref()?;
        let dir = card.series.as_deref()?;
        let here = card.resume_chapter(store);
        let at = |key: &str| store.get(key).map_or(0, |p| p.last_read_at);
        let mut logged: Vec<String> = store
            .entries()
            .map(|(k, _)| k.to_string())
            .filter(|k| k.split_once('/').is_some_and(|(d, _)| d == dir))
            .collect();
        in_reading_order(&mut logged, store);
        let ahead = logged.pop().filter(|last| {
            further(last, &here.relative_path, store)
                && at(last) > at(&here.relative_path)
                && !self.library_dir.join(last).exists()
        });
        if self.is_cloud_card(card) {
            return Some(ahead.unwrap_or_else(|| here.relative_path.clone()));
        }
        ahead
    }

    /// The account's origin for a folder: this Mac's own record, else
    /// another device's. A stand-in is the last resort.
    pub(in crate::ui) fn series_link(&self, dir: &str) -> Option<SeriesLink> {
        let index = gideon_core::SeriesIndex::load(&self.library_dir);
        let recorded = index
            .get(dir)
            // Blank for a series only looked up on MyAnimeList.
            .filter(|s| !s.source_id.is_empty() && !s.manga_id.is_empty());
        let here = recorded.map(|s| SeriesLink {
            series_key: dir.to_string(),
            source_id: s.source_id.clone(),
            source_name: s.source_name.clone(),
            manga_id: s.manga_id.clone(),
            manga_title: s.manga_title.clone(),
            cover_url: s.cover_url.clone(),
        });
        if here.is_some() && !recorded.is_some_and(|s| s.stand_in) {
            return here;
        }
        load_cloud(&crate::sync::gideon_dir(&self.library_dir))
            .into_iter()
            .find(|l| l.series_key == dir)
            .or(here)
    }

    /// Find `dir` online, on a source that has the chapter `file` is.
    /// `Err` only when nothing at all was found.
    fn find_online(&mut self, dir: &str, file: &str) -> Result<Found> {
        let mut failure = None;
        // The recorded source, when it answers but numbers its chapters
        // differently now: worth showing, though the place in it is lost.
        let mut inexact = None;
        // Its own source being out of reach today is no reason to change
        // where the account, on every device, thinks the series is from.
        let mut stand_in = false;
        if let Some(link) = self.series_link(dir) {
            match self.linked_series(&link) {
                Ok(found) if chapter_for_file(&found.chapters, file).is_some() => return Ok(found),
                Ok(found) => inexact = Some(found),
                Err(e) => {
                    failure = Some(e);
                    stand_in = true;
                }
            }
        }
        let (query, author) = clean_series(dir);
        // With an "(Author)" in the name, the bare title may be another
        // series: only the whole name will do.
        let wanted = [
            Some(title_key(dir)),
            author.is_empty().then(|| title_key(&query)),
        ];
        for source in self.gateway.installed_sources()? {
            let hits = match self.gateway.search_manga(&source.id, &query) {
                Ok(hits) => hits,
                Err(e) => {
                    failure.get_or_insert(e);
                    continue;
                }
            };
            for manga in hits {
                let key = title_key(&manga.title);
                if key.is_empty() || !wanted.contains(&Some(key)) {
                    continue;
                }
                let Ok(chapters) = self.gateway.chapters(&source.id, &manga.id) else {
                    continue;
                };
                if chapter_for_file(&chapters, file).is_some() {
                    return Ok(Found {
                        source,
                        manga,
                        chapters,
                        stand_in,
                    });
                }
            }
        }
        match (inexact, failure) {
            (Some(found), _) => Ok(found),
            (None, Some(e)) => Err(e),
            (None, None) => anyhow::bail!("none of the installed sources has it"),
        }
    }

    fn linked_series(&mut self, link: &SeriesLink) -> Result<Found> {
        let installed = self.gateway.installed_sources()?;
        if !installed.iter().any(|s| s.id == link.source_id) {
            self.show_status(&[&format!("Adding {}…", link.source_name)])?;
            self.gateway.install_source(&link.source_id)?;
        }
        let chapters = self.gateway.chapters(&link.source_id, &link.manga_id)?;
        if chapters.is_empty() {
            anyhow::bail!("{} lists no chapters for it", link.source_name);
        }
        Ok(Found {
            source: SourceEntry {
                id: link.source_id.clone(),
                name: link.source_name.clone(),
            },
            manga: MangaEntry {
                id: link.manga_id.clone(),
                title: link.manga_title.clone(),
                cover_url: link.cover_url.clone(),
            },
            chapters,
            stand_in: false,
        })
    }

    /// Record that `dir` is this series, so what is downloaded from it lands
    /// in `dir` (see `settle_in_series_dir`) and the next sync tells the
    /// account.
    fn adopt_origin(&self, dir: &str, found: &Found) {
        let _g = self.index_guard.lock().unwrap_or_else(|e| e.into_inner());
        let mut index = gideon_core::SeriesIndex::load(&self.library_dir);
        index.adopt(
            dir,
            gideon_core::SeriesRef {
                source_id: found.source.id.clone(),
                source_name: found.source.name.clone(),
                manga_id: found.manga.id.clone(),
                manga_title: found.manga.title.clone(),
                cover_url: found.manga.cover_url.clone(),
                stand_in: found.stand_in,
                ..Default::default()
            },
        );
        if let Err(e) = index.save(&self.library_dir) {
            eprintln!("gideon: couldn't save the series index: {e}");
        }
    }

    /// Find a folder online and record it.
    fn resolve_online(&mut self, dir: &str, file: &str) -> Result<Found> {
        if !self.is_online() {
            anyhow::bail!("this Mac is offline");
        }
        self.show_status(&[&format!("Finding {}…", tidy_title(dir))])?;
        let found = self.find_online(dir, file)?;
        self.adopt_origin(dir, &found);
        Ok(found)
    }

    fn not_found_online(&mut self, dir: &str, why: &anyhow::Error) -> Result<Flow> {
        let title = tidy_title(dir);
        self.push(Screen::Message {
            title: title.clone(),
            body: format!(
                "Couldn't find {title} online: {why:#}.\n\
                 Your place is kept. If none of your sources has it, add one that does in Discover."
            ),
        })?;
        Ok(Flow::Continue)
    }

    /// Open a series whose next chapter isn't on this Mac (see
    /// [`Self::carry_on_key`]). `None`: it could not be reached, but there
    /// are files here to read instead.
    pub(in crate::ui) fn carry_on_card(
        &mut self,
        card: &SeriesCard,
        key: &str,
    ) -> Result<Option<Flow>> {
        let (dir, file) = (series_key_of(key).to_string(), file_of(key).to_string());
        match self.resolve_online(&dir, &file) {
            Ok(found) => self.read_found(found, key, true).map(Some),
            Err(e) if self.is_cloud_card(card) => self.not_found_online(&dir, &e).map(Some),
            Err(e) => {
                eprintln!("gideon: reading what is on disk; {dir} not found online: {e:#}");
                Ok(None)
            }
        }
    }

    /// Read one logged chapter that isn't on this Mac.
    pub(in crate::ui) fn read_cloud_chapter(&mut self, key: &str) -> Result<Flow> {
        let (dir, file) = (series_key_of(key).to_string(), file_of(key).to_string());
        match self.resolve_online(&dir, &file) {
            Ok(found) => self.read_found(found, key, false),
            Err(e) => self.not_found_online(&dir, &e),
        }
    }

    /// Read `key`'s chapter from where it was found. With `advance`, a
    /// finished chapter means the one after it.
    fn read_found(&mut self, found: Found, key: &str, advance: bool) -> Result<Flow> {
        let (dir, file) = (series_key_of(key).to_string(), file_of(key).to_string());
        let Some(chapter) = chapter_for_file(&found.chapters, &file).cloned() else {
            // The source has the series but not that chapter: the reader
            // picks.
            return self.show_found(found);
        };
        let finished =
            self.with_progress(|_, store| store.get(key).is_some_and(|p| p.is_finished()));
        let chapter = if advance && finished {
            match next_chapter(&found.chapters, &chapter.id) {
                Some(next) => next,
                None => {
                    self.push(Screen::Message {
                        title: "Next chapter".to_string(),
                        body: format!("You're up to date with {}.", tidy_title(&dir)),
                    })?;
                    return Ok(Flow::Continue);
                }
            }
        } else {
            chapter
        };
        let flow =
            self.download_and_read(&found.source, &found.manga, &chapter, &found.chapters)?;
        self.refresh_library_in_place()?;
        Ok(flow)
    }

    /// The online chapter list of a series that isn't on this Mac.
    pub(in crate::ui) fn open_cloud_chapters(&mut self, card: &SeriesCard) -> Result<Flow> {
        let key = self.with_progress(|_, store| card.resume_chapter(store).relative_path.clone());
        let dir = series_key_of(&key).to_string();
        match self.resolve_online(&dir, file_of(&key)) {
            Ok(found) => self.show_found(found),
            Err(e) => self.not_found_online(&dir, &e),
        }
    }

    fn show_found(&mut self, found: Found) -> Result<Flow> {
        self.push(Screen::ChapterList {
            source: found.source,
            manga: found.manga,
            chapters: found.chapters,
            page: 0,
            sort: ChapterSort::default(),
        })?;
        Ok(Flow::Continue)
    }

    /// The fetched cover of a series that isn't on this Mac.
    pub(in crate::ui) fn cloud_cover_file(&self, card: &SeriesCard) -> Option<PathBuf> {
        if !self.is_cloud_card(card) || self.cover_path(card.cover_entry()).exists() {
            return None;
        }
        let url = self.series_link(card.series.as_deref()?)?.cover_url?;
        Some(self.desk_cover_cache_path(&url)).filter(|p| p.exists())
    }

    /// Fetch, in the background, the covers the shelf's cloud series lack.
    pub(in crate::ui) fn request_cloud_covers(&mut self) {
        let Some(Screen::Library { items, .. }) = self.stack.first() else {
            return;
        };
        let missing: HashSet<&str> = items
            .iter()
            .filter(|c| self.is_cloud_card(c) && !self.cover_path(c.cover_entry()).exists())
            .filter_map(|c| c.series.as_deref())
            .collect();
        if missing.is_empty() {
            return;
        }
        let wanted: Vec<String> = load_cloud(&crate::sync::gideon_dir(&self.library_dir))
            .into_iter()
            .filter(|l| missing.contains(l.series_key.as_str()))
            .filter_map(|l| l.cover_url)
            .filter(|url| !self.desk_cover_cache_path(url).exists())
            .collect();
        self.desk_request_covers(wanted);
    }
}
