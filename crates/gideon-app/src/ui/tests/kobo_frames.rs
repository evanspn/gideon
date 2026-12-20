//! The Kobo layout, pinned frame by frame.
//!
//! The desktop build gained a layout of its own (`UiApp::with_desktop_layout`),
//! and none of it may leak into the Kobo's. These tests compose a handful of
//! Kobo screens exactly as the device does (no desktop layout) and compare a
//! hash of every pixel against the values recorded on the commit before the
//! desktop layout existed. A change to one of them means the Kobo UI moved:
//! fix the leak, or — if the Kobo change is intended — re-record the hash in
//! the same commit as the change, saying why.

use super::*;

/// Captures what was last blitted, in colour, so a hash sees every channel
/// (`MemoryDisplay` keeps luma only).
struct CaptureDisplay {
    width: u32,
    height: u32,
    last: Option<RgbPage>,
}

impl CaptureDisplay {
    fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            last: None,
        }
    }
}

impl gideon_device::Display for CaptureDisplay {
    fn width(&self) -> u32 {
        self.width
    }
    fn height(&self) -> u32 {
        self.height
    }
    fn blit(&mut self, page: &GrayPage, _offset_y: u32) -> gideon_device::Result<()> {
        self.last = Some(RgbPage::from_gray(page));
        Ok(())
    }
    fn blit_rgb(&mut self, page: &RgbPage, _offset_y: u32) -> gideon_device::Result<()> {
        self.last = Some(page.clone());
        Ok(())
    }
    fn overlay(&mut self, _page: &GrayPage, _x: u32, _y: u32) -> gideon_device::Result<()> {
        Ok(())
    }
    fn flush(&mut self, _mode: RefreshMode) -> gideon_device::Result<()> {
        Ok(())
    }
}

/// FNV-1a over the page's size and pixels: stable across Rust versions,
/// unlike `DefaultHasher`.
fn fnv(page: &RgbPage) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let size = [page.width.to_le_bytes(), page.height.to_le_bytes()].concat();
    for b in size.iter().chain(page.pixels.iter()) {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// A fixed "now": 2026-03-14 12:00 UTC.
const NOW: u64 = 1_773_489_600;

/// Three series, one read part-way and one finished, so the shelf has
/// progress bars and Today has a heatmap and a Continue card.
fn library(dir: &Path) -> PathBuf {
    let lib = dir.join("Manga");
    make_cbz(&lib.join("Alpha/ch1.cbz"), 4);
    make_cbz(&lib.join("Alpha/ch2.cbz"), 4);
    make_cbz(&lib.join("Beta/ch1.cbz"), 3);
    make_cbz(&lib.join("Gamma/vol1.cbz"), 5);
    let progress = serde_json::json!({
        "progress": {
            "Alpha/ch1.cbz": {"current_page": 3, "total_pages": 4, "last_read_at": NOW - 86_400 * 3},
            "Alpha/ch2.cbz": {"current_page": 1, "total_pages": 4, "last_read_at": NOW - 3_600},
            "Beta/ch1.cbz": {"current_page": 2, "total_pages": 3, "last_read_at": NOW - 86_400 * 20},
        },
        "last_opened": {"Alpha": "Alpha/ch2.cbz"}
    });
    std::fs::create_dir_all(lib.join(".gideon")).unwrap();
    std::fs::write(progress_path(&lib), progress.to_string()).unwrap();
    lib
}

fn kobo_app(lib: &Path) -> UiApp<CaptureDisplay, FakeInput, FakeGateway> {
    UiApp::new(
        CaptureDisplay::new(W, H),
        FakeInput::new(vec![]),
        FakeGateway::default(),
        lib.to_path_buf(),
    )
    .with_books_dir(lib.join("Books"))
    .with_settings_dir(lib.join("settings"))
    .with_clock(|| NOW)
    .with_online_probe(Box::new(|| true))
}

fn frame(app: &UiApp<CaptureDisplay, FakeInput, FakeGateway>) -> u64 {
    fnv(app.display().last.as_ref().expect("a frame was drawn"))
}

/// The frame with its title bar blanked: Today's and Discover's title
/// carries the app version ("gideon v1.2.0 — …"), which the release
/// workflow bumps before it runs the tests. The other frames keep the bar,
/// so its drawing stays pinned.
fn frame_without_title(app: &UiApp<CaptureDisplay, FakeInput, FakeGateway>) -> u64 {
    let mut page = app.display().last.clone().expect("a frame was drawn");
    let rows = UiLayout::new(W, H).content_top() as usize;
    let end = (rows * page.width as usize * 3).min(page.pixels.len());
    page.pixels[..end].fill(0xFF);
    fnv(&page)
}

/// Hashes recorded on the commit before the desktop layout (e7eaed0);
/// TODAY and DISCOVER without their title bars (see `frame_without_title`),
/// recorded when the full frames still matched e7eaed0's. SHELF and
/// BOOK_SHEET re-recorded once the shelf's "read N ago" took the app clock
/// (pinned to `NOW`) instead of the wall clock, which drifted them monthly.
const TODAY: u64 = 0x6410b6dceeab1770;
const SHELF: u64 = 0xa34fbfb69165e8c7;
const LIST: u64 = 0xd3048da848b3a301;
const DISCOVER: u64 = 0xb28eb94438c02fa0;
const SETTINGS: u64 = 0x2228a1bb5dc0b02f;
const BOOK_SHEET: u64 = 0x173405615f6991de;

#[test]
fn kobo_frames_are_unchanged_by_the_desktop_layout() {
    let dir = tempfile::tempdir().unwrap();
    let lib = library(dir.path());
    let mut got = Vec::new();

    let mut app = kobo_app(&lib).with_start(StartScreen::Today);
    app.render_once().unwrap();
    got.push(("TODAY", frame_without_title(&app), TODAY));

    let mut app = kobo_app(&lib).with_start(StartScreen::Library);
    app.render_once().unwrap();
    got.push(("SHELF", frame(&app), SHELF));

    // The long-press sheet over the shelf's first card.
    let l = UiLayout::new(W, H);
    let shelf = app.shelf_layout();
    let (cx, cy) = shelf.cell_origin(0);
    app.handle_long_press(cx + 10, l.content_top() + cy + 10)
        .unwrap();
    got.push(("BOOK_SHEET", frame(&app), BOOK_SHEET));

    let dir2 = tempfile::tempdir().unwrap();
    let lib2 = dir2.path().join("Manga");
    make_cbz(&lib2.join("Alpha/ch1.cbz"), 4);
    make_cbz(&lib2.join("Beta/ch1.cbz"), 3);
    let mut app = kobo_app(&lib2).with_start(StartScreen::Library);
    app.toggle_library_view().unwrap();
    got.push(("LIST", frame(&app), LIST));

    let mut app = kobo_app(&lib);
    app.goto_root(Screen::Home).unwrap();
    got.push(("DISCOVER", frame_without_title(&app), DISCOVER));

    let mut app = kobo_app(&lib);
    app.goto_root(Screen::Settings).unwrap();
    got.push(("SETTINGS", frame(&app), SETTINGS));

    let report: Vec<String> = got
        .iter()
        .map(|(name, hash, _)| format!("const {name}: u64 = {hash:#018x};"))
        .collect();
    for (name, hash, want) in &got {
        assert_eq!(
            hash,
            want,
            "the Kobo {name} frame changed; all frames now:\n{}",
            report.join("\n")
        );
    }
}
