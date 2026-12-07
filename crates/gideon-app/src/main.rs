//! gideon — a manga e-reader for Kobo devices.
//!
//! v0 exposes the core pipeline through a CLI:
//!
//! * `gideon info <file.cbz>` — show metadata and page listing
//! * `gideon render <file.cbz> -p 3 -o page.png` — render a page like the
//!   device would (scaled, grayscale, dithered) and save it as PNG
//! * `gideon library <dir>` — scan a library and show reading progress
//! * `gideon sources [--add-list URL]` — list manga sources available from
//!   the configured (GitHub-hosted) source lists
//! * `gideon read <file.cbz>` — read on the device framebuffer (Kobo
//!   builds) or interactively in the terminal (desktop builds)
//! * `gideon browse` — the touch UI: on the Kobo panel (`kobo` feature), in
//!   a macOS window (`desktop` feature), or headless with `--screenshot`

// Like `ui`, the MyAnimeList client is only reachable from the on-device
// browse UI, so it looks dead in non-kobo builds (still exercised by tests).
#[cfg_attr(not(feature = "kobo"), allow(dead_code))]
mod mal;
// The macOS window backend for `browse` (fast UI iteration; exercises none
// of the Kobo device paths).
#[cfg(all(feature = "desktop", target_os = "macos"))]
mod desktop;
// `browse --script`: drive the desktop build from a script (e2e checks).
#[cfg(all(feature = "desktop", target_os = "macos"))]
mod desktop_script;
#[cfg(any(test, feature = "desktop"))]
mod import;
mod manga;
mod reader;
// Reading-progress sync wiring (gideon-sync bridge). Exercised by tests and the
// device UI; unused symbols in non-kobo builds are fine.
#[cfg_attr(not(feature = "kobo"), allow(dead_code))]
mod sync;
// Outside device (`kobo`) builds, only the headless screenshot path of the
// UI is reachable from the binary; the rest is exercised by unit tests.
#[cfg_attr(not(feature = "kobo"), allow(dead_code))]
mod ui;

use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use url::Url;

use gideon_core::{CbzDocument, Library, ProgressStore};
use gideon_render::{render_page, FitMode, RenderOptions};
use gideon_sources::{SourceLists, UreqFetcher};

use reader::Reader;

#[derive(Parser)]
#[command(name = "gideon", version, about = "A manga e-reader for Kobo devices")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show metadata and pages of a CBZ file.
    Info { path: PathBuf },

    /// Render a page to a PNG, exactly as the e-ink pipeline would.
    Render {
        path: PathBuf,
        /// Page number (1-based).
        #[arg(short, long, default_value_t = 1)]
        page: usize,
        /// Output PNG path.
        #[arg(short, long, default_value = "page.png")]
        out: PathBuf,
        /// Target screen width (Kobo Clara HD default).
        #[arg(long, default_value_t = 1072)]
        width: u32,
        /// Target screen height.
        #[arg(long, default_value_t = 1448)]
        height: u32,
        /// Disable e-ink dithering.
        #[arg(long)]
        no_dither: bool,
    },

    /// Scan a library directory for CBZ files and show progress.
    Library { dir: PathBuf },

    /// Show or fix which MyAnimeList entry a library series syncs its
    /// reading progress with. `id` is a MAL manga id to pin, `none` to keep
    /// the series off MyAnimeList, or `auto` to go back to the automatic
    /// title match. Without `id`, prints every series' current link.
    MalLink {
        /// The profile's library directory (e.g. /mnt/onboard/gideon).
        library: PathBuf,
        /// The series directory name under the library.
        series: Option<String>,
        id: Option<String>,
    },

    /// List the books (EPUB/PDF) on the shelf the Library's Books tab shows.
    Books {
        /// The Books folder (/mnt/onboard/Books on a Kobo).
        dir: PathBuf,
    },

    /// Show what gideon's reader makes of an EPUB: its chapters and the
    /// opening lines of each.
    Book { path: PathBuf },

    /// List manga sources available from configured source lists.
    Sources {
        /// Additional source list URLs (on top of the preinstalled ones).
        #[arg(long = "add-list")]
        add_lists: Vec<Url>,
        /// Skip the preinstalled default lists.
        #[arg(long)]
        no_defaults: bool,
    },

    /// Render the library as a cover grid (the library cover view),
    /// saved as a PNG on desktop builds.
    Shelf {
        dir: PathBuf,
        /// Output PNG path.
        #[arg(short, long, default_value = "shelf.png")]
        out: PathBuf,
        /// Number of columns.
        #[arg(long, default_value_t = 3)]
        cols: u32,
        /// Target screen width (Kobo Clara HD default).
        #[arg(long, default_value_t = 1072)]
        width: u32,
        /// Target screen height.
        #[arg(long, default_value_t = 1448)]
        height: u32,
    },

    /// Manage installed manga sources (the WASM programs from the source list).
    #[command(subcommand)]
    Source(SourceCommand),

    /// Search, browse and download manga through an installed source.
    #[command(subcommand)]
    Manga(MangaCommand),

    /// Check for (and install) gideon updates from GitHub releases.
    Update {
        /// Only check and report; don't download or install.
        #[arg(long)]
        check: bool,
        /// Allow installing a major version bump (off by default, like bobo).
        #[arg(long)]
        major: bool,
    },

    /// Browse the library and manga sources on the device's touch screen
    /// (or, in `desktop` builds, in a window with the mouse as the finger).
    Browse {
        /// Library directory. Default: /mnt/onboard/Manga; desktop builds:
        /// GIDEON_LIBRARY, else the folder used last, else ~/Documents/Manga
        /// if it exists, else ~/Documents/gideon/Manga (created).
        #[arg(long)]
        library: Option<PathBuf>,
        /// Render a screen to a PNG and exit (headless desktop
        /// verification; no device needed).
        #[arg(long)]
        screenshot: Option<PathBuf>,
        /// Which screen `--screenshot` renders: today, library, books, or
        /// reader (the first EPUB on the shelf, open at its first page).
        /// Default: library (desktop builds: the app's own landing screen).
        #[arg(long)]
        screen: Option<String>,
        #[command(flatten)]
        desktop: DesktopArgs,
    },

    /// Open a CBZ for reading.
    Read {
        path: PathBuf,
        /// Progress file (defaults to .gideon/progress.json next to the file).
        #[arg(long)]
        progress_file: Option<PathBuf>,
    },
}

