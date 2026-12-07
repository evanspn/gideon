//! Source-driven manga commands: install sources from the configured
//! (GitHub-hosted) source lists, then search/browse/download manga through
//! the Aidoku WASM runtime — the same flow bobo provides inside KOReader.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{bail, Context, Result};
use futures::StreamExt as _;
use tokio_util::sync::CancellationToken;
use url::Url;

use gideon_aidoku::source::Source;
use gideon_core::{SeriesIndex, SeriesMeta, SeriesRef, Settings};
use gideon_sources::storage::sanitize;
use gideon_sources::{pages_to_cbz, FetchPolicy, Fetcher, SourceLists, UreqFetcher};

fn sources_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("sources")
}

fn settings_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("source-settings")
}

/// Source lists from defaults + settings.json.
pub fn configured_lists(data_dir: &Path) -> Result<SourceLists> {
    let mut lists = SourceLists::default();
    let settings = Settings::load(data_dir)?;
    for raw in &settings.source_lists {
        if let Ok(url) = Url::parse(raw) {
            lists.add(url);
        }
    }
    Ok(lists)
}

/// Load an installed source by id.
pub fn load_source(data_dir: &Path, source_id: &str) -> Result<Source> {
    let path = sources_dir(data_dir).join(format!("{}.aix", sanitize(source_id)));
    if !path.exists() {
        bail!(
            "source '{source_id}' is not installed — run `gideon source install {source_id}` first"
        );
    }
    Source::from_aix_file(&path, &settings_dir(data_dir))
        .with_context(|| format!("failed to load source {source_id}"))
}

/// Download, validate and install a source from the configured lists.
/// Returns the manifest of the freshly installed source.
pub fn install_source(data_dir: &Path, source_id: &str) -> Result<gideon_aidoku::SourceManifest> {
    let fetcher = UreqFetcher::new();
    let lists = configured_lists(data_dir)?;
    let (info, package_url) = lists.find_source(&fetcher, source_id)?;

    let bytes = fetcher.get(&package_url)?;

    let dir = sources_dir(data_dir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.aix", sanitize(source_id)));
    let tmp = path.with_extension("aix.part");
    std::fs::write(&tmp, &bytes)?;
    std::fs::rename(&tmp, &path)?;
    Source::write_meta_file(&path, info.origin.clone().unwrap_or_default())?;

    // Validate by loading it through the WASM runtime.
    let source = Source::from_aix_file(&path, &settings_dir(data_dir))
        .context("downloaded source failed to load — it was not installed")
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&path);
        })?;
    Ok(source.manifest())
}

/// How many not-yet-installed sources a single "search more sources" widen
/// pulls in at once. Bounded so a widened search stays responsive on the
/// device (each candidate is a download + WASM load + search); a second
/// widen continues past the ones already tried.
pub const WIDEN_BATCH: usize = 18;

/// Remove an installed source by id: delete its `.aix` package and the
/// sidecar meta file. Used to discard sources pulled in by a widened search
/// that turned up no matches — only the ones that actually had a hit are
/// kept installed. Missing files are not an error (idempotent).
pub fn uninstall_source(data_dir: &Path, source_id: &str) -> Result<()> {
    let dir = sources_dir(data_dir);
    let stem = sanitize(source_id);
    let path = dir.join(format!("{stem}.aix"));
    if path.exists() {
        std::fs::remove_file(&path)
            .with_context(|| format!("couldn't remove source {}", path.display()))?;
    }
    // The sidecar meta file written alongside the package (".{stem}.source",
    // see `Source::write_meta_file`).
    let _ = std::fs::remove_file(dir.join(format!(".{stem}.source")));
    Ok(())
}

/// `gideon source remove <id>` — the CLI face of [`uninstall_source`],
/// with a name check first so a typo'd id reports "not installed" instead
/// of silently succeeding.
pub fn cmd_source_remove(data_dir: &Path, source_id: &str) -> Result<()> {
    let installed = installed_sources(data_dir)?;
    let Some(source) = installed.iter().find(|s| s.id == source_id) else {
        println!("{source_id} is not installed. Installed sources:");
        return cmd_source_installed(data_dir);
    };
    let name = source.name.clone();
    uninstall_source(data_dir, source_id)?;
    println!("Removed {name} ({source_id}). Downloaded chapters and progress stay in the library.");
    Ok(())
}

pub fn cmd_source_install(data_dir: &Path, source_id: &str) -> Result<()> {
    println!("Downloading {source_id}...");
    let manifest = install_source(data_dir, source_id)?;
    println!(
        "Installed {} v{} ({})",
        manifest.info.name, manifest.info.version, manifest.info.id
    );
    Ok(())
}

/// An installed source's identity, as read from its manifest. Sources that
/// fail to load are reported with `broken = true` so UIs can show them
/// without offering to browse.
pub struct InstalledSource {
    pub id: String,
    pub name: String,
    pub broken: bool,
}

/// Read a source's manifest straight out of its `.aix` zip, without
/// instantiating the WASM runtime — listing identities must stay cheap
/// even with many installed sources (full `Source` loads happen lazily,
/// per id, in `AidokuGateway`'s cache).
fn read_manifest(path: &Path) -> Result<gideon_aidoku::SourceManifest> {
    let file =
        std::fs::File::open(path).with_context(|| format!("couldn't open {}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .with_context(|| format!("couldn't open source archive {}", path.display()))?;
    let manifest = archive
        .by_name("Payload/source.json")
        .context("while loading source.json")?;
    serde_json::from_reader(manifest).context("while parsing source.json")
}

/// List installed sources by scanning the sources directory.
pub fn installed_sources(data_dir: &Path) -> Result<Vec<InstalledSource>> {
    let dir = sources_dir(data_dir);
    let mut out = Vec::new();
    if !dir.exists() {
        return Ok(out);
    }
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "aix"))
        .collect();
    paths.sort();
    for path in paths {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        // When the manifest doesn't even parse, fall back to a full WASM
        // load: a source that loads anyway still shows up, and a truly
        // broken one keeps its `broken` marking.
        let source = match read_manifest(&path) {
            Ok(m) => InstalledSource {
                id: m.info.id,
                name: m.info.name,
                broken: false,
            },
            Err(_) => match Source::from_aix_file(&path, &settings_dir(data_dir)) {
                Ok(source) => {
                    let m = source.manifest();
                    InstalledSource {
                        id: m.info.id,
                        name: m.info.name,
                        broken: false,
                    }
                }
                Err(e) => InstalledSource {
                    id: stem.clone(),
                    name: format!("{stem} (broken: {e})"),
                    broken: true,
                },
            },
        };
        out.push(source);
    }
    Ok(out)
}

pub fn cmd_source_installed(data_dir: &Path) -> Result<()> {
    let sources = installed_sources(data_dir)?;
    for source in &sources {
        let marker = if source.broken { " [broken]" } else { "" };
        println!("  {:<30} — {}{}", source.name, source.id, marker);
    }
    if sources.is_empty() {
        println!("No sources installed. Try `gideon sources` to see what's available,");
        println!("then `gideon source install <id>`.");
    }
    Ok(())
}

/// Search a single installed source synchronously.
fn search_one(
    data_dir: &Path,
    runtime: &tokio::runtime::Runtime,
    source_id: &str,
    query: &str,
) -> Result<Vec<gideon_aidoku::Manga>> {
    let source = load_source(data_dir, source_id)?;
    runtime.block_on(source.search_mangas(CancellationToken::new(), query.to_string()))
}

