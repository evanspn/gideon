//! The [`SourceGateway`] trait: everything the browse UI needs from the
//! manga-source backend, behind one object so the UI is unit-testable with
//! a fake (no network, no WASM runtime).
//!
//! [`AidokuGateway`] is the production implementation, built on the Aidoku
//! WASM runtime (`gideon-aidoku`) and the source-list machinery
//! (`gideon-sources`), reusing the same functions the CLI commands use.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tokio_util::sync::CancellationToken;

use gideon_aidoku::source::Source;
use gideon_sources::update::UpdateAsset;
use gideon_sources::{catalog, opds};
use gideon_sources::{Fetcher, Transfer, UreqFetcher};
use url::Url;

use crate::manga;

pub use gideon_core::BookCatalog;
pub use gideon_sources::{BookEntry, BookFeed, BookOpened, EpubLink, SearchLink};

/// A source as shown in the Sources screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceEntry {
    pub id: String,
    pub name: String,
}

/// A manga as shown in list screens.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MangaEntry {
    pub id: String,
    pub title: String,
    /// Cover art URL from the source, fetched once per series at download
    /// time so library cards can show the real manga cover.
    pub cover_url: Option<String>,
}

/// A chapter as shown in the chapter list.
#[derive(Debug, Clone, PartialEq)]
pub struct ChapterEntry {
    pub id: String,
    pub num: Option<f32>,
    pub title: Option<String>,
    pub lang: Option<String>,
}

impl ChapterEntry {
    /// Row label: `Ch {num} — {title} [{lang}]`, omitting missing pieces.
    pub fn label(&self) -> String {
        let mut out = match self.num {
            Some(n) => format!("Ch {n}"),
            None => "Ch ?".to_string(),
        };
        if let Some(title) = self.title.as_deref().filter(|t| !t.is_empty()) {
            out.push_str(" — ");
            out.push_str(title);
        }
        if let Some(lang) = self.lang.as_deref().filter(|l| !l.is_empty()) {
            out.push_str(&format!(" [{lang}]"));
        }
        out
    }
}

/// What the browse UI needs from the source backend. All methods are
/// blocking; errors are surfaced to the user on an error screen, never
/// panicked on.
pub trait SourceGateway {
    /// Installed sources, in stable order.
    fn installed_sources(&self) -> Result<Vec<SourceEntry>>;

    /// Sources available from the configured source lists (may include ones
    /// that are already installed; the UI filters).
    fn available_sources(&self) -> Result<Vec<SourceEntry>>;

    /// Download and install a source by id.
    fn install_source(&self, source_id: &str) -> Result<()>;

    /// Remove an installed source by id. Used to discard sources pulled in by
    /// a widened search that turned up no matches.
    fn uninstall_source(&self, source_id: &str) -> Result<()>;

    /// Fetch a listing ("Popular", "Latest") from a source, falling back to
    /// an empty search when the source has no such listing.
    fn list_manga(&self, source_id: &str, listing: &str) -> Result<Vec<MangaEntry>>;

    /// Search a source for manga matching `query`.
    fn search_manga(&self, source_id: &str, query: &str) -> Result<Vec<MangaEntry>>;

    /// Alternative titles for `query` from the MyAnimeList catalogue
    /// (English / romanised / Japanese / synonyms), used to retry a search
    /// on a source that lists the manga under a different name than the one
    /// the user typed. Best-effort: a lookup failure is just an empty list,
    /// never an error. The default is empty so gateways that don't support
    /// it (tests) opt in by overriding.
    fn title_variants(&self, _query: &str) -> Vec<String> {
        Vec::new()
    }

    /// Popular manga from MyAnimeList, for the Home "Popular manga" tab. These
    /// are catalogue entries (title + cover), independent of installed
    /// sources; the UI searches the installed sources by title to download
    /// them. The default is empty so gateways that don't support it (tests)
    /// opt in by overriding.
    fn popular_manga(&self) -> Result<Vec<MangaEntry>> {
        Ok(Vec::new())
    }

    /// Download a manga cover image to `dest` (best-effort metadata).
    fn download_cover(&self, url: &str, dest: &Path) -> Result<()>;