#[cfg(all(feature = "desktop", target_os = "macos"))]
use desktop::DesktopArgs;

/// `browse` without `--library`: the Kobo's library folder, or on the
/// desktop the resolved (and, the first time, created) one.
fn default_browse_library() -> Result<PathBuf> {
    #[cfg(all(feature = "desktop", target_os = "macos", not(feature = "kobo")))]
    return desktop::default_library();
    #[cfg(not(all(feature = "desktop", target_os = "macos", not(feature = "kobo"))))]
    Ok(PathBuf::from("/mnt/onboard/Manga"))
}

/// Desktop-window options; none outside `desktop` builds on macOS.
#[cfg(not(all(feature = "desktop", target_os = "macos")))]
#[derive(clap::Args, Debug, Clone)]
struct DesktopArgs {}

#[derive(Subcommand)]
enum SourceCommand {
    /// Download and install a source from the configured source lists.
    Install { source_id: String },
    /// List installed sources.
    Installed,
    /// Remove an installed source (downloaded chapters and reading
    /// progress stay in the library). On the device this is also available
    /// by long-pressing a source on the Sources screen.
    Remove { source_id: String },
}

#[derive(Subcommand)]
enum MangaCommand {
    /// Search for manga. With --source, searches that one source; without
    /// it, searches every installed source and merges the results.
    Search {
        #[arg(short, long)]
        source: Option<String>,
        /// Also try not-yet-installed sources from your lists, keeping any
        /// that match. Ignored when --source is given.
        #[arg(long)]
        widen: bool,
        query: String,
    },
    /// List chapters of a manga.
    Chapters {
        #[arg(short, long)]
        source: String,
        manga_id: String,
    },
    /// Download a chapter into the library as a CBZ.
    Download {
        #[arg(short, long)]
        source: String,
        manga_id: String,
        chapter_id: String,
        /// Library directory to save into.
        #[arg(short, long, default_value = "/mnt/onboard/Manga")]
        library: PathBuf,
    },
}

fn main() -> Result<()> {
    // Opened as gideon.app: log to a file. With no arguments (a Finder
    // launch, or the desktop binary run bare) browse the user's library in a
    // window. With arguments the CLI is as usual.
    #[cfg(all(feature = "desktop", target_os = "macos", not(feature = "kobo")))]
    {
        if desktop::in_app_bundle() {
            desktop::log_to_file();
        }
        if desktop::user_args().is_empty() {
            return desktop::app_main();
        }
    }
    let cli = Cli::parse();
    match cli.command {
        Command::Info { path } => cmd_info(path),
        Command::Render {
            path,
            page,
            out,
            width,
            height,
            no_dither,
        } => cmd_render(path, page, out, width, height, !no_dither),
        Command::Library { dir } => cmd_library(dir),
        Command::MalLink {
            library,
            series,
            id,
        } => cmd_mal_link(library, series, id),
        Command::Sources {
            add_lists,
            no_defaults,
        } => cmd_sources(add_lists, no_defaults),
        Command::Shelf {
            dir,
            out,
            cols,
            width,
            height,
        } => cmd_shelf(dir, out, cols, width, height),
        Command::Source(cmd) => match cmd {
            SourceCommand::Install { source_id } => {
                manga::cmd_source_install(&data_dir(), &source_id)
            }
            SourceCommand::Installed => manga::cmd_source_installed(&data_dir()),
            SourceCommand::Remove { source_id } => {
                manga::cmd_source_remove(&data_dir(), &source_id)
            }
        },
        Command::Manga(cmd) => match cmd {
            MangaCommand::Search {
                source,
                widen,
                query,
            } => manga::cmd_manga_search(&data_dir(), source.as_deref(), &query, widen),
            MangaCommand::Chapters { source, manga_id } => {
                manga::cmd_manga_chapters(&data_dir(), &source, &manga_id)
            }
            MangaCommand::Download {
                source,
                manga_id,
                chapter_id,
                library,
            } => manga::cmd_manga_download(&data_dir(), &source, &manga_id, &chapter_id, &library),
        },
        Command::Update { check, major } => cmd_update(check, major),
        Command::Books { dir } => cmd_books(dir),
        Command::Book { path } => cmd_book(path),
        Command::Browse {
            library,
            screenshot,
            screen,
            desktop,
        } => {
            let library = match library {
                Some(library) => library,
                None => default_browse_library()?,
            };
            cmd_browse(library, screenshot, screen.as_deref(), desktop)
        }
        Command::Read {
            path,
            progress_file,
        } => cmd_read(path, progress_file),
    }
}