/// Print one source's hits (title + id, tagged with the source name) and
/// return how many there were.
fn print_source_hits(source_name: &str, mangas: &[gideon_aidoku::Manga]) -> usize {
    for manga in mangas {
        println!(
            "  {:<40} id: {}  [{}]",
            manga.title.as_deref().unwrap_or("(untitled)"),
            manga.id,
            source_name
        );
    }
    mangas.len()
}

/// Search for manga. With `source_id`, searches that one source (the classic
/// path). Without it, searches every installed source and merges the results
/// — the same reach the device's "Search all sources" gives. With `widen`,
/// it then pulls in not-yet-installed sources (up to [`WIDEN_BATCH`]) and
/// keeps any that actually matched, discarding the rest.
pub fn cmd_manga_search(
    data_dir: &Path,
    source_id: Option<&str>,
    query: &str,
    widen: bool,
) -> Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;

    // Single source: keep the original, source-scoped output.
    if let Some(source_id) = source_id {
        let mangas = search_one(data_dir, &runtime, source_id, query)?;
        if mangas.is_empty() {
            println!("No results for '{query}' on {source_id}.");
            return Ok(());
        }
        println!("{} result(s):\n", mangas.len());
        for manga in mangas {
            println!(
                "  {:<40} id: {}",
                manga.title.as_deref().unwrap_or("(untitled)"),
                manga.id
            );
        }
        return Ok(());
    }

    // Every installed source, merged.
    let installed = installed_sources(data_dir)?;
    let mut tried: Vec<String> = Vec::new();
    let mut total = 0usize;
    for src in &installed {
        if src.broken {
            continue;
        }
        tried.push(src.id.clone());
        match search_one(data_dir, &runtime, &src.id, query) {
            Ok(mangas) => total += print_source_hits(&src.name, &mangas),
            Err(e) => eprintln!("  (search on {} failed: {e:#})", src.name),
        }
    }

    // Widen: try not-yet-installed sources, keeping the ones that match.
    if widen {
        // Sources the user already had — never remove one of these, only the
        // ones this widen installs itself.
        let preinstalled: std::collections::HashSet<String> =
            installed.iter().map(|s| s.id.clone()).collect();
        let fetcher = UreqFetcher::new();
        let available = configured_lists(data_dir)?.available_sources(&fetcher)?;
        let candidates: Vec<_> = available
            .into_iter()
            .filter(|s| !tried.iter().any(|id| id == &s.id))
            .take(WIDEN_BATCH)
            .collect();
        if candidates.is_empty() {
            println!("\nNo more sources to try.");
        }
        for info in candidates {
            let added_here = !preinstalled.contains(&info.id);
            if let Err(e) = install_source(data_dir, &info.id) {
                eprintln!("  (couldn't add {}: {e:#})", info.name);
                continue;
            }
            match search_one(data_dir, &runtime, &info.id, query) {
                Ok(mangas) if !mangas.is_empty() => {
                    total += print_source_hits(&info.name, &mangas);
                    // Had a hit — keep it installed.
                }
                // No match (or it errored): don't leave behind a source this
                // widen added (but keep ones the user already had).
                _ if added_here => {
                    let _ = uninstall_source(data_dir, &info.id);
                }
                _ => {}
            }
        }
    }

    if total == 0 {
        println!("\nNo results for '{query}'.");
    } else {
        println!("\n{total} result(s) total.");
    }
    Ok(())
}

pub fn cmd_manga_chapters(data_dir: &Path, source_id: &str, manga_id: &str) -> Result<()> {
    let source = load_source(data_dir, source_id)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let chapters = runtime
        .block_on(source.get_chapter_list(CancellationToken::new(), manga_id.to_string()))?;

    if chapters.is_empty() {
        println!("No chapters found for {manga_id}.");
        return Ok(());
    }
    println!("{} chapter(s):\n", chapters.len());
    for chapter in &chapters {
        println!(
            "  ch {:<8} {:<40} [{}] id: {}",
            chapter
                .chapter_num
                .map(|n| n.to_string())
                .unwrap_or_else(|| "?".into()),
            chapter.title.as_deref().unwrap_or(""),
            chapter.lang.as_deref().unwrap_or("?"),
            chapter.id
        );
    }
    Ok(())
}

pub fn cmd_manga_download(
    data_dir: &Path,
    source_id: &str,
    manga_id: &str,
    chapter_id: &str,
    library: &Path,
) -> Result<()> {
    use std::io::Write;

    let source = load_source(data_dir, source_id)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let client = http_client()?;
    let mut progress = |done: usize, total: usize| {
        if done == 0 {
            println!("Downloading {total} page(s)...");
        } else {
            print!(".");
            std::io::stdout().flush().ok();
        }
    };
    let out_path = runtime.block_on(download_chapter(
        &source,
        &client,
        manga_id,
        chapter_id,
        library,
        &mut progress,
    ))?;
    // The download is done and the file is on disk from here on: indexing it
    // and looking up its metadata can only add, never take the chapter away.
    record_downloaded_series(library, &source, manga_id, chapter_id, &out_path);
    println!(
        "\nSaved to {} — `gideon read` it or open the library.",
        out_path.display()
    );
    Ok(())
}

/// How long cached MyAnimeList metadata is trusted before it is worth
/// re-checking.
///
/// Metadata is not news. A score and a genre list are effectively fixed; the
/// two fields that move are the chapter count, when new chapters are
/// released, and the score, when a series ends badly enough to drag it. A
/// fortnight catches both long before anyone would notice, and keeps a
/// library open from being a burst of requests every single time.
const METADATA_MAX_AGE: u64 = 14 * 24 * 60 * 60;

/// Seconds since the unix epoch, or 0 if the clock is before it.
fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Series titles whose MyAnimeList lookup has already been attempted in this
/// run of gideon, matched or not.
///
/// The persisted `meta` is the real "already done" marker, but it can only
/// record a *success*: a series MyAnimeList has never heard of (a doujin, a
/// scanlation-only title) would otherwise be looked up again after every
/// chapter. This bounds that to one attempt per title per session, which is
/// what keeps the feature to "one request per series, ever" in practice.
static METADATA_TRIED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

/// Whether `title` still deserves a lookup, claiming it if so.
fn claim_metadata_lookup(title: &str) -> bool {
    let tried = METADATA_TRIED.get_or_init(Default::default);
    let mut tried = tried.lock().unwrap_or_else(|e| e.into_inner());
    tried.insert(title.to_string())
}

/// The fetcher MyAnimeList lookups go through: bounded to a few seconds
/// against a dead or blackholed host ([`FetchPolicy::BEST_EFFORT`]), because
/// nobody is waiting on the answer.
pub fn metadata_fetcher() -> UreqFetcher {
    UreqFetcher::with_policy(FetchPolicy::BEST_EFFORT)
}

/// Fill in `series_dir`'s cached MyAnimeList metadata, if it hasn't got any.
///
/// Metadata is a nicety on top of a download that has already succeeded, so
/// this is written to be impossible to fail *outward*: it returns nothing, it
/// never propagates an error, and every failure mode — offline, MyAnimeList
/// down (its API answers 504 for every request while it is), an unknown
/// title, an unwritable index — leaves the library exactly as it was. Call it
/// **after** the work the user asked for is finished, never in front of it;
/// the device UI runs it on its own background thread
/// (`ui::metadata::MetadataQueue`) so it never sits between two chapters of a
/// batch.
///
/// The lookup is skipped entirely unless the series is in the index and has
/// no metadata yet, so re-recording a series on every chapter download costs
/// nothing.
pub fn cache_series_metadata(library: &Path, series_dir: &str) {
    // A local sysfs read, not a probe: if the radio is down there is nothing
    // to report — the user is reading offline on purpose.
    if !gideon_device::network::is_online() {
        return;
    }
    cache_series_metadata_with(library, series_dir, &metadata_fetcher());
}