    /// Chapter list for a manga.
    fn chapters(&self, source_id: &str, manga_id: &str) -> Result<Vec<ChapterEntry>>;

    /// Download a chapter into `library` as a CBZ, reporting
    /// `(pages_done, pages_total)`. Returns the written CBZ path.
    fn download_chapter(
        &self,
        source_id: &str,
        manga_id: &str,
        chapter_id: &str,
        library: &Path,
        progress: &mut dyn FnMut(usize, usize),
    ) -> Result<PathBuf>;

    /// Resolve a chapter's page image URLs through the source (the same call
    /// the downloader makes), without downloading anything. Used to publish the
    /// URL list to the sync backend so the web reader can load the chapter live.
    /// The default returns an empty list so test gateways opt in by overriding.
    fn resolve_page_urls(
        &self,
        _source_id: &str,
        _manga_id: &str,
        _chapter_id: &str,
    ) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// A standalone copy of this gateway that can run on a background thread,
    /// for pre-downloading chapters while the user reads. `None` (the default)
    /// means "no background pre-download" — callers fall back to a foreground
    /// download. The clone shares no mutable state with `self`; it builds its
    /// own HTTP client / runtime / source cache lazily on first use.
    fn background_clone(&self) -> Option<Box<dyn SourceGateway + Send>> {
        None
    }

    /// The fetcher best-effort MyAnimeList metadata lookups go through, run on
    /// the app's metadata thread. `None` (the default) turns the lookups off,
    /// which keeps every test gateway off the real network; a test that wants
    /// them injects a fake here.
    fn metadata_fetcher(&self) -> Option<Box<dyn Fetcher + Send>> {
        None
    }

    // --- books (OPDS catalogues) ---
    //
    // Books are not manga: they come from OPDS catalogues rather than Aidoku
    // sources, and they are not read here — an EPUB is dropped into the
    // Kobo's own library for Nickel to index and read after gideon exits.
    // Every method has a default so gateways that know nothing about books
    // (tests for other screens) keep compiling.

    /// The configured OPDS catalogues, in display order.
    fn book_catalogs(&self) -> Vec<BookCatalog> {
        Vec::new()
    }

    /// Fetch and parse the feed at `url`.
    fn book_feed(&self, _url: &Url) -> Result<BookFeed> {
        Err(anyhow::anyhow!("books are not supported by this gateway"))
    }

    /// The page after `feed`, if it has one.
    fn book_next_page(&self, _feed: &BookFeed) -> Result<Option<BookFeed>> {
        Ok(None)
    }

    /// Search a catalogue. `Ok(None)` when it cannot be searched.
    fn book_search(&self, _search: &SearchLink, _query: &str) -> Result<Option<BookFeed>> {
        Ok(None)
    }

    /// Open an entry: the book behind it, or the sub-catalogue it lists.
    fn book_open(&self, _entry: &BookEntry) -> Result<BookOpened> {
        Err(anyhow::anyhow!("books are not supported by this gateway"))
    }

    /// Download `epub` under `books_dir` as `Author/Title.epub`. Returns the
    /// path and whether the file was already there (nothing fetched).
    fn book_download(
        &self,
        _epub: &Url,
        _books_dir: &Path,
        _author: Option<&str>,
        _title: &str,
    ) -> Result<(PathBuf, bool)> {
        Err(anyhow::anyhow!("books are not supported by this gateway"))
    }

    /// The bytes at `url`: a dictionary download. Nothing book-shaped is
    /// assumed about them.
    fn fetch(&self, _url: &Url) -> Result<Vec<u8>> {
        Err(anyhow::anyhow!(
            "downloads are not supported by this gateway"
        ))
    }

    /// Check for app updates.
    fn check_updates(&self) -> Result<UpdateCheck>;

    /// Download and install the available update; returns a status line.
    fn install_update(&self) -> Result<String>;

    /// Desktop: is a newer release's macOS disk image published?
    fn check_dmg_update(&self) -> Result<DmgCheck> {
        anyhow::bail!("desktop updates are not supported by this gateway")
    }