fn cmd_info(path: PathBuf) -> Result<()> {
    let doc = CbzDocument::open(&path)?;
    println!("Title:  {}", doc.title());
    println!("Pages:  {}", doc.page_count());
    if let Some(info) = doc.comic_info() {
        if let Some(series) = &info.series {
            println!("Series: {series}");
        }
        if let Some(number) = &info.number {
            println!("Number: {number}");
        }
        if let Some(writer) = &info.writer {
            println!("Writer: {writer}");
        }
    }
    println!();
    for (i, name) in doc.page_names().iter().enumerate() {
        println!("{:>5}  {name}", i + 1);
    }
    Ok(())
}

fn cmd_render(
    path: PathBuf,
    page: usize,
    out: PathBuf,
    width: u32,
    height: u32,
    dither: bool,
) -> Result<()> {
    let mut doc = CbzDocument::open(&path)?;
    if page == 0 || page > doc.page_count() {
        bail!(
            "page {page} out of range (document has {} pages)",
            doc.page_count()
        );
    }

    let image = doc.decode_page(page - 1)?;
    let opts = RenderOptions {
        screen_width: width,
        screen_height: height,
        fit: FitMode::Contain,
        dither,
        rotate_wide_spreads: false,
    };
    let rendered = render_page(&image, &opts);
    let (width, height) = (rendered.width(), rendered.height());

    // Color pages save as RGB (what a Kaleido panel would show); B/W
    // pages stay grayscale, exactly as before.
    match rendered {
        gideon_render::PageBuf::Gray(page) => {
            image::GrayImage::from_raw(page.width, page.height, page.pixels)
                .context("rendered page buffer has unexpected size")?
                .save(&out)?;
        }
        gideon_render::PageBuf::Rgb(page) => {
            image::RgbImage::from_raw(page.width, page.height, page.pixels)
                .context("rendered page buffer has unexpected size")?
                .save(&out)?;
        }
    }
    println!(
        "Rendered page {page}/{} of '{}' to {} ({width}x{height})",
        doc.page_count(),
        doc.title(),
        out.display(),
    );
    Ok(())
}

fn cmd_library(dir: PathBuf) -> Result<()> {
    // First boot on a device: the library folder may not exist yet. Create
    // it instead of erroring — the NickelMenu launcher points here before
    // the user has copied any manga over.
    if !dir.exists() {
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("couldn't create library directory {}", dir.display()))?;
        println!(
            "Library initialized at {}.\nCopy .cbz files there and open gideon again.",
            dir.display()
        );
        return Ok(());
    }

    let library = Library::new(&dir);
    let entries = library.scan()?;
    if entries.is_empty() {
        println!(
            "No CBZ files found under {}.\nCopy .cbz files there and open gideon again.",
            dir.display()
        );
        return Ok(());
    }

    // Initialize the progress store on first scan so `gideon read` can find
    // the library root by walking up from a document.
    let store_path = progress_path(&dir);
    let store = ProgressStore::load(&store_path)?;
    if !store_path.exists() {
        store.save(&store_path)?;
    }
    println!("{} document(s) in {}\n", entries.len(), dir.display());
    for entry in entries {
        match store.get(&entry.relative_path) {
            Some(p) if p.is_finished() => {
                println!("  [done ] {}", entry.relative_path);
            }
            Some(p) => {
                println!(
                    "  [{:>4.0}%] {} (page {}/{})",
                    p.percent(),
                    entry.relative_path,
                    p.current_page + 1,
                    p.total_pages
                );
            }
            None => println!("  [ new ] {}", entry.relative_path),
        }
    }
    Ok(())
}

fn cmd_books(dir: PathBuf) -> Result<()> {
    let books = gideon_core::books::scan(&dir)
        .with_context(|| format!("couldn't read the Books folder {}", dir.display()))?;
    if books.is_empty() {
        println!("No books in {}.", dir.display());
        return Ok(());
    }
    println!("{} book(s) in {}\n", books.len(), dir.display());
    for book in books {
        println!(
            "  [{:>4}] {} ({})",
            book.format,
            book.label(),
            book.relative_path
        );
    }
    Ok(())
}

fn cmd_book(path: PathBuf) -> Result<()> {
    use std::io::Write as _;

    let text = gideon_core::epub::load(&path)
        .with_context(|| format!("couldn't open {}", path.display()))?;
    let pictures = text
        .chapters
        .iter()
        .flat_map(|c| c.blocks.iter())
        .filter(|b| matches!(b, gideon_core::BookBlock::Image(_)))
        .count();
    let mut out = String::new();
    out.push_str(&format!(
        "{} — {}\n",
        text.title.as_deref().unwrap_or("(untitled)"),
        text.author.as_deref().unwrap_or("(unknown author)")
    ));
    out.push_str(&format!(
        "{} chapter(s), {} paragraph(s), {} picture(s), {} contents entr{}\n\n",
        text.chapters.len(),
        text.block_count() - pictures,
        pictures,
        text.toc.len(),
        if text.toc.len() == 1 { "y" } else { "ies" }
    ));
    for (i, chapter) in text.chapters.iter().enumerate() {
        out.push_str(&format!(
            "  {:>3}. {} ({} paragraphs)\n",
            i + 1,
            chapter.title.as_deref().unwrap_or("(no heading)"),
            chapter.blocks.len()
        ));
        if let Some(first) = chapter.blocks.iter().find_map(|b| match b {
            gideon_core::BookBlock::Paragraph(p) => Some(p.text()),
            _ => None,
        }) {
            let preview: String = first.chars().take(72).collect();
            out.push_str(&format!("       {preview}\n"));
        }
    }
    // A closed pipe (`| head`) is not an error worth a panic.
    let _ = std::io::stdout().write_all(out.as_bytes());
    Ok(())
}