/// [`cache_series_metadata`] with the fetcher injected, so the gating and the
/// failure handling are testable without a network.
fn cache_series_metadata_with(library: &Path, series_dir: &str, fetcher: &dyn Fetcher) {
    cache_series_metadata_locked(library, series_dir, fetcher, &Mutex::new(()));
}

/// [`cache_series_metadata_with`], serializing its index write with `guard`
/// — the lock every chapter download takes to record itself.
///
/// The request runs **without** the guard (holding it would stall every
/// download's bookkeeping behind MyAnimeList). The index is then reloaded
/// under the guard and only the metadata is written into it, so a chapter
/// recorded while the request was in flight is never overwritten by the
/// stale copy loaded before it.
pub(crate) fn cache_series_metadata_locked(
    library: &Path,
    series_dir: &str,
    fetcher: &dyn Fetcher,
    guard: &Mutex<()>,
) {
    let Some(series) = SeriesIndex::load(library).get(series_dir).cloned() else {
        return; // sideloaded, or not recorded (yet) — nothing to attach to
    };
    if series
        .meta
        .as_ref()
        .is_some_and(|meta| meta.is_fresh(now_unix(), METADATA_MAX_AGE))
    {
        return; // cached and still fresh: never pay for it twice
    }
    if !claim_metadata_lookup(&series.manga_title) {
        return;
    }

    let meta = match crate::mal::metadata_for_title(fetcher, &series.manga_title) {
        Ok(Some(meta)) => meta,
        // No confident match is the expected answer for plenty of series and
        // is not worth a line of log; a failed lookup is MyAnimeList or the
        // link, and is reported once, quietly.
        Ok(None) => return,
        Err(e) => {
            eprintln!(
                "gideon: no MyAnimeList metadata for {}: {e:#}",
                series.manga_title
            );
            return;
        }
    };

    let _g = guard.lock().unwrap_or_else(|e| e.into_inner());
    let mut index = SeriesIndex::load(library);
    let Some(current) = index.get(series_dir).cloned() else {
        return; // removed while the request ran
    };
    index.record(
        series_dir,
        SeriesRef {
            meta: Some(SeriesMeta {
                fetched_at: Some(now_unix()),
                ..meta
            }),
            ..current
        },
    );
    if let Err(e) = index.save(library) {
        eprintln!("gideon: couldn't save the series index: {e}");
        return;
    }
    drop(_g);
    // The series may have just gained its MyAnimeList id: bring it level
    // with the user's list (cached; never written back), then refresh.
    crate::sync::apply_cached_mal(library, series_dir);
    crate::sync::spawn_sync(library, None);
}

/// Fill in cached MyAnimeList metadata for series the library already holds.
///
/// [`cache_series_metadata`] only ever runs on the tail of a *download*, and
/// only for a series the index already knows, so two whole categories of book
/// never got metadata at all: anything downloaded before that code existed,
/// and anything sideloaded over USB — which between them is most of a real
/// library. The rows were designed around a score, a status and a genre list
/// that, on those series, were never going to arrive.
///
/// `series` is `(directory, display title)` pairs. A directory with no index
/// entry gets a minimal one so the metadata has somewhere to live; the source
/// fields stay empty, which is exactly what a sideloaded book is.
///
/// Bounded to `limit` lookups per call and, via [`claim_metadata_lookup`], one
/// attempt per title per run — a library of 200 sideloads must not turn into
/// 200 requests the moment it is opened. Returns how many series gained
/// metadata, so a caller can decide whether the screen is worth repainting.
///
/// Each result is written under `guard` the way
/// [`cache_series_metadata_locked`] does: request unlocked, then reload and
/// merge, so a download recorded meanwhile is kept. The device UI runs this
/// on its metadata thread (`ui::metadata::MetadataQueue`) with an injected
/// fetcher, so tests never reach MyAnimeList.
pub(crate) fn backfill_series_metadata_locked(
    library: &Path,
    series: &[(String, String)],
    limit: usize,
    fetcher: &dyn Fetcher,
    guard: &Mutex<()>,
) -> usize {
    let mut filled = 0;
    for (dir, title) in series {
        if filled >= limit {
            break;
        }
        let existing = SeriesIndex::load(library).get(dir).cloned();
        if existing.as_ref().is_some_and(|s| {
            s.meta
                .as_ref()
                .is_some_and(|m| m.is_fresh(now_unix(), METADATA_MAX_AGE))
        }) {
            continue; // cached and still fresh: never pay for it twice
        }
        let base = existing.unwrap_or_else(|| SeriesRef {
            manga_title: title.clone(),
            ..SeriesRef::default()
        });
        let lookup_title = if base.manga_title.is_empty() {
            title.clone()
        } else {
            base.manga_title.clone()
        };
        if !claim_metadata_lookup(&lookup_title) {
            continue;
        }
        let meta = match crate::mal::metadata_for_title(fetcher, &lookup_title) {
            Ok(Some(meta)) => meta,
            // No confident match is the expected answer for plenty of series;
            // a hard failure is MyAnimeList or the link, and either way the
            // library is left exactly as it was.
            Ok(None) | Err(_) => continue,
        };
        let _g = guard.lock().unwrap_or_else(|e| e.into_inner());
        let mut index = SeriesIndex::load(library);
        // Recorded (or re-recorded with new chapters) while the request ran:
        // build on that, not on the copy loaded before it.
        let base = index.get(dir).cloned().unwrap_or(base);
        index.record(
            dir,
            SeriesRef {
                meta: Some(SeriesMeta {
                    fetched_at: Some(now_unix()),
                    ..meta
                }),
                manga_title: lookup_title,
                ..base
            },
        );
        if index.save(library).is_ok() {
            filled += 1;
            drop(_g);
            crate::sync::apply_cached_mal(library, dir);
        }
    }
    filled
}

/// Record a CLI-downloaded chapter's series in the index the way the device
/// UI does, then top it up with MyAnimeList metadata. Best-effort throughout:
/// the chapter is already on disk and readable, so nothing here may fail the
/// download.
fn record_downloaded_series(
    library: &Path,
    source: &Source,
    manga_id: &str,
    chapter_id: &str,
    cbz_path: &Path,
) {
    let Some(series_dir) = cbz_path
        .parent()
        .and_then(|p| p.file_name())
        .map(|d| d.to_string_lossy().into_owned())
    else {
        return;
    };
    let info = source.manifest().info;
    let mut index = SeriesIndex::load(library);
    index.record(
        &series_dir,
        SeriesRef {
            source_id: info.id,
            source_name: info.name,
            manga_id: manga_id.to_string(),
            // The directory name is the sanitized title, which is as close to
            // the source's title as the CBZ path preserves — and re-asking
            // the source for details would be another network round-trip for
            // a value that only feeds a metadata query.
            manga_title: series_dir.clone(),
            ..SeriesRef::default()
        },
    );
    if let Some(file) = cbz_path.file_name() {
        index.record_download(&series_dir, chapter_id, &file.to_string_lossy());
    }
    if let Err(e) = index.save(library) {
        eprintln!("gideon: couldn't save the series index: {e}");
        return;
    }
    cache_series_metadata(library, &series_dir);
}