    /// Desktop: download the newest release's disk image into ~/Downloads
    /// and open it. Returns the version and the saved file.
    fn download_dmg_update(&self) -> Result<(String, PathBuf)> {
        anyhow::bail!("desktop updates are not supported by this gateway")
    }

    /// Desktop: the same download, as a job to run off the UI thread. It
    /// reports its progress into the [`Transfer`] it is given and stops,
    /// with [`gideon_sources::Error::Cancelled`], once that is cancelled.
    fn dmg_update_job(&self) -> DmgJob {
        Box::new(|_| anyhow::bail!("desktop updates are not supported by this gateway"))
    }
}

/// A desktop update download to run on its own thread (see
/// [`SourceGateway::dmg_update_job`]): the version and the saved file.
pub type DmgJob = Box<dyn FnOnce(&Transfer) -> Result<(String, PathBuf)> + Send>;

/// Result of a desktop (.dmg) update check.
#[derive(Debug, Clone, PartialEq)]
pub struct DmgCheck {
    /// The running version.
    pub current: String,
    /// A newer release with a disk image, if any.
    pub latest: Option<String>,
}

/// Result of an update check.
pub struct UpdateCheck {
    pub message: String,
    pub available: bool,
}

/// Production gateway: Aidoku WASM sources + GitHub-hosted source lists.
pub struct AidokuGateway {
    data_dir: PathBuf,
    /// Loaded WASM sources, cached per id — instantiating a source is slow.
    cache: RefCell<HashMap<String, Source>>,
    /// One tokio runtime for the whole session: building a runtime (and
    /// its thread pool) per gateway call added latency to every tap.
    runtime: OnceCell<tokio::runtime::Runtime>,
    /// One HTTP client (= connection pool) shared by every chapter and
    /// cover download, so keep-alive connections and TLS sessions are
    /// reused across calls.
    client: OnceCell<reqwest::Client>,
}

impl AidokuGateway {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            cache: RefCell::new(HashMap::new()),
            runtime: OnceCell::new(),
            client: OnceCell::new(),
        }
    }

    fn source(&self, source_id: &str) -> Result<Source> {
        if let Some(source) = self.cache.borrow().get(source_id) {
            return Ok(source.clone());
        }
        let source = manga::load_source(&self.data_dir, source_id)?;
        self.cache
            .borrow_mut()
            .insert(source_id.to_string(), source.clone());
        Ok(source)
    }

    /// The shared runtime, built on first use (fallible, so not
    /// `get_or_init`).
    fn runtime(&self) -> Result<&tokio::runtime::Runtime> {
        if self.runtime.get().is_none() {
            let runtime =
                tokio::runtime::Runtime::new().context("failed to start async runtime")?;
            let _ = self.runtime.set(runtime);
        }
        Ok(self.runtime.get().expect("initialized above"))
    }

    /// The shared download client, built on first use.
    fn client(&self) -> Result<&reqwest::Client> {
        if self.client.get().is_none() {
            let _ = self.client.set(manga::http_client()?);
        }
        Ok(self.client.get().expect("initialized above"))
    }
}

impl SourceGateway for AidokuGateway {
    fn installed_sources(&self) -> Result<Vec<SourceEntry>> {
        Ok(manga::installed_sources(&self.data_dir)?
            .into_iter()
            .map(|s| SourceEntry {
                id: s.id,
                name: s.name,
            })
            .collect())
    }

    fn available_sources(&self) -> Result<Vec<SourceEntry>> {
        let lists = manga::configured_lists(&self.data_dir)?;
        // The language filter belongs here rather than at the call sites:
        // both the Sources screen and a widened search read this list, and a
        // widen that installs whatever is alphabetically next is exactly how
        // a search for an English manga comes back in Turkish.
        let languages = gideon_core::Settings::load(&self.data_dir)
            .unwrap_or_default()
            .languages;
        let fetcher = UreqFetcher::new();
        let sources = lists.available_sources(&fetcher)?;
        Ok(sources
            .into_iter()
            .filter(|s| s.serves_language(&languages))
            .map(|s| SourceEntry {
                id: s.id,
                name: s.name,
            })
            .collect())
    }

    fn install_source(&self, source_id: &str) -> Result<()> {
        manga::install_source(&self.data_dir, source_id)?;
        Ok(())
    }