fn cmd_sources(add_lists: Vec<Url>, no_defaults: bool) -> Result<()> {
    let mut lists = if no_defaults {
        SourceLists::new(Vec::new())
    } else {
        SourceLists::default()
    };
    // Source lists configured in settings.json are always included.
    let settings = gideon_core::Settings::load(&data_dir())?;
    for raw in &settings.source_lists {
        match Url::parse(raw) {
            Ok(url) => lists.add(url),
            Err(e) => eprintln!("warning: ignoring invalid source list '{raw}' in settings: {e}"),
        }
    }
    for url in add_lists {
        lists.add(url);
    }
    if lists.urls().is_empty() {
        bail!("no source lists configured");
    }

    println!("Fetching {} source list(s)...", lists.urls().len());
    let fetcher = UreqFetcher::new();
    let sources = lists.available_sources(&fetcher)?;

    println!("{} source(s) available:\n", sources.len());
    for source in sources {
        let lang = source.primary_language().unwrap_or("?");
        let origin = source.origin.as_deref().unwrap_or("?");
        println!(
            "  {:<30} [{}] v{} — {} (from {})",
            source.name, lang, source.version, source.id, origin
        );
    }
    Ok(())
}

fn progress_path(library_dir: &std::path::Path) -> PathBuf {
    library_dir.join(".gideon").join("progress.json")
}

/// Reader fit mode and rotation from settings.json. Lenient end to end: a
/// missing or unreadable settings file means the defaults (Contain, 0°) —
/// the reader must always come up.
fn reader_settings() -> (FitMode, u32) {
    let settings = gideon_core::Settings::load(&data_dir()).unwrap_or_default();
    (
        FitMode::from_setting(&settings.reader_fit),
        settings.reader_rotation,
    )
}

/// Data directory holding settings.json: $GIDEON_DATA_DIR if set (the Kobo
/// install uses .adds/gideon/data), otherwise ~/.config/gideon — or, in the
/// macOS desktop build, ~/Library/Application Support/gideon.
fn data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("GIDEON_DATA_DIR") {
        return PathBuf::from(dir);
    }
    #[cfg(all(feature = "desktop", target_os = "macos"))]
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("gideon");
    }
    std::env::var("HOME")
        .map(|home| PathBuf::from(home).join(".config").join("gideon"))
        .unwrap_or_else(|_| PathBuf::from(".gideon-data"))
}

fn cmd_shelf(dir: PathBuf, out: PathBuf, cols: u32, width: u32, height: u32) -> Result<()> {
    use gideon_render::shelf::{compose_shelf, ShelfEntry, ShelfLayout};

    let library = Library::new(&dir);
    let scanned = library.scan()?;
    if scanned.is_empty() {
        bail!("no CBZ files found under {}", dir.display());
    }
    let store = ProgressStore::load(&progress_path(&dir))?;

    let layout = ShelfLayout::new(width, height, cols);
    let mut entries = Vec::new();
    for entry in scanned.iter().take(layout.capacity()) {
        let mut doc = CbzDocument::open(&entry.path)?;
        let cover = doc.decode_page(0)?;
        let progress = store.get(&entry.relative_path).map(|p| {
            if p.total_pages == 0 {
                0.0
            } else {
                (p.current_page + 1) as f32 / p.total_pages as f32
            }
        });
        entries.push(ShelfEntry {
            cover,
            title: entry
                .relative_path
                .rsplit('/')
                .next()
                .unwrap_or(&entry.relative_path)
                .trim_end_matches(".cbz")
                .to_string(),
            progress,
        });
    }

    let page = compose_shelf(&entries, &layout);
    let gray = image::GrayImage::from_raw(page.width, page.height, page.pixels)
        .context("shelf buffer has unexpected size")?;
    gray.save(&out)?;
    println!(
        "Rendered shelf with {} cover(s) ({} visible max) to {}",
        entries.len(),
        layout.capacity(),
        out.display()
    );
    Ok(())
}

fn cmd_update(check_only: bool, allow_major: bool) -> Result<()> {
    use gideon_sources::update;

    let repo = std::env::var("GIDEON_UPDATE_REPO")
        .unwrap_or_else(|_| update::DEFAULT_UPDATE_REPO.to_string());
    let current = env!("CARGO_PKG_VERSION");
    println!("Current version: {current}");

    // OTA only replaces the binary; make sure the launcher script and
    // NickelMenu entries match the ones this binary shipped with. Runs on
    // every update invocation so the first check after an OTA heals them.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bin_dir) = exe.parent() {
            match manga::ensure_device_files(bin_dir) {
                Ok(refreshed) => {
                    for item in refreshed {
                        println!("Refreshed {item}.");
                    }
                }
                Err(e) => eprintln!("warning: couldn't refresh device files: {e}"),
            }
        }
    }
    println!("Checking {repo} for updates...");

    let fetcher = UreqFetcher::new();

    // Primary: enumerate the release list and take the highest version, so a
    // stale/cached GitHub "latest" pointer can't hide a newer release.
    // Fallbacks: the latest-release VERSION asset (no API, no rate limits),
    // then the latest-release API, the way bobo checks.
    let base = update::release_base();
    let release = match update::check_update_via_list(&fetcher, &repo, current) {
        Ok(release) => release,
        Err(list_err) => match update::check_update_via_assets(&fetcher, &base, &repo, current) {
            Ok(release) => release,
            Err(assets_err) => match update::check_update(&fetcher, &repo, current) {
                Ok(release) => release,
                Err(api_err) => bail!(
                    "couldn't check releases for {repo}.\n\
                     - release list failed: {list_err}\n\
                     - asset check failed: {assets_err}\n\
                     - API check failed: {api_err}\n\
                     If the repository is private, OTA updates need a public repo \
                     or a GIDEON_GITHUB_TOKEN environment variable."
                ),
            },
        },
    };

    let Some(release) = release else {
        println!("Already up to date.");
        return Ok(());
    };

    println!("Update available: {} -> {}", current, release.version);
    if let Some(notes) = &release.notes {
        println!("\n{notes}\n");
    }
    if check_only {
        println!("Run `gideon update` to install it.");
        return Ok(());
    }
    if !update::is_auto_installable(current, &release.version) && !allow_major {
        bail!(
            "{} is a major version bump from {} — review the release notes and \
             re-run with --major to install it.",
            release.version,
            current
        );
    }

    let exe = std::env::current_exe()?;
    let bin_dir = exe
        .parent()
        .context("can't determine the binary's directory")?;
    println!("Downloading {}...", release.asset_url);
    update::stage_update(&fetcher, &release, bin_dir)?;
    if update::apply_staged(bin_dir)? {
        println!(
            "Updated to {}. Restart gideon to run the new version (previous binary kept as gideon.old).",
            release.version
        );
    }
    Ok(())
}