/// The shared HTTP client for chapter pages and cover art. Its
/// configuration mirrors bobo's proven downloader: redirects are followed
/// manually (so a source-set Referer survives every hop, see
/// `execute_with_forced_referer`) and broken CDN certificates are
/// tolerated — manga mirrors routinely have invalid TLS. The user-agent
/// is only a fallback: `get_image_request` always sets a browser UA.
/// Timeouts are mandatory: a stalled TCP connection must surface as an
/// error page, never freeze the device forever.
///
/// Build it ONCE and reuse it (the UI gateway keeps one for the whole
/// session): a client is a connection pool, and rebuilding it per call
/// threw away keep-alive connections and TLS sessions.
pub fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("gideon/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none())
        .danger_accept_invalid_certs(true)
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .context("failed to build the HTTP client")
}

/// Download a manga cover image to `dest`. Cover art is metadata: callers
/// treat failures as non-fatal (the shelf falls back to the first page).
pub async fn download_cover(client: &reqwest::Client, url: &str, dest: &Path) -> Result<()> {
    // The shared client doesn't auto-follow redirects; walk them manually
    // (no Referer set, so this is a plain follow).
    let request = client.get(url).build()?;
    let response = execute_with_forced_referer(client, request)
        .await?
        .error_for_status()?;
    let bytes = response.bytes().await?;
    // Only persist real images — an HTML error page is not a cover.
    image::guess_format(&bytes).map_err(|_| anyhow::anyhow!("cover at {url} is not an image"))?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(dest, &bytes)?;
    Ok(())
}