    fn book_catalogs(&self) -> Vec<BookCatalog> {
        let mut catalogs = gideon_core::Settings::load(&self.data_dir)
            .unwrap_or_default()
            .book_catalogs;
        // The Internet Archive is built in: settings.json keeps whatever
        // catalogue list a device first saved, so adding it only to the
        // defaults would leave it off every device already set up.
        with_internet_archive(&mut catalogs);
        catalogs
    }

    fn book_feed(&self, url: &Url) -> Result<BookFeed> {
        Ok(catalog::fetch_feed(&UreqFetcher::new(), url)?)
    }

    fn book_next_page(&self, feed: &BookFeed) -> Result<Option<BookFeed>> {
        Ok(catalog::fetch_next(&UreqFetcher::new(), feed)?)
    }

    fn book_search(&self, search: &SearchLink, query: &str) -> Result<Option<BookFeed>> {
        Ok(catalog::search(&UreqFetcher::new(), search, query)?)
    }

    fn book_open(&self, entry: &BookEntry) -> Result<BookOpened> {
        Ok(catalog::open_entry(&UreqFetcher::new(), entry)?)
    }

    fn book_download(
        &self,
        epub: &Url,
        books_dir: &Path,
        author: Option<&str>,
        title: &str,
    ) -> Result<(PathBuf, bool)> {
        let fetcher: &dyn Fetcher = &UreqFetcher::new();
        Ok(opds::download_epub(
            fetcher, epub, books_dir, author, title,
        )?)
    }

    fn fetch(&self, url: &Url) -> Result<Vec<u8>> {
        Ok(UreqFetcher::new().get(url)?)
    }

    fn uninstall_source(&self, source_id: &str) -> Result<()> {
        // Drop any cached WASM instance so a later reinstall reloads fresh.
        self.cache.borrow_mut().remove(source_id);
        manga::uninstall_source(&self.data_dir, source_id)
    }

    fn list_manga(&self, source_id: &str, listing: &str) -> Result<Vec<MangaEntry>> {
        let source = self.source(source_id)?;
        let runtime = self.runtime()?;

        let aidoku_listing = gideon_aidoku::aidoku::Listing {
            id: listing.to_lowercase(),
            name: listing.to_string(),
            kind: gideon_aidoku::aidoku::ListingKind::default(),
        };
        let mangas =
            match runtime.block_on(source.get_manga_list(CancellationToken::new(), aidoku_listing))
            {
                Ok(mangas) => mangas,
                // The source may not implement this listing — fall back to an
                // empty search, which most sources answer with a default list.
                Err(_) => runtime
                    .block_on(source.search_mangas(CancellationToken::new(), String::new()))?,
            };

        Ok(mangas
            .into_iter()
            .map(|m| MangaEntry {
                title: m.title.unwrap_or_else(|| m.id.clone()),
                cover_url: m.cover_url.map(|u| u.to_string()),
                id: m.id,
            })
            .collect())
    }

    fn search_manga(&self, source_id: &str, query: &str) -> Result<Vec<MangaEntry>> {
        let source = self.source(source_id)?;
        let runtime = self.runtime()?;
        let mangas =
            runtime.block_on(source.search_mangas(CancellationToken::new(), query.to_string()))?;
        Ok(mangas
            .into_iter()
            .map(|m| MangaEntry {
                title: m.title.unwrap_or_else(|| m.id.clone()),
                cover_url: m.cover_url.map(|u| u.to_string()),
                id: m.id,
            })
            .collect())
    }

    fn title_variants(&self, query: &str) -> Vec<String> {
        // Same public Jikan API as the Popular tab; a lookup failure only
        // means the search runs with the user's spelling alone.
        let fetcher = UreqFetcher::new();
        crate::mal::search_title_variants(&fetcher, query).unwrap_or_default()
    }