/// Render one browse screen headlessly to a PNG (desktop builds and CI
/// smoke tests).
#[cfg_attr(all(feature = "desktop", target_os = "macos"), allow(dead_code))]
fn browse_screenshot(library: PathBuf, out: PathBuf, screen: Option<&str>) -> Result<()> {
    use gideon_device::{Display as _, FakeInput, MemoryDisplay};

    let screen = screen.unwrap_or("library");
    let start = parse_start_screen(screen)?;

    let display = MemoryDisplay::new(1072, 1448);
    let input = FakeInput::new(Vec::new());
    let gateway = ui::AidokuGateway::new(data_dir());
    let settings = gideon_core::Settings::load(&data_dir()).unwrap_or_default();
    // The settings dir too, so a screenshot shows the views the device's
    // settings pick (the Library's shelf or list, the reader's typography).
    let mut app = ui::UiApp::new(display, input, gateway, library.clone())
        .with_books_dir(ui::books_dir_for(&library))
        .with_profile(&settings.active_profile)
        .with_settings_dir(data_dir())
        .with_start(start);
    app.render_once()?;

    let display = app.display();
    let gray =
        image::GrayImage::from_raw(display.width(), display.height(), display.buffer.clone())
            .context("screen buffer has unexpected size")?;
    gray.save(&out)?;
    println!("Rendered the {screen} screen to {}", out.display());
    Ok(())
}

/// The `browse --screen` names.
fn parse_start_screen(screen: &str) -> Result<ui::StartScreen> {
    Ok(match screen {
        "today" => ui::StartScreen::Today,
        "library" | "manga" => ui::StartScreen::Library,
        "books" => ui::StartScreen::Books,
        "reader" => ui::StartScreen::Reader,
        other => {
            anyhow::bail!("unknown screen {other:?}: expected today, library, books or reader")
        }
    })
}