/// Download a chapter through `source` into `library` as a CBZ (with a
/// ComicInfo.xml), reporting `(pages_done, pages_total)` through `progress`
/// (called once with `(0, total)` before the first page). Returns the path
/// of the written CBZ.
///
/// Individual failed pages do not abort the chapter: each one becomes a
/// self-describing placeholder image (like bobo's downloader) so the CBZ
/// stays complete and readable; only a chapter where *every* page failed
/// is an error.
pub async fn download_chapter(
    source: &Source,
    client: &reqwest::Client,
    manga_id: &str,
    chapter_id: &str,
    library: &Path,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<PathBuf> {
    let token = CancellationToken::new();

    // Manga details give us a human title for the library path + metadata.
    let manga = source
        .get_manga_details(token.clone(), manga_id.to_string())
        .await
        .ok();
    let manga_title = manga
        .as_ref()
        .and_then(|m| m.title.clone())
        .unwrap_or_else(|| manga_id.to_string());

    let chapters = source
        .get_chapter_list(token.clone(), manga_id.to_string())
        .await?;
    let chapter = chapters.iter().find(|c| c.id == chapter_id);
    let chapter_num = chapter.and_then(|c| c.chapter_num);
    let chapter_label = match (chapter_num, chapter.and_then(|c| c.title.clone())) {
        (Some(n), _) => format!("Chapter {n}"),
        (None, Some(t)) => t,
        _ => chapter_id.to_string(),
    };

    let pages = source
        .get_page_list(
            token.clone(),
            manga_id.to_string(),
            chapter_id.to_string(),
            chapter_num,
        )
        .await?;
    if pages.is_empty() {
        bail!("source returned no pages for this chapter");
    }
    progress(0, pages.len());

    let total = pages.len();
    let width = total.to_string().len().max(3);
    let mut cbz_pages: Vec<(String, Vec<u8>)> = Vec::with_capacity(total + 1);

    // ComicInfo.xml so the library shows proper titles.
    let comic_info = format!(
        "<ComicInfo><Series>{}</Series><Title>{}</Title>{}</ComicInfo>",
        xml_escape(&manga_title),
        xml_escape(&chapter_label),
        chapter_num
            .map(|n| format!("<Number>{n}</Number>"))
            .unwrap_or_default()
    );
    cbz_pages.push(("ComicInfo.xml".to_string(), comic_info.into_bytes()));

    // A failed page must not abort the chapter (bobo's downloader inserts
    // an error placeholder and keeps going); a 40-page chapter with one
    // dead page must still be readable.
    //
    // Pages download [`PAGE_CONCURRENCY`] at a time: transfers overlap,
    // while the source's WASM hooks (get_image_request, the page
    // post-processing) stay serialized through the Source's internal
    // Mutex. Every result is written into its index-keyed slot —
    // file names and placeholders are derived from the page index, so
    // page order in the CBZ never depends on completion order.
    let mut slots: Vec<Option<(String, Vec<u8>)>> = Vec::with_capacity(total);
    slots.resize_with(total, || None);
    let mut failed: Vec<String> = Vec::new();
    let mut downloaded = 0usize;
    let mut completed = 0usize;
    {
        let token = &token;
        let mut downloads =
            futures::stream::iter(pages.iter().enumerate().map(|(i, page)| async move {
                let Some(image_url) = page.image_url.clone() else {
                    // Pages without an image URL are skipped (no slot).
                    return (i, None);
                };
                let fetched = fetch_page_bytes(source, client, token, page, &image_url).await;
                (i, Some((image_url, fetched)))
            }))
            .buffered(PAGE_CONCURRENCY);
        while let Some((i, fetched)) = downloads.next().await {
            match fetched {
                None => {}
                Some((image_url, Ok(bytes))) => {
                    slots[i] = Some((page_file_name(i, total, &image_url, &bytes), bytes));
                    downloaded += 1;
                }
                Some((_, Err(error))) => {
                    let reason = format!("{error:#}");
                    eprintln!("gideon download: page {} failed: {reason}", i + 1);
                    failed.push(format!("page {}: {reason}", i + 1));
                    slots[i] = Some((
                        format!("{:0width$}.png", i + 1, width = width),
                        error_page_png(i + 1, total, &reason),
                    ));
                }
            }
            // Progress counts completions (skipped pages included), so the
            // display always reaches total regardless of fetch order.
            completed += 1;
            progress(completed, total);
        }
    }
    cbz_pages.extend(slots.into_iter().flatten());

    if downloaded == 0 {
        match failed.first() {
            Some(first) => bail!(
                "all {} page(s) failed to download (first error: {first})",
                failed.len()
            ),
            None => bail!("no pages were downloaded"),
        }
    }
    if !failed.is_empty() {
        eprintln!(
            "gideon download: {}/{} page(s) failed; placeholders inserted",
            failed.len(),
            pages.len()
        );
    }

    let out_path = library
        .join(sanitize(&manga_title))
        .join(format!("{}.cbz", sanitize(&chapter_label)));
    pages_to_cbz(&out_path, &cbz_pages)?;
    Ok(out_path)
}

/// Image extensions the CBZ reader recognizes as pages (must mirror
/// gideon-core's `PAGE_EXTENSIONS`): any other extension would make the
/// reader silently drop the page.
const PAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp"];

/// Pick the file extension for a downloaded page: the URL path's extension
/// when it's a recognized image extension, otherwise sniff the actual bytes
/// (CDNs serve images from `.php` & friends), falling back to "jpg".
fn page_extension(image_url: &Url, bytes: &[u8]) -> String {
    if let Some(ext) = image_url
        .path()
        .rsplit('.')
        .next()
        .map(|e| e.to_ascii_lowercase())
        .filter(|e| PAGE_EXTENSIONS.contains(&e.as_str()))
    {
        return ext;
    }
    image::guess_format(bytes)
        .ok()
        .and_then(|format| format.extensions_str().first().copied())
        .unwrap_or("jpg")
        .to_string()
}

/// Archive entry name for page `index` (0-based) out of `total`.
fn page_file_name(index: usize, total: usize, image_url: &Url, bytes: &[u8]) -> String {
    let width = total.to_string().len().max(3);
    let ext = page_extension(image_url, bytes);
    format!("{:0width$}.{ext}", index + 1, width = width)
}

/// Fetch one page image through the source's request hook, with the
/// forced-referer redirect handling and connection retries bobo uses.
async fn fetch_page_bytes(
    source: &Source,
    client: &reqwest::Client,
    token: &CancellationToken,
    page: &gideon_aidoku::source::model::Page,
    image_url: &Url,
) -> Result<Vec<u8>> {
    // The source may add auth headers / referers to the request.
    let request = source
        .get_image_request(image_url.clone(), page.ctx.clone())
        .await?;
    let (req_url, req_headers) = (request.url().clone(), request.headers().clone());
    let response = execute_with_forced_referer(client, request).await?;
    let status = response.status();
    if !status.is_success() {
        bail!("HTTP {status} from {req_url}");
    }
    let resp_headers = response.headers().clone();
    let bytes = response.bytes().await?;

    // Sources with scrambled images post-process the raw bytes.
    if source.1.process_page_image {
        Ok(source
            .process_page_image(
                token.clone(),
                (req_url, req_headers),
                (status, resp_headers),
                bytes,
                page.ctx.clone(),
            )
            .await?)
    } else {
        Ok(bytes.to_vec())
    }
}

/// How many pages download concurrently. Three keeps a chapter download
/// pipelined without hammering CDNs (or the device's WiFi) — the WASM
/// request hooks still run one at a time behind the Source's Mutex.
const PAGE_CONCURRENCY: usize = 3;

/// Maximum redirect hops followed manually.
const MAX_REDIRECTS: usize = 10;
/// Connection-level attempts per hop (bobo: 3, linear 200ms backoff).
const CONNECT_ATTEMPTS: u32 = 3;

/// Execute `request`, following redirects by hand so the Referer the
/// source set survives every hop — image CDNs commonly 403 requests whose
/// Referer was dropped or rewritten, which is exactly what reqwest's
/// automatic redirect policy does. Connection-level errors are retried
/// (HTTP error statuses are returned to the caller, not retried). Ported
/// from bobo's `request_with_forced_referer_from_request`.
async fn execute_with_forced_referer(
    client: &reqwest::Client,
    mut request: reqwest::Request,
) -> Result<reqwest::Response> {
    use reqwest::header::{LOCATION, REFERER};

    let referer = request.headers().get(REFERER).cloned();

    for _ in 0..MAX_REDIRECTS {
        let method = request.method().clone();
        let headers = request.headers().clone();

        let mut response = None;
        let mut last_err = None;
        for attempt in 1..=CONNECT_ATTEMPTS {
            let cloned = request
                .try_clone()
                .context("request cannot be retried (streaming body)")?;
            match client.execute(cloned).await {
                Ok(resp) => {
                    response = Some(resp);
                    break;
                }
                Err(error) => {
                    last_err = Some(error);
                    if attempt < CONNECT_ATTEMPTS {
                        tokio::time::sleep(std::time::Duration::from_millis(200 * attempt as u64))
                            .await;
                    }
                }
            }
        }
        let response = match (response, last_err) {
            (Some(resp), _) => resp,
            (None, Some(error)) => return Err(error.into()),
            (None, None) => bail!("request produced neither response nor error"),
        };

        if !response.status().is_redirection() {
            return Ok(response);
        }

        let location = response
            .headers()
            .get(LOCATION)
            .context("redirect without Location header")?
            .to_str()
            .context("invalid Location header")?;
        let next_url = response.url().join(location)?;

        let mut next = client.request(method, next_url).build()?;
        let next_headers = next.headers_mut();
        for (key, value) in headers.iter() {
            if key != REFERER {
                next_headers.insert(key, value.clone());
            }
        }
        // Keep the *original* Referer across the hop.
        if let Some(ref referer) = referer {
            next_headers.insert(REFERER, referer.clone());
        }
        request = next;
    }
    bail!("too many redirects")
}

/// A self-describing placeholder page for a failed download, so the
/// chapter stays complete and the error renders on-screen in the reader
/// (mirrors bobo's `generate_error_image`).
fn error_page_png(page_no: usize, total: usize, reason: &str) -> Vec<u8> {
    use gideon_render::text::draw_text;
    use gideon_render::GrayPage;

    let (w, h) = (600u32, 800u32);
    let mut page = GrayPage::new_white(w, h);

    // 2px black border so the placeholder reads as deliberate.
    for x in 0..w {
        for y in [0, 1, h - 2, h - 1] {
            page.pixels[(y * w + x) as usize] = 0;
        }
    }
    for y in 0..h {
        for x in [0, 1, w - 2, w - 1] {
            page.pixels[(y * w + x) as usize] = 0;
        }
    }

    let margin = 40u32;
    draw_text(
        &mut page,
        margin,
        80,
        40.0,
        &format!("Page {page_no}/{total}"),
        w - 2 * margin,
        true,
    );
    draw_text(
        &mut page,
        margin,
        140,
        30.0,
        "failed to download",
        w - 2 * margin,
        false,
    );
    let mut y = 220;
    for line in wrap_text(reason, 40) {
        draw_text(&mut page, margin, y, 24.0, &line, w - 2 * margin, false);
        y += 32;
        if y > h - margin {
            break;
        }
    }

    let image = image::GrayImage::from_raw(w, h, page.pixels)
        .expect("placeholder buffer matches its dimensions");
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageLuma8(image)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .expect("encoding an in-memory PNG cannot fail");
    bytes.into_inner()
}

/// Greedy word wrap at `max_chars` per line.
fn wrap_text(text: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if !current.is_empty() && current.chars().count() + word.chars().count() + 1 > max_chars {
            lines.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The launcher script and NickelMenu config shipped inside the binary.
/// OTA updates only replace the binary, so the binary itself keeps these
/// device files current (self-heal after update / on browse startup).
const EMBEDDED_LAUNCH_SH: &str = include_str!("../../../installer/gideon-launch.sh");
const EMBEDDED_NICKELMENU: &str = include_str!("../../../installer/nickelmenu-gideon");

/// Left next to the binary when [`ensure_device_files`] replaces the
/// launcher script; `gideon-launch.sh` deletes it at every launch. Present
/// at exit = this session was started by an older launcher, whose exit path
/// is still the one that will run (see `main.rs`, `stale_launcher_exit`).
pub const LAUNCHER_STALE_MARKER: &str = ".launcher-stale";

/// Ensure the launcher script and NickelMenu entries next to `bin_dir`
/// match the versions this binary shipped with. Quietly does nothing when
/// the layout doesn't look like a device install (e.g. desktop builds).
pub fn ensure_device_files(bin_dir: &Path) -> Result<Vec<&'static str>> {
    let mut updated = Vec::new();

    // <root>/.adds/gideon/bin -> <root>/.adds
    let adds_dir = match bin_dir.parent().and_then(|p| p.parent()) {
        Some(d) if d.file_name().is_some_and(|n| n == ".adds") => d.to_path_buf(),
        _ => return Ok(updated),
    };

    let launch = bin_dir.join("gideon-launch.sh");
    if std::fs::read_to_string(&launch).ok().as_deref() != Some(EMBEDDED_LAUNCH_SH) {
        // Marker first: if the script is replaced, the shell that launched
        // this session is still running the OLD one (it reads its open
        // file, not the new one) and will run the old exit path when we
        // close. The new script deletes the marker on every launch.
        std::fs::write(bin_dir.join(LAUNCHER_STALE_MARKER), b"")?;
        write_executable(&launch, EMBEDDED_LAUNCH_SH)?;
        updated.push("gideon-launch.sh");
    }

    let nm_dir = adds_dir.join("nm");
    if nm_dir.is_dir() {
        let entry = nm_dir.join("gideon");
        if std::fs::read_to_string(&entry).ok().as_deref() != Some(EMBEDDED_NICKELMENU) {
            atomic_write(&entry, EMBEDDED_NICKELMENU)?;
            updated.push("NickelMenu entries");
        }
    }
    Ok(updated)
}

fn atomic_write(path: &Path, content: &str) -> Result<()> {
    let tmp = path.with_extension("part");
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(unix)]
fn write_executable(path: &Path, content: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    atomic_write(path, content)?;
    let mut perms = std::fs::metadata(path)?.permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms)?;
    Ok(())
}

#[cfg(not(unix))]
fn write_executable(path: &Path, content: &str) -> Result<()> {
    atomic_write(path, content)
}

#[cfg(test)]
mod download_tests {
    use super::*;
    use std::io::{Read as _, Write as _};

    #[test]
    fn error_page_is_a_decodable_image() {
        let bytes = error_page_png(
            3,
            40,
            "HTTP 403 Forbidden from https://cdn.example.com/x.jpg",
        );
        let image = image::load_from_memory(&bytes).expect("placeholder must decode");
        assert_eq!((image.width(), image.height()), (600, 800));
    }

    #[test]
    fn wrap_text_splits_long_reasons() {
        let lines = wrap_text("one two three four", 9);
        assert_eq!(lines, vec!["one two", "three", "four"]);
        assert!(wrap_text("", 10).is_empty());
        // A single oversized word still lands on its own line.
        assert_eq!(
            wrap_text("supercalifragilistic", 5),
            vec!["supercalifragilistic"]
        );
    }

    #[test]
    fn php_url_with_png_bytes_is_named_png() {
        // CDNs commonly serve pages from script URLs; the reader only
        // accepts known image extensions, so the bytes decide the name.
        let png_bytes = error_page_png(1, 1, "fixture: a real PNG");
        let url = Url::parse("https://cdn.example.com/image.php?id=3").unwrap();
        assert_eq!(page_file_name(0, 40, &url, &png_bytes), "001.png");
    }

    #[test]
    fn known_url_extension_is_kept_without_sniffing() {
        let url = Url::parse("https://cdn.example.com/p/0042.JPG").unwrap();
        // Garbage bytes: the URL extension wins, lowercased.
        assert_eq!(page_file_name(11, 250, &url, b"not an image"), "012.jpg");
        let webp = Url::parse("https://cdn.example.com/p/1.webp").unwrap();
        assert_eq!(page_file_name(0, 9, &webp, b""), "001.webp");
    }

    #[test]
    fn unsniffable_bytes_fall_back_to_jpg() {
        let url = Url::parse("https://cdn.example.com/serve?page=1").unwrap();
        assert_eq!(page_file_name(2, 10, &url, b"\x00\x01\x02"), "003.jpg");
    }

    /// Minimal blocking HTTP server: answers each connection with the next
    /// canned response and records request heads.
    fn one_shot_server(
        responses: Vec<String>,
    ) -> (std::net::SocketAddr, std::sync::mpsc::Receiver<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                    head.push(byte[0]);
                }
                let _ = tx.send(String::from_utf8_lossy(&head).into_owned());
                stream.write_all(response.as_bytes()).unwrap();
            }
        });
        (addr, rx)
    }

    #[test]
    fn forced_referer_survives_redirects() {
        let (addr, heads) = one_shot_server(vec![
            "HTTP/1.1 302 Found\r\nLocation: /image.jpg\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                .to_string(),
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 2\r\n\r\nok".to_string(),
        ]);

        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async move {
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap();
            let request = client
                .get(format!("http://{addr}/start"))
                .header("Referer", "https://manga.example.com/reader")
                .build()
                .unwrap();
            let response = execute_with_forced_referer(&client, request).await.unwrap();
            assert!(response.status().is_success());
            assert_eq!(response.bytes().await.unwrap().as_ref(), b"ok");
        });

        let first = heads.recv().unwrap();
        let second = heads.recv().unwrap();
        assert!(first.contains("GET /start"));
        assert!(second.contains("GET /image.jpg"));
        // The load-bearing assertion: the original Referer survived the hop.
        assert!(
            second
                .to_ascii_lowercase()
                .contains("referer: https://manga.example.com/reader"),
            "redirected request lost the Referer:\n{second}"
        );
    }
}