    fn popular_manga(&self) -> Result<Vec<MangaEntry>> {
        // MyAnimeList's public Jikan API — a plain HTTPS GET, so it reuses the
        // blocking source-list fetcher rather than the async download runtime.
        let fetcher = UreqFetcher::new();
        // Cached so a MyAnimeList outage serves the last good ranking.
        let cache = self.data_dir.join("popular.json");
        let popular =
            crate::mal::popular_with_cache(&cache, || crate::mal::fetch_popular(&fetcher))?;
        Ok(popular
            .into_iter()
            .map(|p| MangaEntry {
                // The title is also the search key the UI feeds to the global
                // search, so it doubles as the id.
                id: p.title.clone(),
                title: p.title,
                cover_url: p.cover_url,
            })
            .collect())
    }

    fn download_cover(&self, url: &str, dest: &Path) -> Result<()> {
        let runtime = self.runtime()?;
        runtime.block_on(manga::download_cover(self.client()?, url, dest))
    }

    fn chapters(&self, source_id: &str, manga_id: &str) -> Result<Vec<ChapterEntry>> {
        let source = self.source(source_id)?;
        let runtime = self.runtime()?;
        let chapters = runtime
            .block_on(source.get_chapter_list(CancellationToken::new(), manga_id.to_string()))?;
        Ok(chapters
            .into_iter()
            .map(|c| ChapterEntry {
                id: c.id,
                num: c.chapter_num,
                title: c.title,
                lang: c.lang,
            })
            .collect())
    }

    fn download_chapter(
        &self,
        source_id: &str,
        manga_id: &str,
        chapter_id: &str,
        library: &Path,
        progress: &mut dyn FnMut(usize, usize),
    ) -> Result<PathBuf> {
        let source = self.source(source_id)?;
        let runtime = self.runtime()?;
        runtime.block_on(manga::download_chapter(
            &source,
            self.client()?,
            manga_id,
            chapter_id,
            library,
            progress,
        ))
    }

    fn resolve_page_urls(
        &self,
        source_id: &str,
        manga_id: &str,
        chapter_id: &str,
    ) -> Result<Vec<String>> {
        let source = self.source(source_id)?;
        let runtime = self.runtime()?;
        let pages = runtime.block_on(source.get_page_list(
            CancellationToken::new(),
            manga_id.to_string(),
            chapter_id.to_string(),
            None,
        ))?;
        Ok(pages
            .into_iter()
            .filter_map(|p| p.image_url.map(|u| u.to_string()))
            .collect())
    }

    fn check_updates(&self) -> Result<UpdateCheck> {
        let release = latest_release()?;
        let current = env!("CARGO_PKG_VERSION");
        Ok(match release {
            Some(release) => UpdateCheck {
                message: format!("Update available: {current} -> {}.", release.version),
                available: true,
            },
            None => UpdateCheck {
                message: format!("gideon {current} is up to date."),
                available: false,
            },
        })
    }

    fn install_update(&self) -> Result<String> {
        use gideon_sources::update;

        // The release is the Kobo (ARM) build, swapped in for the running
        // binary: anywhere else that leaves a binary that cannot exec. The
        // desktop UI never offers updates; this is the last line.
        if cfg!(all(feature = "desktop", not(feature = "kobo"))) {
            anyhow::bail!(
                "Updates are Kobo-only — download the newest .dmg from \
                 github.com/evanspn/gideon/releases."
            );
        }

        let Some(release) = latest_release()? else {
            return Ok("Already up to date.".to_string());
        };
        let current = env!("CARGO_PKG_VERSION");
        if !update::is_auto_installable(current, &release.version) {
            return Ok(format!(
                "{} is a major upgrade from {current}; install it over USB.",
                release.version
            ));
        }

        let exe = std::env::current_exe()?;
        let bin_dir = exe
            .parent()
            .context("can't determine the binary's directory")?;
        let fetcher = UreqFetcher::new();
        update::stage_update(&fetcher, &release, bin_dir)?;
        update::apply_staged(bin_dir)?;
        crate::manga::ensure_device_files(bin_dir)?;
        Ok(format!(
            "Updated to {}.\nClose gideon and reopen it to use the new version.",
            release.version
        ))
    }

    fn check_dmg_update(&self) -> Result<DmgCheck> {
        let current = desktop_version();
        let latest = latest_release_for(UpdateAsset::MacDmg, &current)?.map(|r| r.version);
        Ok(DmgCheck { current, latest })
    }