#[cfg(feature = "kobo")]
fn cmd_browse(
    library: PathBuf,
    screenshot: Option<PathBuf>,
    screen: Option<&str>,
    _desktop: DesktopArgs,
) -> Result<()> {
    use gideon_device::kobo::KoboDisplay;
    use gideon_device::kobo_input::KoboTouch;
    use gideon_device::{Display as _, TouchTransform};

    if let Some(out) = screenshot {
        return browse_screenshot(library, out, screen);
    }

    // Capture the executable path FIRST, before anything else can run: an
    // in-session OTA update replaces the binary on disk, after which
    // /proc/self/exe (what current_exe() reads) ends in " (deleted)" and
    // exec'ing it fails. The path captured now stays valid — the update
    // writes the new binary to the same place.
    let restart_exe = std::env::current_exe().ok().map(sanitize_exe_path);

    // OTA updates only replace the binary: self-heal the launcher script
    // and NickelMenu entries on every browse startup, best-effort — the UI
    // must come up regardless.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bin_dir) = exe.parent() {
            if let Err(e) = manga::ensure_device_files(bin_dir) {
                eprintln!("gideon: couldn't refresh device files: {e:#}");
            }
        }
    }

    let mut display = KoboDisplay::open()
        .context("failed to open the e-ink framebuffer — are you running on a Kobo device?")?;
    let (width, height) = (display.width(), display.height());

    // The touch transform must follow the rotation the framebuffer actually
    // SETTLED on: a kernel that refuses our upright normalization leaves
    // the panel rotated, and taps must rotate with it. An explicit
    // GIDEON_TOUCH_TRANSFORM stays absolute (no delta applied).
    let transform = match std::env::var("GIDEON_TOUCH_TRANSFORM")
        .ok()
        .and_then(|raw| raw.parse::<TouchTransform>().ok())
    {
        Some(absolute) => absolute,
        None => {
            let delta = (display.rotation() + 4 - display.upright_rotation()) % 4;
            TouchTransform::default_for_product(std::env::var("PRODUCT").ok().as_deref())
                .rotated_quarter_turns(delta)
        }
    };

    // From here on the screen is ours — if anything fails during startup
    // or while running, draw the error ON the panel and hold it long
    // enough to photograph before the launcher reboots back into Nickel.
    let input = match KoboTouch::open_with_transform(width, height, transform) {
        Ok(input) => input,
        Err(e) => {
            show_fatal_on_display(&mut display, &format!("touch screen init failed:\n{e}"));
            return Err(e.into());
        }
    };
    let data_dir = data_dir();
    let gateway = ui::AidokuGateway::new(data_dir.clone());
    // One settings load feeds everything below: reader fit + rotation,
    // frontlight levels and the active profile (settings.json was parsed
    // three times here before).
    let saved = gideon_core::Settings::load(&data_dir).unwrap_or_default();
    let fit = FitMode::from_setting(&saved.reader_fit);
    let rotation = saved.reader_rotation;
    // TODO: `saved.auto_check_updates` is persisted by the Settings screen
    // but nothing acts on it yet. When wiring it up, run the check on an
    // idle Home repaint — a network call here would delay the first paint.
    // Frontlight: restore the saved levels. Changes from the sliders and
    // edge slides are coalesced: the lamp gets the newest level at most
    // every 100 ms while a finger moves, and the final level (plus one
    // settings save) when input stops.
    let mut frontlight = gideon_device::KoboFrontlight::new(
        saved.frontlight_brightness.min(100) as u8,
        saved.frontlight_warmth.min(100) as u8,
    );
    frontlight.apply();
    let lights_dir = data_dir.clone();
    let lights = Box::new(gideon_device::CoalescedLight::new(
        frontlight,
        Box::new(gideon_device::SystemClock),
        Box::new(move |b, w| persist_frontlight(&lights_dir, b, w)),
    ));
    // Power button / sleep cover: suspend to RAM via the Nickel/KOReader
    // sysfs dance. The call blocks until the device wakes up.
    let sleeper: ui::SleepFn = Box::new(|| {
        use gideon_device::power::{KoboSuspend, SuspendOutcome};
        let mut suspend = KoboSuspend::new();
        Ok(match suspend.suspend().context("suspend to RAM failed")? {
            SuspendOutcome::Suspended => ui::SleepResult::Slept,
            SuspendOutcome::SkippedCharging => ui::SleepResult::Skipped,
        })
    });
    // Apply the saved Kaleido color post-process before the first paint, so
    // a banding-sensitive user's "standard"/"off" choice is live immediately.
    display.set_color_post_process(gideon_device::ColorPostProcess::from_setting(
        &saved.color_post_process,
    ));
    let result = ui::UiApp::new(display, input, gateway, library.clone())
        .with_books_dir(ui::books_dir_for(&library))
        .with_profile(&saved.active_profile)
        .with_reader_settings(fit, rotation)
        .with_sleeper(sleeper)
        .with_lights(lights)
        .with_settings_dir(data_dir)
        .with_battery(Box::new(gideon_device::power::battery_percent))
        .with_charger(Box::new(gideon_device::power::plugged_in))
        .with_idle_suspend_minutes(saved.idle_suspend_minutes)
        .run();
    match &result {
        Err(e) => {
            // The UiApp owns the display; reopen for the error screen.
            if let Ok(mut d) = KoboDisplay::open() {
                show_fatal_on_display(&mut d, &format!("gideon stopped:\n{e:#}"));
            }
        }
        Ok(ui::Exit::Restart) => {
            // Replace this process with a fresh copy of the binary — the
            // launcher never sees an exit, so the device doesn't reboot.
            // Use the path captured at startup: after an in-session OTA
            // update, current_exe() reads "<path> (deleted)" and the exec
            // would fail (this powers both the power-menu Restart and the
            // post-update self-restart).
            use std::os::unix::process::CommandExt;
            let args: Vec<String> = std::env::args().skip(1).collect();
            let failure = match &restart_exe {
                Some(exe) => {
                    let err = std::process::Command::new(exe).args(args).exec();
                    // exec only returns on failure.
                    format!("restart failed:\nexec {} failed: {err}", exe.display())
                }
                None => "restart failed:\ncouldn't determine the executable path".to_string(),
            };
            // Don't fall through to the launcher's recovery path silently:
            // put the reason on the panel first, where it can be read and
            // photographed.
            eprintln!("gideon: {failure}");
            if let Ok(mut d) = KoboDisplay::open() {
                show_fatal_on_display(&mut d, &failure);
            }
        }
        Ok(ui::Exit::Close) => {}
    }
    // Back to the launcher — unless that launcher is an older copy whose
    // exit path would restart Nickel in place on MTK (see below).
    if let Some(bin_dir) = restart_exe.as_deref().and_then(std::path::Path::parent) {
        stale_launcher_exit(bin_dir);
    }
    result.map(|_| ())
}

/// The session was started by a launcher that an in-app update has since
/// replaced on disk (`manga::LAUNCHER_STALE_MARKER` is present). The shell
/// waiting for us still runs the OLD script, and before v1.0.37 that
/// script's exit path restarts Nickel in place — which on MTK Kobos panics
/// the kernel inside NickelMenu's failsafe window and removes NickelMenu
/// (koreader/koreader#12739; see `is_mtk_platform` in gideon-launch.sh).
/// So on MTK, do what the current launcher does instead: put a parked
/// NickelMenu library back, then reboot. The old launcher is stopped first
/// so it cannot start Nickel while the reboot is under way. Elsewhere, or
/// without the marker, this returns and the launcher takes over as usual.
#[cfg(feature = "kobo")]
fn stale_launcher_exit(bin_dir: &std::path::Path) {
    let marker = bin_dir.join(manga::LAUNCHER_STALE_MARKER);
    if !should_reboot_past_stale_launcher(
        marker.exists(),
        std::env::var("PLATFORM").ok().as_deref(),
        std::path::Path::new("/dev/wmtWifi").exists(),
    ) {
        return;
    }
    eprintln!(
        "gideon: launcher was replaced this session (MTK); rebooting instead of returning to it"
    );
    let _ = std::fs::remove_file(&marker);
    let lib = std::path::Path::new("/usr/local/Kobo/imageformats/libnm.so");
    let parked = lib.with_extension("so.failsafe");
    if parked.exists() && !lib.exists() {
        let _ = std::fs::rename(&parked, lib);
    }
    // Freeze the old launcher (our parent) so its in-place Nickel restart
    // can never run; the reboot's final SIGKILL still ends it.
    let _ = std::process::Command::new("kill")
        .args(["-STOP", &std::os::unix::process::parent_id().to_string()])
        .status();
    let _ = std::process::Command::new("sync").status();
    if std::process::Command::new("reboot").status().is_ok() {
        // Wait for init to take the system down; returning would only hand
        // control back to the (stopped) launcher.
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }
    // reboot itself failed: let the old launcher carry on rather than
    // leave the screen dead.
    let _ = std::process::Command::new("kill")
        .args(["-CONT", &std::os::unix::process::parent_id().to_string()])
        .status();
}