#[cfg(test)]
mod series_metadata_tests {
    use super::*;

    fn backfill_series_metadata_with(
        library: &Path,
        series: &[(String, String)],
        limit: usize,
        fetcher: &dyn Fetcher,
    ) -> usize {
        backfill_series_metadata_locked(library, series, limit, fetcher, &Mutex::new(()))
    }
    use gideon_sources::fetch::FakeFetcher;
    use std::cell::Cell;

    /// A [`FakeFetcher`] that counts requests, so a test can assert the
    /// device stayed *off* the network as well as what it got from it.
    struct CountingFetcher {
        inner: FakeFetcher,
        calls: Cell<usize>,
    }

    impl CountingFetcher {
        fn new(inner: FakeFetcher) -> Self {
            Self {
                inner,
                calls: Cell::new(0),
            }
        }
    }

    impl Fetcher for CountingFetcher {
        fn get(&self, url: &Url) -> gideon_sources::Result<Vec<u8>> {
            self.calls.set(self.calls.get() + 1);
            self.inner.get(url)
        }
    }

    fn jikan(title: &str) -> String {
        // `search_manga` builds the query with `query_pairs_mut`, which encodes
        // a space as `+` — a title of more than one word does not reach the
        // fetcher as it was typed.
        format!(
            "https://api.jikan.moe/v4/manga?q={}&limit=5",
            title.replace(' ', "+")
        )
    }

    /// Titles are unique per test: the "already tried" set is process-wide
    /// (as it is on the device, for one run of gideon).
    fn library_with(dir: &Path, series_dir: &str, meta: Option<gideon_core::SeriesMeta>) {
        let mut index = SeriesIndex::load(dir);
        index.record(
            series_dir,
            SeriesRef {
                source_id: "multi.mangadex".into(),
                source_name: "MangaDex".into(),
                manga_id: "m1".into(),
                manga_title: series_dir.to_string(),
                meta,
                ..SeriesRef::default()
            },
        );
        index.record_download(series_dir, "c1", "Chapter 1.cbz");
        index.save(dir).unwrap();
    }