    fn download_dmg_update(&self) -> Result<(String, PathBuf)> {
        (self.dmg_update_job())(&Transfer::new())
    }

    fn dmg_update_job(&self) -> DmgJob {
        Box::new(|transfer| {
            use gideon_sources::update;
            let Some(release) = latest_release_for(UpdateAsset::MacDmg, &desktop_version())? else {
                anyhow::bail!("no newer release to download");
            };
            let home = std::env::var_os("HOME").context("HOME is not set")?;
            let dir = update::downloads_dir(Path::new(&home));
            let bytes = UreqFetcher::new().get_with_transfer(&release.asset_url, transfer)?;
            if transfer.is_cancelled() {
                return Err(gideon_sources::Error::Cancelled.into());
            }
            let path = update::save_dmg(&release, &bytes, &dir)?;
            // Finder mounts it and shows the drag-to-Applications window. The
            // app wrote the file itself, so it carries no quarantine flag.
            if let Err(e) = std::process::Command::new("open").arg(&path).spawn() {
                eprintln!("gideon: couldn't open {}: {e}", path.display());
            }
            Ok((release.version, path))
        })
    }

    fn metadata_fetcher(&self) -> Option<Box<dyn Fetcher + Send>> {
        Some(Box::new(manga::metadata_fetcher()))
    }

    fn background_clone(&self) -> Option<Box<dyn SourceGateway + Send>> {
        // A fresh gateway over the same data dir: it loads its own WASM
        // sources and HTTP client lazily, sharing no mutable state with the
        // foreground one — safe to move onto the pre-download thread.
        Some(Box::new(AidokuGateway::new(self.data_dir.clone())))
    }
}

/// The newest published release, via the VERSION asset with API fallback.
fn latest_release() -> Result<Option<gideon_sources::update::ReleaseInfo>> {
    latest_release_for(UpdateAsset::KoboZip, env!("CARGO_PKG_VERSION"))
}

/// The version the desktop updater compares against: this build's, unless
/// `GIDEON_UPDATE_CURRENT_VERSION` pretends otherwise (manual testing).
fn desktop_version() -> String {
    std::env::var("GIDEON_UPDATE_CURRENT_VERSION")
        .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string())
}

/// The newest published release shipping `asset` and newer than `current`.
/// `GIDEON_UPDATE_FEED` names a local GitHub releases-list JSON to read
/// instead of the network (offline tests).
fn latest_release_for(
    asset: UpdateAsset,
    current: &str,
) -> Result<Option<gideon_sources::update::ReleaseInfo>> {
    use gideon_sources::update;
    if let Some(feed) = std::env::var_os("GIDEON_UPDATE_FEED") {
        let body = std::fs::read(&feed)?;
        return Ok(update::parse_release_list_for(&body, current, asset)?);
    }
    let repo = std::env::var("GIDEON_UPDATE_REPO")
        .unwrap_or_else(|_| update::DEFAULT_UPDATE_REPO.to_string());
    let fetcher = UreqFetcher::new();
    let base = update::release_base();
    // Primary: enumerate the release list and take the highest version, so a
    // stale/cached GitHub "latest" pointer can't hide a newer release. Fall
    // back to the latest-release VERSION asset (no API, no rate limits), then
    // the latest-release API.
    let release = update::check_update_via_list_for(&fetcher, &repo, current, asset)
        .or_else(|_| update::check_update_via_assets_for(&fetcher, &base, &repo, current, asset))
        .or_else(|_| update::check_update_for(&fetcher, &repo, current, asset))?;
    Ok(release)
}

/// Append the built-in Internet Archive catalogue unless the list already
/// has one at that address (a user who typed it in keeps their own name).
pub fn with_internet_archive(catalogs: &mut Vec<BookCatalog>) {
    let ia = BookCatalog::internet_archive();
    let same = |c: &BookCatalog| {
        Url::parse(c.url.trim())
            .map(|u| gideon_sources::archive::is_archive(&u) && matches!(u.path(), "" | "/"))
            .unwrap_or(false)
    };
    if !catalogs.iter().any(same) {
        // First: one search over every free catalogue is what most visits
        // want; the single catalogues below it are for browsing.
        catalogs.insert(0, ia);
    }
}