/// Whether gideon must reboot the device itself at exit: only when the
/// launcher waiting for it is stale AND the device is an MTK Kobo (the
/// same test as `is_mtk_platform` in gideon-launch.sh).
#[cfg_attr(not(feature = "kobo"), allow(dead_code))]
fn should_reboot_past_stale_launcher(
    marker: bool,
    platform: Option<&str>,
    wmt_wifi_node: bool,
) -> bool {
    marker && (platform.is_some_and(|p| p.starts_with("mt")) || wmt_wifi_node)
}

/// Save the frontlight levels to settings.json, so brightness and warmth
/// survive restarts. Called once per settled adjustment, not per step.
#[cfg(any(feature = "kobo", all(feature = "desktop", target_os = "macos")))]
fn persist_frontlight(data_dir: &std::path::Path, brightness: u8, warmth: u8) {
    let mut settings = gideon_core::Settings::load(data_dir).unwrap_or_default();
    settings.frontlight_brightness = u32::from(brightness);
    settings.frontlight_warmth = u32::from(warmth);
    if let Err(e) = settings.save(data_dir) {
        eprintln!("gideon: couldn't persist frontlight settings: {e}");
    }
}

/// Strip the " (deleted)" marker the kernel appends to the /proc/self/exe
/// symlink once the running binary has been replaced on disk — exactly
/// what an OTA update does. Exec'ing the marked path fails; the unmarked
/// path points at the new binary. Paths without the marker (the normal
/// case) pass through untouched.
#[cfg_attr(not(feature = "kobo"), allow(dead_code))]
fn sanitize_exe_path(path: PathBuf) -> PathBuf {
    const DELETED_SUFFIX: &str = " (deleted)";
    match path.to_str().and_then(|s| s.strip_suffix(DELETED_SUFFIX)) {
        Some(stripped) => PathBuf::from(stripped),
        None => path,
    }
}

/// `gideon mal-link`: list or fix the MyAnimeList entry each series syncs
/// with (`SeriesRef::mal_override`). A wrong automatic match would write
/// another manga's progress, so this is the way out.
fn cmd_mal_link(library: PathBuf, series: Option<String>, id: Option<String>) -> Result<()> {
    let mut index = gideon_core::SeriesIndex::load(&library);
    let Some(series) = series else {
        for (dir, r) in index.iter() {
            let how = match (r.mal_override, r.mal_id()) {
                (Some(0), _) => "off (opted out)".to_string(),
                (Some(_), Some(id)) => format!("{id} (pinned)"),
                (None, Some(id)) => format!("{id} (title match)"),
                _ => "unmatched — gideon sync only".to_string(),
            };
            println!("{dir}\t{how}");
        }
        return Ok(());
    };
    let override_id = match id.as_deref() {
        None => bail!("give a MyAnimeList id, `none` or `auto`"),
        Some("auto") => None,
        Some("none") => Some(0),
        Some(n) => Some(
            n.parse::<u32>()
                .ok()
                .filter(|n| *n > 0)
                .with_context(|| format!("{n:?} isn't a MyAnimeList id"))?,
        ),
    };
    if !library.join(&series).is_dir() {
        bail!("no series directory {series:?} in {}", library.display());
    }
    let effective = index.set_mal_override(&series, override_id);
    index.save(&library)?;
    match effective {
        Some(id) => println!("{series}: syncs with MyAnimeList entry {id}"),
        None => println!("{series}: not synced with MyAnimeList"),
    }
    Ok(())
}

#[cfg(feature = "kobo")]
fn show_fatal_on_display(display: &mut impl gideon_device::Display, message: &str) {
    use gideon_render::text::draw_text;
    use gideon_render::GrayPage;

    let (w, h) = (display.width(), display.height());
    let mut page = GrayPage::new_white(w, h);
    draw_text(&mut page, 40, 60, 34.0, "gideon error", w - 80, true);
    let mut y = 130;
    for line in message.lines().flat_map(|l| {
        // crude wrap at ~46 chars so long errors stay on screen
        l.as_bytes()
            .chunks(46)
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect::<Vec<_>>()
    }) {
        draw_text(&mut page, 40, y, 26.0, &line, w - 80, false);
        y += 38;
        if y > h - 120 {
            break;
        }
    }
    draw_text(
        &mut page,
        40,
        h - 70,
        24.0,
        "Also logged to .adds/gideon/browse.log — returning to the Kobo home screen.",
        w - 80,
        false,
    );
    let _ = display.blit(&page, 0);
    let _ = display.flush(gideon_device::RefreshMode::Full);
    std::thread::sleep(std::time::Duration::from_secs(20));
}