    #[test]
    fn a_confident_match_is_cached_on_the_series() {
        let dir = tempfile::tempdir().unwrap();
        library_with(dir.path(), "Berserk", None);
        let fetcher = FakeFetcher::new().with(
            &jikan("Berserk"),
            r#"{"data":[{"title":"Berserk","type":"manga","score":9.47,
                        "status":"Publishing","rank":1,
                        "genres":[{"name":"Action"}]}]}"#,
        );

        cache_series_metadata_with(dir.path(), "Berserk", &fetcher);

        let series = SeriesIndex::load(dir.path())
            .get("Berserk")
            .unwrap()
            .clone();
        let meta = series.meta.expect("metadata must be cached");
        assert_eq!(meta.score, Some(9.47));
        assert_eq!(meta.status.as_deref(), Some("Publishing"));
        assert_eq!(meta.rank, Some(1));
        assert_eq!(meta.genres, vec!["Action".to_string()]);
        // The download history the entry already had is untouched.
        assert_eq!(series.downloaded.get("c1"), Some(&"Chapter 1.cbz".into()));
    }

    #[test]
    fn the_backfill_reaches_sideloads_and_old_downloads() {
        // The library rows were built around a score, a status and a genre
        // list that only ever arrived on the tail of a download — so a
        // sideloaded book (no index entry at all) and a series downloaded
        // before that code existed both showed a bare title forever.
        let dir = tempfile::tempdir().unwrap();
        // One old download with an index entry but no metadata…
        library_with(dir.path(), "Pluto", None);
        // …and one sideload, which the index has never heard of.
        let fetcher = CountingFetcher::new(
            FakeFetcher::new()
                .with(
                    &jikan("Pluto"),
                    r#"{"data":[{"title":"Pluto","type":"manga","score":8.9,
                                "status":"Finished","genres":[{"name":"Mystery"}]}]}"#,
                )
                .with(
                    &jikan("Solo Leveling"),
                    r#"{"data":[{"title":"Solo Leveling","type":"manga","score":8.2,
                                "status":"Finished","genres":[{"name":"Action"}]}]}"#,
                ),
        );

        let series = [
            ("Pluto".to_string(), "Pluto".to_string()),
            ("Solo Leveling".to_string(), "Solo Leveling".to_string()),
        ];
        let filled = backfill_series_metadata_with(dir.path(), &series, 8, &fetcher);
        assert_eq!(filled, 2);

        let index = SeriesIndex::load(dir.path());
        let old = index.get("Pluto").unwrap();
        assert_eq!(old.meta.as_ref().unwrap().score, Some(8.9));
        assert_eq!(
            old.source_name, "MangaDex",
            "backfilling metadata must not disturb where the series came from"
        );
        assert_eq!(
            old.downloaded.get("c1"),
            Some(&"Chapter 1.cbz".into()),
            "nor its download history"
        );

        let sideload = index.get("Solo Leveling").expect("sideloads get an entry");
        assert_eq!(sideload.meta.as_ref().unwrap().score, Some(8.2));
        assert_eq!(sideload.manga_title, "Solo Leveling");
        assert!(
            sideload.source_id.is_empty(),
            "a sideload has no source, and inventing one would make it look downloaded"
        );

        // Second pass: everything is cached, so it costs nothing.
        let before = fetcher.calls.get();
        assert_eq!(
            backfill_series_metadata_with(dir.path(), &series, 8, &fetcher),
            0
        );
        assert_eq!(
            fetcher.calls.get(),
            before,
            "cached metadata is never re-fetched"
        );
    }

    #[test]
    fn the_backfill_is_bounded_so_a_big_library_is_not_a_burst() {
        // Opening a library of two hundred sideloads must not become two
        // hundred requests.
        let dir = tempfile::tempdir().unwrap();
        let series: Vec<(String, String)> = (0..20)
            .map(|i| (format!("Bounded {i:02}"), format!("Bounded {i:02}")))
            .collect();
        let mut fetcher = FakeFetcher::new();
        for (dir_name, _) in &series {
            fetcher = fetcher.with(
                &jikan(dir_name),
                format!(r#"{{"data":[{{"title":"{dir_name}","type":"manga","score":7.0}}]}}"#),
            );
        }
        let fetcher = CountingFetcher::new(fetcher);

        let filled = backfill_series_metadata_with(dir.path(), &series, 3, &fetcher);
        assert_eq!(filled, 3, "only the batch limit is looked up");
        assert_eq!(
            fetcher.calls.get(),
            3,
            "and only that many requests are made"
        );
    }

    #[test]
    fn an_ambiguous_match_leaves_the_series_without_metadata() {
        let dir = tempfile::tempdir().unwrap();
        library_with(dir.path(), "Kagerou", None);
        // Fuzzy neighbours only — nothing whose title *is* the query.
        let fetcher = FakeFetcher::new().with(
            &jikan("Kagerou"),
            r#"{"data":[{"title":"Kagerou Days","type":"manga","score":7.0},
                       {"title":"Kagerou Project","type":"manga","score":6.5}]}"#,
        );

        cache_series_metadata_with(dir.path(), "Kagerou", &fetcher);

        // A wrong series' score would be worse than none at all.
        assert_eq!(
            SeriesIndex::load(dir.path()).get("Kagerou").unwrap().meta,
            None
        );
    }

    #[test]
    fn a_failed_lookup_leaves_the_download_intact() {
        let dir = tempfile::tempdir().unwrap();
        library_with(dir.path(), "Vinland Saga", None);
        // Nothing canned: every request fails, as it does offline.
        cache_series_metadata_with(dir.path(), "Vinland Saga", &FakeFetcher::new());

        let series = SeriesIndex::load(dir.path())
            .get("Vinland Saga")
            .unwrap()
            .clone();
        assert_eq!(series.meta, None);
        assert_eq!(series.source_name, "MangaDex");
        assert_eq!(series.downloaded.get("c1"), Some(&"Chapter 1.cbz".into()));
    }

    #[test]
    fn fresh_metadata_is_never_looked_up_again_but_stale_metadata_refreshes() {
        // Metadata is stored beside the manga and trusted for a fortnight:
        // a score and a genre list do not move, and re-fetching them every
        // time the library opens is a burst of requests for nothing.
        let dir = tempfile::tempdir().unwrap();
        // Fresh means it also carries the MyAnimeList id progress sync keys
        // by; metadata cached before the id was recorded refreshes once.
        let cached = gideon_core::SeriesMeta {
            score: Some(8.5),
            fetched_at: Some(now_unix()),
            mal_id: Some(1),
            ..gideon_core::SeriesMeta::default()
        };
        library_with(dir.path(), "Vagabond", Some(cached.clone()));
        let fetcher = CountingFetcher::new(FakeFetcher::new().with(
            &jikan("Vagabond"),
            r#"{"data":[{"title":"Vagabond","type":"manga","score":9.2}]}"#,
        ));

        cache_series_metadata_with(dir.path(), "Vagabond", &fetcher);

        assert_eq!(fetcher.calls.get(), 0, "fresh metadata must not hit MAL");
        assert_eq!(
            SeriesIndex::load(dir.path()).get("Vagabond").unwrap().meta,
            Some(cached)
        );

        // Past the cadence, it is re-checked once — which is how a new
        // chapter count or a score that slid after a bad ending arrives.
        let stale = gideon_core::SeriesMeta {
            score: Some(8.5),
            fetched_at: Some(now_unix().saturating_sub(METADATA_MAX_AGE + 1)),
            ..gideon_core::SeriesMeta::default()
        };
        library_with(dir.path(), "Vagabond Stale", Some(stale));
        let fetcher = CountingFetcher::new(FakeFetcher::new().with(
            &jikan("Vagabond Stale"),
            r#"{"data":[{"title":"Vagabond Stale","type":"manga","score":9.2}]}"#,
        ));

        cache_series_metadata_with(dir.path(), "Vagabond Stale", &fetcher);

        assert_eq!(fetcher.calls.get(), 1, "stale metadata is re-checked");
        let refreshed = SeriesIndex::load(dir.path())
            .get("Vagabond Stale")
            .unwrap()
            .meta
            .clone()
            .unwrap();
        assert_eq!(refreshed.score, Some(9.2), "the newer score is kept");
        assert!(
            !refreshed.is_stale(now_unix(), METADATA_MAX_AGE),
            "and the refresh restamps it, so the next open costs nothing"
        );
    }

    #[test]
    fn an_unmatched_series_is_not_retried_for_the_rest_of_the_run() {
        let dir = tempfile::tempdir().unwrap();
        library_with(dir.path(), "Doujin Only", None);
        let fetcher =
            CountingFetcher::new(FakeFetcher::new().with(&jikan("Doujin+Only"), r#"{"data":[]}"#));

        cache_series_metadata_with(dir.path(), "Doujin Only", &fetcher);
        assert_eq!(fetcher.calls.get(), 1);

        // A second chapter download must not pay for the same miss again.
        cache_series_metadata_with(dir.path(), "Doujin Only", &fetcher);
        assert_eq!(fetcher.calls.get(), 1);
    }

    /// Stands in for the download worker recording another chapter of the
    /// same series while the metadata request is in flight.
    struct ConcurrentDownloadFetcher<'a> {
        inner: FakeFetcher,
        library: &'a Path,
        series_dir: &'a str,
        guard: &'a std::sync::Mutex<()>,
        guard_was_free: Cell<bool>,
    }

    impl Fetcher for ConcurrentDownloadFetcher<'_> {
        fn get(&self, url: &Url) -> gideon_sources::Result<Vec<u8>> {
            // The index guard serializes every download's bookkeeping, so the
            // lookup must never hold it across a request.
            if let Ok(_g) = self.guard.try_lock() {
                self.guard_was_free.set(true);
                let mut index = SeriesIndex::load(self.library);
                index.record_download(self.series_dir, "c2", "Chapter 2.cbz");
                index.save(self.library).unwrap();
            }
            self.inner.get(url)
        }
    }

    #[test]
    fn a_lookup_never_clobbers_a_chapter_recorded_while_it_ran() {
        // Metadata now runs beside the download worker rather than in front
        // of it, so a chapter can land between the lookup loading the index
        // and saving it. Saving the stale copy would forget that chapter.
        let dir = tempfile::tempdir().unwrap();
        library_with(dir.path(), "Monster Concurrent", None);
        let guard = std::sync::Mutex::new(());
        let fetcher = ConcurrentDownloadFetcher {
            inner: FakeFetcher::new().with(
                &jikan("Monster Concurrent"),
                r#"{"data":[{"title":"Monster Concurrent","type":"manga","score":9.1}]}"#,
            ),
            library: dir.path(),
            series_dir: "Monster Concurrent",
            guard: &guard,
            guard_was_free: Cell::new(false),
        };

        cache_series_metadata_locked(dir.path(), "Monster Concurrent", &fetcher, &guard);

        assert!(
            fetcher.guard_was_free.get(),
            "the index guard is free while the request is in flight"
        );
        let series = SeriesIndex::load(dir.path())
            .get("Monster Concurrent")
            .unwrap()
            .clone();
        assert_eq!(series.meta.and_then(|m| m.score), Some(9.1));
        assert_eq!(series.downloaded.get("c1"), Some(&"Chapter 1.cbz".into()));
        assert_eq!(
            series.downloaded.get("c2"),
            Some(&"Chapter 2.cbz".into()),
            "the chapter recorded during the lookup survives it"
        );
    }

    #[test]
    fn the_metadata_fetcher_is_best_effort() {
        // MyAnimeList being down or blackholed must cost seconds, not the
        // minute and a half a default ureq agent can spend on it.
        assert_eq!(
            metadata_fetcher().policy(),
            gideon_sources::FetchPolicy::BEST_EFFORT
        );
    }

    #[test]
    fn an_unrecorded_series_is_a_quiet_noop() {
        let dir = tempfile::tempdir().unwrap();
        let fetcher = CountingFetcher::new(FakeFetcher::new());
        cache_series_metadata_with(dir.path(), "Sideloaded", &fetcher);
        assert_eq!(fetcher.calls.get(), 0);
    }
}

#[cfg(test)]
mod installed_sources_tests {
    use super::*;
    use std::io::Write as _;

    fn write_aix(data_dir: &Path, file: &str, manifest: &str) {
        let dir = data_dir.join("sources");
        std::fs::create_dir_all(&dir).unwrap();
        let f = std::fs::File::create(dir.join(file)).unwrap();
        let mut zip = zip::ZipWriter::new(f);
        zip.start_file(
            "Payload/source.json",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(manifest.as_bytes()).unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn listing_reads_the_manifest_without_the_wasm_runtime() {
        let dir = tempfile::tempdir().unwrap();
        // No WASM payload at all: the identity must come straight from the
        // zipped manifest — a full Source load would fail here.
        write_aix(
            dir.path(),
            "en.demo.aix",
            r#"{"info":{"id":"en.demo","name":"Demo","lang":"en","version":1}}"#,
        );
        let sources = installed_sources(dir.path()).unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].id, "en.demo");
        assert_eq!(sources[0].name, "Demo");
        assert!(!sources[0].broken);
    }

    #[test]
    fn unparseable_sources_are_still_marked_broken() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("sources")).unwrap();
        std::fs::write(dir.path().join("sources/en.junk.aix"), b"not a zip").unwrap();
        let sources = installed_sources(dir.path()).unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].id, "en.junk");
        assert!(sources[0].broken);
        assert!(sources[0].name.contains("broken"));
    }
}

#[cfg(test)]
mod device_files_tests {
    use super::*;

    fn fake_device(root: &Path) -> PathBuf {
        let bin = root.join(".adds/gideon/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(root.join(".adds/nm")).unwrap();
        bin
    }

    #[test]
    fn installs_launcher_and_menu_when_missing_or_stale() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake_device(dir.path());

        let updated = ensure_device_files(&bin).unwrap();
        assert_eq!(updated, vec!["gideon-launch.sh", "NickelMenu entries"]);
        let launch = bin.join("gideon-launch.sh");
        assert_eq!(
            std::fs::read_to_string(&launch).unwrap(),
            EMBEDDED_LAUNCH_SH
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&launch).unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0o111);
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".adds/nm/gideon")).unwrap(),
            EMBEDDED_NICKELMENU
        );

        // Replacing the script marks the running launcher as stale.
        assert!(bin.join(LAUNCHER_STALE_MARKER).exists());

        // Up to date: second run is a no-op and leaves no new marker.
        std::fs::remove_file(bin.join(LAUNCHER_STALE_MARKER)).unwrap();
        assert!(ensure_device_files(&bin).unwrap().is_empty());
        assert!(!bin.join(LAUNCHER_STALE_MARKER).exists());

        // Stale menu gets healed.
        std::fs::write(dir.path().join(".adds/nm/gideon"), "old entry").unwrap();
        assert_eq!(
            ensure_device_files(&bin).unwrap(),
            vec!["NickelMenu entries"]
        );
    }

    #[test]
    fn non_device_layout_is_a_quiet_noop() {
        let dir = tempfile::tempdir().unwrap();
        let updated = ensure_device_files(dir.path()).unwrap();
        assert!(updated.is_empty());
        assert!(!dir.path().join("gideon-launch.sh").exists());
    }

    #[test]
    fn embedded_menu_launches_browse_ui() {
        assert!(EMBEDDED_NICKELMENU.contains("gideon-launch.sh"));
        assert!(EMBEDDED_LAUNCH_SH.contains("browse"));
    }

    #[test]
    fn launcher_clears_the_stale_marker_before_starting_gideon() {
        let clear = EMBEDDED_LAUNCH_SH
            .find(&format!(
                "rm -f /mnt/onboard/.adds/gideon/bin/{LAUNCHER_STALE_MARKER}"
            ))
            .expect("the launcher must delete the stale-launcher marker");
        let run = EMBEDDED_LAUNCH_SH
            .find("/mnt/onboard/.adds/gideon/bin/gideon browse")
            .unwrap();
        assert!(clear < run, "marker must be cleared before gideon runs");
    }
}