#[cfg(all(feature = "desktop", target_os = "macos", not(feature = "kobo")))]
fn cmd_browse(
    library: PathBuf,
    screenshot: Option<PathBuf>,
    screen: Option<&str>,
    desktop: DesktopArgs,
) -> Result<()> {
    desktop::browse(library, screenshot, screen, desktop)
}

#[cfg(not(any(feature = "kobo", all(feature = "desktop", target_os = "macos"))))]
fn cmd_browse(
    library: PathBuf,
    screenshot: Option<PathBuf>,
    screen: Option<&str>,
    _desktop: DesktopArgs,
) -> Result<()> {
    match screenshot {
        Some(out) => browse_screenshot(library, out, screen),
        None => {
            println!(
                "gideon browse drives the e-ink display and touch screen, which need \
                 a Kobo device build (--features kobo), or a macOS window \
                 (--features desktop).\nUse --screenshot out.png to \
                 render the home screen headlessly instead."
            );
            Ok(())
        }
    }
}

#[cfg(feature = "kobo")]
fn cmd_read(path: PathBuf, progress_file: Option<PathBuf>) -> Result<()> {
    use gideon_device::kobo::KoboDisplay;

    let display = KoboDisplay::open()
        .context("failed to open the e-ink framebuffer — are you running on a Kobo device?")?;
    run_reader(path, progress_file, display)
}

#[cfg(not(feature = "kobo"))]
fn cmd_read(path: PathBuf, progress_file: Option<PathBuf>) -> Result<()> {
    // Desktop build: drive a memory display from terminal input so the
    // reading loop is exercisable during development.
    let display = gideon_device::MemoryDisplay::new(1072, 1448);
    run_reader(path, progress_file, display)
}

fn run_reader<D: gideon_device::Display>(
    path: PathBuf,
    progress_file: Option<PathBuf>,
    display: D,
) -> Result<()> {
    use std::io::BufRead;

    // Use the same progress file `gideon library` reads: walk up from the
    // document looking for an existing .gideon/progress.json, falling back
    // to the file's own directory.
    let path = path.canonicalize().unwrap_or(path);
    let library_root = path
        .ancestors()
        .skip(1)
        .find(|dir| progress_path(dir).exists())
        .map(PathBuf::from)
        .or_else(|| path.parent().map(PathBuf::from))
        .unwrap_or_default();
    let progress_file = progress_file.unwrap_or_else(|| progress_path(&library_root));
    let progress_key = path
        .strip_prefix(&library_root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| path.display().to_string());

    let doc = CbzDocument::open(&path)?;
    let mut store = ProgressStore::load(&progress_file)?;
    let (fit, rotation) = reader_settings();
    let mut reader = Reader::new(doc, display, fit, rotation);
    reader.resume_from(&store, &progress_key);
    reader.show_current_page()?;

    println!(
        "Reading '{}' — page {}/{}",
        reader.title(),
        reader.current_page() + 1,
        reader.page_count()
    );
    println!("Commands: n (next), p (prev), q (quit)");

    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = line?;
        match line.trim() {
            "n" => {
                if !reader.next_page()? {
                    println!("End of document.");
                }
            }
            "p" => {
                if !reader.prev_page()? {
                    println!("Already at the first page.");
                }
            }
            "q" => break,
            _ => continue,
        }
        println!("Page {}/{}", reader.current_page() + 1, reader.page_count());
        reader.save_progress(&mut store, &progress_key);
        store.save(&progress_file)?;
    }

    reader.save_progress(&mut store, &progress_key);
    store.save(&progress_file)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_launcher_reboots_only_on_mtk_with_the_marker() {
        // Libra Colour / Clara BW-Colour report mt8113t-ntx.
        assert!(should_reboot_past_stale_launcher(
            true,
            Some("mt8113t-ntx"),
            false
        ));
        assert!(should_reboot_past_stale_launcher(true, None, true));
        // Current launcher (no marker): it handles the exit itself.
        assert!(!should_reboot_past_stale_launcher(
            false,
            Some("mt8113t-ntx"),
            true
        ));
        // Non-MTK Kobos keep the in-place restart even with an old launcher.
        assert!(!should_reboot_past_stale_launcher(
            true,
            Some("mx6sll-ntx"),
            false
        ));
        assert!(!should_reboot_past_stale_launcher(true, None, false));
    }

    #[test]
    fn sanitize_exe_path_strips_the_deleted_marker() {
        assert_eq!(
            sanitize_exe_path(PathBuf::from(
                "/mnt/onboard/.adds/gideon/bin/gideon (deleted)"
            )),
            PathBuf::from("/mnt/onboard/.adds/gideon/bin/gideon")
        );
    }

    #[test]
    fn sanitize_exe_path_keeps_normal_paths() {
        for path in [
            "/mnt/onboard/.adds/gideon/bin/gideon",
            // The marker only counts at the very end.
            "/opt/x (deleted)/gideon",
            // A space-less suffix is not the marker.
            "/opt/gideon(deleted)",
        ] {
            assert_eq!(sanitize_exe_path(PathBuf::from(path)), PathBuf::from(path));
        }
    }

    #[test]
    fn sanitize_exe_path_strips_only_the_final_marker() {
        // Pathological but well-defined: strip exactly one suffix.
        assert_eq!(
            sanitize_exe_path(PathBuf::from("/opt/gideon (deleted) (deleted)")),
            PathBuf::from("/opt/gideon (deleted)")
        );
    }
}
