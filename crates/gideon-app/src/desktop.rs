//! `gideon browse` in a macOS window (feature `desktop`): the real UI as a
//! Mac app.
//!
//! By default ("native") the window is an ordinary resizable Mac window and
//! the framebuffer is its content area in physical pixels — sharp on Retina,
//! no scaling. The UI lays out for that size and again whenever the window
//! settles at a new one ([`UiEvent::Resize`](gideon_device::UiEvent)). A
//! window wider than the portrait layout shows it centred at full height
//! with neutral margins (see [`native_frame`]). `--device` / `--scale`
//! instead emulate a Kobo panel at its fixed resolution, scaled into a
//! fixed window, for pixel-exact checks against the device; `--script`,
//! `--headless` and `--screenshot` use the Libra Colour panel unless
//! `--size` says otherwise, so scripted coordinates stay deterministic.
//!
//! macOS insists the window event loop runs on the main thread, while
//! [`ui::UiApp`] is a blocking loop that pulls events and pushes frames. So
//! the app runs on a worker thread against the window-agnostic pieces in
//! `gideon_device::desktop`, and the main thread only moves pixels and input:
//!
//! * `DesktopDisplay::flush` hands each frame to [`Shared`] and wakes the
//!   event loop, which presents it (optionally with an e-ink flash on
//!   `RefreshMode::Full`, see `--eink`);
//! * mouse down/drag/up become touch down/move/up in frame coordinates and go
//!   through the same gesture classifiers as the Kobo touch panel; arrow and
//!   page keys go through the Bluetooth-remote key table;
//! * Esc / Cmd-W / closing the window drops the input channel, which ends
//!   `UiApp::run` with `Exit::Close` — the same exit as the power menu's.
//!   Cmd-Q (the app menu's Quit) does the same from `exiting`, since AppKit
//!   ends the process as soon as that returns.
//!
//! Device services are stubbed: a fixed battery level, an in-memory
//! frontlight (behind the Kobo's `CoalescedLight`, which saves the levels
//! once per settled adjustment), no suspend hook (sleep requests and idle suspend are off).
//! Wi-Fi and Bluetooth need no stub: off a Kobo, `gideon_device::network`
//! and `bluetooth` already no-op (and report the network as usable, so
//! source fetches go straight out over the Mac's connection) and no remote
//! is ever reported connected.
//!
//! Opened as `gideon.app` (scripts/package-macos.sh) there is no terminal:
//! output goes to `~/Library/Logs/gideon/gideon.log`, and with no arguments
//! the app browses a library resolved by [`resolve_library`], creating a
//! managed one (`~/Documents/gideon/Manga`) when none is known. It never
//! prompts for a folder.

use std::ffi::OsString;
use std::io::IsTerminal;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use gideon_device::desktop::{
    frame_offset, input_channel, window_to_frame, window_to_frame_clamped, window_to_screen,
    DesktopDisplay, DesktopInput, DeviceProfile, Frame, FrameSink, PointerEvent, PointerSender,
};
use gideon_device::{gesture, DeskKey, LightControl, Mods, RefreshMode};
use gideon_render::FitMode;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{
    ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, StartCause, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::monitor::MonitorHandle;
use winit::window::{CursorIcon, Fullscreen, Window, WindowId};

use crate::{data_dir, desktop_script, ui};

/// Desktop-only `browse` options.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct DesktopArgs {
    /// Emulate a Kobo panel at its fixed resolution, scaled into a fixed
    /// window: libra-colour (1264x1680) or clara (1072x1448). Default: a
    /// native, resizable window at the Mac's own resolution (or
    /// libra-colour with --script, --headless or --screenshot).
    #[arg(long)]
    pub device: Option<String>,
    /// Render a fixed WxH framebuffer (e.g. 1600x2200), like a --device
    /// of that size: for headless renders of desktop layouts.
    #[arg(long, value_name = "WxH", conflicts_with = "device")]
    pub size: Option<String>,
    /// Kobo emulation: window size as a fraction of the panel's pixels (in
    /// points, so 0.5 is pixel-exact on a Retina screen). Default: 0.5,
    /// smaller if the screen is too short. Implies --device libra-colour
    /// when no --device or --size is given.
    #[arg(long)]
    pub scale: Option<f64>,
    /// Simulate e-ink refresh: a brief black/white flash on every Full
    /// refresh, none on Partial.
    #[arg(long)]
    pub eink: bool,
    /// Drive the app from a script (see `desktop_script`): taps, swipes,
    /// keys, shots and expectations. Exits non-zero on the first failed
    /// expectation.
    #[arg(long)]
    pub script: Option<PathBuf>,
    /// Where `--script` writes its shots (default: a fresh temp dir).
    #[arg(long, requires = "script")]
    pub script_out: Option<PathBuf>,
    /// Run `--script` without a window.
    #[arg(long, requires = "script")]
    pub headless: bool,
    /// Which layout to draw: `desktop` (sidebar, toolbar, library manager)
    /// or `kobo` (the e-reader's screens, as on the device). Default:
    /// `kobo` when a Kobo panel is emulated (`--device`, `--scale`, and
    /// scripted runs without `--size`), `desktop` otherwise.
    #[arg(long, value_name = "desktop|kobo")]
    pub layout: Option<String>,
}

/// Which arrangement of the UI a desktop run draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// The Kobo's own screens, as on the device.
    Kobo,
    /// The Mac library-manager layout (`UiApp::with_desktop_layout`).
    Desktop,
}

impl DesktopArgs {
    /// The fixed panel to render, or `None` for a native window that the
    /// framebuffer follows. `scripted`: a `--script`, `--headless` or
    /// `--screenshot` run, whose coordinates and shots need a fixed,
    /// deterministic size (Libra Colour unless `--size`/`--device` says).
    fn panel(&self, scripted: bool) -> Result<Option<DeviceProfile>> {
        if let Some(size) = &self.size {
            let (width, height) = parse_size(size)?;
            return Ok(Some(DeviceProfile {
                name: "custom",
                width,
                height,
            }));
        }
        if let Some(device) = &self.device {
            return DeviceProfile::by_name(device).map(Some).ok_or_else(|| {
                let known: Vec<&str> = DeviceProfile::ALL.iter().map(|p| p.name).collect();
                anyhow!(
                    "unknown --device {device:?}: expected one of {}",
                    known.join(", ")
                )
            });
        }
        Ok((scripted || self.scale.is_some()).then_some(DeviceProfile::LIBRA_COLOUR))
    }

    /// The layout to draw: `--layout`, else Kobo for an emulated Kobo panel
    /// and desktop for a native window or a `--size` render.
    fn layout(&self) -> Result<Layout> {
        match self.layout.as_deref().map(str::trim) {
            Some("desktop") => Ok(Layout::Desktop),
            Some("kobo") => Ok(Layout::Kobo),
            Some(other) => Err(anyhow!(
                "unknown --layout {other:?}: expected desktop or kobo"
            )),
            None if self.device.is_some() || self.scale.is_some() => Ok(Layout::Kobo),
            None if self.size.is_some() => Ok(Layout::Desktop),
            // A scripted run without --size emulates the Libra Colour.
            None if self.script.is_some() || self.headless => Ok(Layout::Kobo),
            None => Ok(Layout::Desktop),
        }
    }
}

/// Smallest `--size` side: below this the layouts stop making sense.
const MIN_SIZE_PX: u32 = 200;
/// Largest `--size` side (a 6K display is 6016 wide).
const MAX_SIZE_PX: u32 = 8192;

/// Parse a `WxH` size (`1600x2200`).
fn parse_size(text: &str) -> Result<(u32, u32)> {
    let parsed = text
        .trim()
        .split_once(['x', 'X'])
        .and_then(|(w, h)| Some((w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?)));
    match parsed {
        Some((w, h)) if [w, h].iter().all(|v| (MIN_SIZE_PX..=MAX_SIZE_PX).contains(v)) => {
            Ok((w, h))
        }
        _ => Err(anyhow!(
            "bad size {text:?}: expected WxH, each side {MIN_SIZE_PX}..={MAX_SIZE_PX} (e.g. 1600x2200)"
        )),
    }
}

/// How long each phase (black, then white) of the `--eink` flash lasts.
const FLASH_PHASE: Duration = Duration::from_millis(90);
/// How long to wait for the app to wind down after the window closes
/// before quitting anyway (it may be mid-download).
const CLOSE_GRACE: Duration = Duration::from_secs(2);

/// Entry point for `gideon browse` in desktop builds.
pub fn browse(
    library: PathBuf,
    screenshot: Option<PathBuf>,
    screen: Option<&str>,
    args: DesktopArgs,
) -> Result<()> {
    let scripted = args.script.is_some() || args.headless || screenshot.is_some();
    let panel = args.panel(scripted)?;
    // A --screenshot without --size emulates the Kobo, as scripts do.
    let layout = match args.layout()? {
        Layout::Desktop if args.layout.is_none() && screenshot.is_some() && args.size.is_none() => {
            Layout::Kobo
        }
        layout => layout,
    };
    let start = screen.map(crate::parse_start_screen).transpose()?;
    let script = args
        .script
        .as_deref()
        .map(|path| -> Result<ScriptJob> {
            let lines = desktop_script::load(path)?;
            let out_dir = desktop_script::out_dir(args.script_out.as_deref())?;
            println!(
                "script {}: shots go to {}",
                path.display(),
                out_dir.display()
            );
            Ok(ScriptJob {
                path: path.to_path_buf(),
                lines,
                out_dir,
            })
        })
        .transpose()?;
    // Scripted runs always have a fixed panel (see `DesktopArgs::panel`).
    let fixed = || panel.context("a scripted run needs a fixed panel size");
    match (script, screenshot) {
        (Some(job), screenshot) if args.headless || screenshot.is_some() => {
            run_script_headless(library, fixed()?, start, layout, job, screenshot.as_deref())
        }
        (None, Some(out)) => screenshot_first_frame(library, fixed()?, start, layout, &out),
        (script, _) => run_window(library, panel, start, layout, args, script),
    }
}

/// File in the data dir holding the library folder `gideon.app` was pointed
/// at (one path, as text).
const STORED_LIBRARY_FILE: &str = "desktop-library";
/// The log is moved aside to `gideon.log.1` once it grows past this.
const LOG_ROTATE_BYTES: u64 = 1 << 20;

/// Running as `<something>.app/Contents/MacOS/<exe>`.
pub fn in_app_bundle() -> bool {
    std::env::current_exe()
        .map(|exe| is_bundle_executable(&exe))
        .unwrap_or(false)
}

fn is_bundle_executable(exe: &Path) -> bool {
    let macos = exe.parent();
    let contents = macos.and_then(Path::parent);
    let bundle = contents.and_then(Path::parent);
    macos.and_then(Path::file_name) == Some("MacOS".as_ref())
        && contents.and_then(Path::file_name) == Some("Contents".as_ref())
        && bundle.and_then(Path::extension) == Some("app".as_ref())
}

/// The command-line arguments, minus the `-psn_…` process serial number
/// older macOS adds to Finder launches.
pub fn user_args() -> Vec<OsString> {
    std::env::args_os()
        .skip(1)
        .filter(|a| !a.to_string_lossy().starts_with("-psn_"))
        .collect()
}

/// Opened from Finder or `open`, stderr is `/dev/null`: append stdout and
/// stderr to `~/Library/Logs/gideon/gideon.log` instead. A terminal, pipe or
/// file keeps the output (the CLI in the bundle works as usual).
pub fn log_to_file() {
    use std::os::fd::AsRawFd;
    if std::io::stderr().is_terminal() || !stderr_is_char_device() {
        return;
    }
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let dir = PathBuf::from(home).join("Library/Logs/gideon");
    let path = dir.join("gideon.log");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_ROTATE_BYTES) {
        let _ = std::fs::rename(&path, dir.join("gideon.log.1"));
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    else {
        return;
    };
    // SAFETY: dup2 onto the standard descriptors; `file` stays open until
    // the calls return and the duplicates outlive it.
    unsafe {
        libc::dup2(file.as_raw_fd(), libc::STDOUT_FILENO);
        libc::dup2(file.as_raw_fd(), libc::STDERR_FILENO);
    }
    let since_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    eprintln!(
        "--- gideon {} starting (pid {}, unix time {since_epoch}) ---",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    );
}

fn stderr_is_char_device() -> bool {
    // SAFETY: fstat on the standard error descriptor into a zeroed struct.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        libc::fstat(libc::STDERR_FILENO, &mut st) == 0
            && (st.st_mode & libc::S_IFMT) == libc::S_IFCHR
    }
}

/// Where the library folder of a no-argument launch came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LibrarySource {
    /// `GIDEON_LIBRARY`.
    Env,
    /// The folder stored on an earlier launch ([`STORED_LIBRARY_FILE`]).
    Stored,
    /// An existing `~/Documents/Manga`.
    Documents,
    /// The managed default, [`DEFAULT_LIBRARY`] under the home folder.
    Default,
}

/// The managed library a desktop launch creates when it knows of no other,
/// relative to the home folder. Laid out like the Kobo's `/mnt/onboard`:
/// manga in `Manga/`, books in `Books/` beside it (`ui::books_dir_for`). In
/// Documents rather than Application Support so CBZs can be dropped in from
/// Finder.
const DEFAULT_LIBRARY: &str = "Documents/gideon/Manga";

/// The library for a launch without `--library`, in order: `GIDEON_LIBRARY`
/// (taken as given), the stored folder if it still exists,
/// `~/Documents/Manga` if it exists, else the managed default
/// ([`DEFAULT_LIBRARY`]). `None` only without a home folder.
fn resolve_library(
    env: Option<PathBuf>,
    stored: Option<PathBuf>,
    home: Option<PathBuf>,
    is_dir: impl Fn(&Path) -> bool,
) -> Option<(PathBuf, LibrarySource)> {
    if let Some(env) = env.filter(|p| !p.as_os_str().is_empty()) {
        return Some((env, LibrarySource::Env));
    }
    if let Some(stored) = stored.filter(|p| is_dir(p)) {
        return Some((stored, LibrarySource::Stored));
    }
    let home = home.filter(|h| !h.as_os_str().is_empty())?;
    let documents = home.join("Documents").join("Manga");
    if is_dir(&documents) {
        return Some((documents, LibrarySource::Documents));
    }
    Some((home.join(DEFAULT_LIBRARY), LibrarySource::Default))
}

fn read_stored_library(data_dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(data_dir.join(STORED_LIBRARY_FILE)).ok()?;
    let line = text.trim();
    (!line.is_empty()).then(|| PathBuf::from(line))
}

fn store_library(data_dir: &Path, library: &Path) -> Result<()> {
    std::fs::create_dir_all(data_dir)?;
    std::fs::write(
        data_dir.join(STORED_LIBRARY_FILE),
        format!("{}\n", library.display()),
    )?;
    Ok(())
}

/// [`resolve_library`] against the real filesystem: creating the managed
/// default (its `Manga/` and `Books/` folders) and storing it the first time.
/// Never prompts.
fn library_for(
    data_dir: &Path,
    env: Option<PathBuf>,
    home: Option<PathBuf>,
) -> Result<(PathBuf, LibrarySource)> {
    let (library, source) = resolve_library(env, read_stored_library(data_dir), home, Path::is_dir)
        .context("no library: set GIDEON_LIBRARY or HOME, or pass --library")?;
    if source == LibrarySource::Default {
        for dir in [library.clone(), ui::books_dir_for(&library)] {
            std::fs::create_dir_all(&dir)
                .with_context(|| format!("couldn't create {}", dir.display()))?;
        }
        store_library(data_dir, &library)?;
    }
    Ok((library, source))
}

/// The library for `browse` without `--library` (and for `gideon.app`
/// opened from Finder): see [`library_for`].
pub fn default_library() -> Result<PathBuf> {
    let data_dir = data_dir();
    let (library, source) = library_for(
        &data_dir,
        std::env::var_os("GIDEON_LIBRARY").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
    )?;
    eprintln!("gideon: library {} ({source:?})", library.display());
    eprintln!("gideon: data dir {}", data_dir.display());
    Ok(library)
}

/// `gideon.app` opened without arguments (from Finder), or the desktop
/// binary run with none: browse the [`default_library`] in a window.
pub fn app_main() -> Result<()> {
    browse(default_library()?, None, None, DesktopArgs::default())
}

/// A parsed `--script` and where its shots go.
struct ScriptJob {
    path: PathBuf,
    lines: Vec<desktop_script::Line>,
    out_dir: PathBuf,
}

/// `--script` without a window: the app on a worker thread, the script on
/// this one, both talking through the same input channel and frame sink the
/// window uses. `--screenshot` additionally saves the first frame.
fn run_script_headless(
    library: PathBuf,
    profile: DeviceProfile,
    start: Option<ui::StartScreen>,
    layout: Layout,
    job: ScriptJob,
    first_frame: Option<&Path>,
) -> Result<()> {
    let script_library = library.clone();
    let watch = Arc::new(desktop_script::FrameWatch::default());
    let first: Arc<Mutex<Option<Frame>>> = Arc::default();
    let (sender, input) = input_channel();
    let worker = {
        let watch = watch.clone();
        let first = first.clone();
        spawn_app_thread(
            move || {
                let sink: FrameSink = Box::new(move |frame: Frame| {
                    first.lock().unwrap().get_or_insert_with(|| frame.clone());
                    watch.record(frame);
                });
                run_app(
                    &library,
                    (profile.width, profile.height),
                    start,
                    AppLayout::fixed(layout),
                    sink,
                    input,
                )
            },
            || {},
        )?
    };
    let panel = (profile.width, profile.height);
    let result = desktop_script::Runner::new(sender, &watch, job.out_dir.clone(), panel)
        .with_library(script_library)
        .run(&job.lines);
    // The runner dropped the only sender: the app is winding down.
    let app = join_within(worker, CLOSE_GRACE);
    if let (Some(out), Some(frame)) = (first_frame, first.lock().unwrap().take()) {
        image::RgbImage::from_raw(frame.width, frame.height, frame.to_rgb8())
            .context("frame has unexpected size")?
            .save(out)?;
        println!("Rendered the first frame to {}", out.display());
    }
    finish_script(&job, result, &watch, app)
}

/// Join the app thread if it ends within `grace` (it may be mid-download).
fn join_within(worker: std::thread::JoinHandle<Result<()>>, grace: Duration) -> Option<Result<()>> {
    let until = Instant::now() + grace;
    while !worker.is_finished() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    worker.is_finished().then(|| {
        worker
            .join()
            .unwrap_or_else(|_| Err(anyhow!("the app thread panicked")))
    })
}

/// Report a finished script; a failure exits the process non-zero.
fn finish_script(
    job: &ScriptJob,
    result: std::result::Result<desktop_script::Ending, desktop_script::Failure>,
    watch: &desktop_script::FrameWatch,
    app: Option<Result<()>>,
) -> Result<()> {
    if let Some(Err(e)) = &app {
        eprintln!("gideon: the app ended with an error: {e:#}");
    }
    if desktop_script::report(&job.path, result, watch, &job.out_dir).is_err() {
        std::process::exit(1);
    }
    app.unwrap_or(Ok(()))
}

/// Fixed battery level shown on the desktop.
const DESKTOP_BATTERY: u8 = 100;

/// Frontlight stand-in: remembers the levels, lights nothing.
struct DesktopLights {
    brightness: u8,
    warmth: u8,
}

impl LightControl for DesktopLights {
    fn brightness(&self) -> u8 {
        self.brightness
    }
    fn set_brightness(&mut self, percent: u8) {
        self.brightness = percent.min(100);
    }
    fn warmth(&self) -> u8 {
        self.warmth
    }
    fn set_warmth(&mut self, percent: u8) {
        self.warmth = percent.min(100);
    }
}

/// Build the real app on a desktop display + input and run it to the end.
/// Runs on the worker thread: `UiApp` holds non-`Send` hooks, so it is
/// created where it runs.
fn run_app(
    library: &Path,
    (width, height): (u32, u32),
    start: Option<ui::StartScreen>,
    layout: AppLayout,
    sink: FrameSink,
    input: DesktopInput,
) -> Result<()> {
    let data_dir = data_dir();
    let display = DesktopDisplay::new(width, height, sink);
    run_until_closed(display, input, |display, input| {
        let app = build_app(
            display,
            input,
            library,
            start,
            &data_dir,
            layout.launch_update_check,
        );
        match layout.layout {
            Layout::Kobo => app,
            Layout::Desktop => {
                let scale = layout.scale.clone();
                let app = app
                    .with_desktop_layout(true)
                    .with_desktop_scale(Box::new(move || scale.get()));
                match layout.window.clone() {
                    Some(link) => app.with_desktop_window(Box::new(link)),
                    None => app,
                }
            }
        }
    })
}

/// The layout a run draws, and (for the desktop layout) the window's scale
/// factor, which the window updates as it moves between screens.
#[derive(Debug, Clone)]
struct AppLayout {
    layout: Layout,
    scale: SharedScale,
    /// Check for a newer .dmg once at launch (the window only: scripted and
    /// headless runs stay offline and deterministic).
    launch_update_check: bool,
    /// The window, for the desktop layout's pointer and full screen.
    window: Option<WindowLink>,
}

/// The app thread's handle on the window ([`ui::DeskWindow`]): requests go
/// to the event loop as [`UserEvent`]s; whether the window is full screen
/// is shared, kept by the window (the green button changes it too).
#[derive(Debug, Clone)]
struct WindowLink {
    proxy: EventLoopProxy<UserEvent>,
    fullscreen: Arc<std::sync::atomic::AtomicBool>,
}

impl ui::DeskWindow for WindowLink {
    fn set_cursor(&self, cursor: ui::DeskCursor) {
        let _ = self.proxy.send_event(UserEvent::Cursor(cursor));
    }

    fn set_cursor_visible(&self, visible: bool) {
        let _ = self.proxy.send_event(UserEvent::CursorVisible(visible));
    }

    fn set_fullscreen(&self, on: bool) {
        // Known at once; the window corrects it if the change never lands.
        self.fullscreen
            .store(on, std::sync::atomic::Ordering::Relaxed);
        let _ = self.proxy.send_event(UserEvent::Fullscreen(on));
    }

    fn is_fullscreen(&self) -> bool {
        self.fullscreen.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// The macOS pointer for a [`ui::DeskCursor`].
fn cursor_icon(cursor: ui::DeskCursor) -> CursorIcon {
    match cursor {
        ui::DeskCursor::Arrow => CursorIcon::Default,
        ui::DeskCursor::Pointer => CursorIcon::Pointer,
        ui::DeskCursor::Text => CursorIcon::Text,
        ui::DeskCursor::ZoomIn => CursorIcon::ZoomIn,
        ui::DeskCursor::ZoomOut => CursorIcon::ZoomOut,
    }
}

impl AppLayout {
    /// A run with no window: one pixel per point.
    fn fixed(layout: Layout) -> Self {
        Self {
            layout,
            scale: SharedScale::default(),
            launch_update_check: false,
            window: None,
        }
    }
}

/// A scale factor shared between the window (which writes it) and the app
/// thread (which lays out by it).
#[derive(Debug, Clone)]
struct SharedScale(Arc<std::sync::atomic::AtomicU32>);

impl Default for SharedScale {
    fn default() -> Self {
        Self(Arc::new(std::sync::atomic::AtomicU32::new(1f32.to_bits())))
    }
}

impl SharedScale {
    fn get(&self) -> f32 {
        f32::from_bits(self.0.load(std::sync::atomic::Ordering::Relaxed))
    }

    fn set(&self, scale: f64) {
        self.0.store(
            (scale as f32).to_bits(),
            std::sync::atomic::Ordering::Relaxed,
        );
    }
}

/// The desktop app, configured from the saved settings.
fn build_app(
    display: DesktopDisplay,
    input: DesktopInput,
    library: &Path,
    start: Option<ui::StartScreen>,
    data_dir: &Path,
    launch_update_check: bool,
) -> ui::UiApp<DesktopDisplay, DesktopInput, ui::AidokuGateway> {
    let saved = gideon_core::Settings::load(data_dir).unwrap_or_default();
    let gateway = ui::AidokuGateway::new(data_dir.to_path_buf());
    let lights_dir = data_dir.to_path_buf();
    let mut app = ui::UiApp::new(display, input, gateway, library.to_path_buf())
        .with_books_dir(ui::books_dir_for(library))
        .with_profile(&saved.active_profile)
        .with_reader_settings(
            FitMode::from_setting(&saved.reader_fit),
            saved.reader_rotation,
        )
        // The same coalescer as the Kobo's sysfs lamp, so a slider drag
        // settles (and saves the levels once) exactly as on the device.
        .with_lights(Box::new(gideon_device::CoalescedLight::new(
            DesktopLights {
                brightness: saved.frontlight_brightness.min(100) as u8,
                warmth: saved.frontlight_warmth.min(100) as u8,
            },
            Box::new(gideon_device::SystemClock),
            Box::new(move |b, w| crate::persist_frontlight(&lights_dir, b, w)),
        )))
        .with_settings_dir(data_dir.to_path_buf())
        .with_battery(Box::new(|| Some(DESKTOP_BATTERY)))
        .with_charger(Box::new(|| false))
        // The updater installs the Kobo ARM release over the running
        // binary; on a Mac that leaves a binary that cannot exec.
        .with_updates(false)
        // The desktop's own: download the newest release's .dmg instead.
        .with_dmg_updates(launch_update_check && saved.auto_check_updates);
    if let Some(start) = start {
        app = app.with_start(start);
    }
    // No sleeper: the desktop never suspends (and so never idle-suspends).
    app
}

/// Run the app until it closes. On the Kobo, Restart re-execs the binary
/// for a fresh app; here the window stays, so the display and input carry
/// over into an app built from scratch, which lands where a new launch
/// would (not back on the power menu Restart was chosen from).
fn run_until_closed<D, I, G>(
    display: D,
    input: I,
    mut build: impl FnMut(D, I) -> ui::UiApp<D, I, G>,
) -> Result<()>
where
    D: gideon_device::Display,
    I: gideon_device::InputSource,
    G: ui::SourceGateway,
{
    let mut app = build(display, input);
    loop {
        match app.run()? {
            ui::Exit::Restart => {
                let (display, input) = app.into_parts();
                app = build(display, input);
            }
            ui::Exit::Close => return Ok(()),
        }
    }
}

/// Run `body` on the app thread. `on_exit` runs when the thread is done
/// with the app — from a drop guard, so a panic in `body` runs it too and
/// the window closes promptly instead of waiting on a dead app.
fn spawn_app_thread<B, N>(body: B, on_exit: N) -> std::io::Result<JoinHandle<Result<()>>>
where
    B: FnOnce() -> Result<()> + Send + 'static,
    N: FnOnce() + Send + 'static,
{
    struct OnDrop<N: FnOnce()>(Option<N>);
    impl<N: FnOnce()> Drop for OnDrop<N> {
        fn drop(&mut self) {
            if let Some(on_exit) = self.0.take() {
                on_exit();
            }
        }
    }
    std::thread::Builder::new()
        .name("gideon-app".into())
        .spawn(move || {
            let _exit = OnDrop(Some(on_exit));
            body()
        })
}

/// The app thread's outcome once the window is gone. The thread signals
/// its exit before it has quite finished, so this joins it rather than
/// trusting `is_finished` — except when `abandoned` (the close grace period
/// ran out with it still busy), where the process exit ends it instead.
fn app_thread_result(worker: JoinHandle<Result<()>>, abandoned: bool) -> Result<()> {
    if abandoned && !worker.is_finished() {
        eprintln!("gideon: the app was still busy when the window closed; quitting anyway");
        return Ok(());
    }
    worker.join().map_err(|_| anyhow!("app thread panicked"))?
}

/// `--screenshot`: run the real event loop headless, save the first frame
/// it presents, then close the input so the app exits.
fn screenshot_first_frame(
    library: PathBuf,
    profile: DeviceProfile,
    start: Option<ui::StartScreen>,
    layout: Layout,
    out: &Path,
) -> Result<()> {
    let (frame_tx, frame_rx) = mpsc::channel::<Frame>();
    let (sender, input) = input_channel();
    let worker = spawn_app_thread(
        move || {
            let sink: FrameSink = Box::new(move |frame| {
                let _ = frame_tx.send(frame);
            });
            run_app(
                &library,
                (profile.width, profile.height),
                start,
                AppLayout::fixed(layout),
                sink,
                input,
            )
        },
        || {},
    )?;
    let frame = frame_rx.recv_timeout(Duration::from_secs(120));
    drop(sender);
    let joined = app_thread_result(worker, false);
    let frame = match frame {
        Ok(frame) => frame,
        Err(_) => {
            joined?;
            return Err(anyhow!("the app exited without drawing a frame"));
        }
    };
    joined?;
    let image = image::RgbImage::from_raw(frame.width, frame.height, frame.to_rgb8())
        .context("frame has unexpected size")?;
    image.save(out)?;
    println!(
        "Rendered the first {}x{} frame ({:?} refresh) to {}",
        frame.width,
        frame.height,
        frame.mode,
        out.display()
    );
    Ok(())
}

fn run_window(
    library: PathBuf,
    panel: Option<DeviceProfile>,
    start: Option<ui::StartScreen>,
    layout: Layout,
    args: DesktopArgs,
    script: Option<ScriptJob>,
) -> Result<()> {
    let fullscreen = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut app_layout = AppLayout {
        launch_update_check: true,
        ..AppLayout::fixed(layout)
    };
    // The app thread takes `library`; the window and a script import into it.
    let window_library = library.clone();
    let scale = app_layout.scale.clone();
    let mut builder = EventLoop::<UserEvent>::with_user_event();
    {
        // Don't yank focus from the terminal that launched us.
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        builder.with_activate_ignoring_other_apps(false);
    }
    let event_loop = builder
        .build()
        .context("couldn't start the window event loop")?;
    let proxy = event_loop.create_proxy();
    app_layout.window = Some(WindowLink {
        proxy: proxy.clone(),
        fullscreen: fullscreen.clone(),
    });
    let shared = Arc::new(Mutex::new(Shared::default()));
    let (sender, input) = input_channel();
    let watch = Arc::new(desktop_script::FrameWatch::default());
    // The app's first framebuffer size: a fixed panel's right away, a
    // native window's once the window exists and has a size. Dropping the
    // sender first (no window after all) ends the app without a frame.
    let (size_tx, size_rx) = mpsc::channel::<(u32, u32)>();
    if let Some(p) = panel {
        let _ = size_tx.send((p.width, p.height));
    }

    let worker = {
        let shared = shared.clone();
        let watch = watch.clone();
        let frame_proxy = proxy.clone();
        let exit_proxy = proxy.clone();
        spawn_app_thread(
            move || {
                let Ok(size) = size_rx.recv() else {
                    return Ok(());
                };
                let sink: FrameSink = Box::new(move |frame: Frame| {
                    watch.record(frame.clone());
                    {
                        let mut s = shared.lock().unwrap();
                        let keep_full =
                            matches!(s.pending.as_ref().map(|f| f.mode), Some(RefreshMode::Full));
                        let mut frame = frame;
                        if keep_full {
                            frame.mode = RefreshMode::Full;
                        }
                        s.pending = Some(frame);
                    }
                    let _ = frame_proxy.send_event(UserEvent::Frame);
                });
                run_app(&library, size, start, app_layout, sink, input)
            },
            move || {
                let _ = exit_proxy.send_event(UserEvent::AppExited);
            },
        )?
    };

    // The script drives the app through its own clone of the window's
    // sender, then asks the window to close.
    let script_thread = match (&script, panel) {
        (Some(job), Some(profile)) => {
            let sender = sender.clone();
            let watch = watch.clone();
            let lines = job.lines.clone();
            let out_dir = job.out_dir.clone();
            let panel = (profile.width, profile.height);
            let done = proxy.clone();
            let script_library = window_library.clone();
            Some(
                std::thread::Builder::new()
                    .name("gideon-script".into())
                    .spawn(move || {
                        let result = desktop_script::Runner::new(sender, &watch, out_dir, panel)
                            .with_library(script_library)
                            .run(&lines);
                        let _ = done.send_event(UserEvent::ScriptDone);
                        result
                    })?,
            )
        }
        _ => None,
    };

    let test_sizes = std::env::var("GIDEON_DESKTOP_WINDOW")
        .ok()
        .map(|v| parse_window_sizes(&v))
        .transpose()?
        .unwrap_or_default();
    let mut window_app = WindowApp {
        panel,
        scale: args.scale,
        eink: args.eink,
        shared,
        sender: Some(sender),
        size_tx: Some(size_tx),
        window: None,
        surface: None,
        shown: None,
        flash_started: None,
        contact: None,
        cursor: (0.0, 0.0),
        modifiers: ModifiersState::empty(),
        closing_since: None,
        worker: Some(worker),
        grace_expired: false,
        exit_requested: false,
        capture: std::env::var_os("GIDEON_DESKTOP_CAPTURE").map(PathBuf::from),
        resize: ResizeDebounce::default(),
        sent_size: None,
        geometry_dir: (panel.is_none() && script.is_none()).then(data_dir),
        test_sizes: test_sizes.into(),
        next_test_size: None,
        desktop: layout == Layout::Desktop,
        ui_scale: scale,
        library: window_library,
        dropped: Vec::new(),
        fullscreen,
        _proxy: proxy,
        menu: None,
    };
    event_loop.run_app(&mut window_app)?;
    let app = window_app.finish();
    drop(window_app);
    match (script, script_thread) {
        (Some(job), Some(thread)) => {
            let result = thread.join().unwrap_or_else(|_| {
                Err(desktop_script::Failure {
                    line: 0,
                    message: "the script thread panicked".into(),
                })
            });
            finish_script(&job, result, &watch, Some(app))
        }
        _ => app,
    }
}

/// Widest frame a native window shows, as width / height. gideon's
/// screens are laid out for a portrait e-reader; given a wider window
/// they would stretch rows and shelves across it, so the frame stops at
/// this aspect and is centred at full height with neutral margins — real
/// pixels, never scaled. Narrower windows use their full width.
const NATIVE_MAX_ASPECT: f64 = 3.0 / 4.0;
/// The margins around a centred native frame: a neutral light gray, so
/// the page's white edge reads as an edge.
const MARGIN_PX: u32 = 0x00D9_D9D9;
/// Smallest native window, in points: below this the layouts crowd (row
/// labels truncate, the nav bar's tabs collide).
const MIN_WINDOW: (f64, f64) = (420.0, 560.0);
/// A new window is this fraction of the screen's height, at the
/// [`NATIVE_MAX_ASPECT`] (a portrait reading size).
const DEFAULT_WINDOW_HEIGHT: f64 = 0.85;
/// The desktop layout's opening aspect: a 16:10 landscape window, wide
/// enough for the sidebar, the list and the inspector side by side (the
/// width is capped to the screen).
const DESKTOP_ASPECT: f64 = 1.6;
/// The narrowest window (points) the desktop layout shows its full sidebar
/// in; see `ui::desk`.
#[cfg(test)]
const FULL_SIDEBAR_POINTS: f64 = 980.0;
/// Room the menu bar takes at the top of a screen (a notched MacBook's is
/// the tallest), in points.
const MENU_BAR_PT: f64 = 38.0;
/// A window's title bar, in points.
const TITLE_BAR_PT: f64 = 28.0;
/// A live resize is laid out once the window has stopped changing for
/// this long…
const RESIZE_SETTLE: Duration = Duration::from_millis(80);
/// …or, during a long continuous drag, at least this often.
const RESIZE_MAX_WAIT: Duration = Duration::from_millis(250);
/// `GIDEON_DESKTOP_WINDOW`'s later sizes are applied this far apart.
const TEST_SIZE_INTERVAL: Duration = Duration::from_millis(1500);
/// File in the data dir with the native window's last frame: `x y w h`,
/// the outer position in physical pixels and the inner size in points.
const WINDOW_GEOMETRY_FILE: &str = "desktop-window";
/// The same for the desktop (Library) layout. A layout keeps its own size:
/// the Library wants a wide window, the native Kobo layout a portrait one,
/// and switching between them should not hand either the other's shape.
const DESK_WINDOW_GEOMETRY_FILE: &str = "desktop-window-library";

fn geometry_file(desktop: bool) -> &'static str {
    if desktop {
        DESK_WINDOW_GEOMETRY_FILE
    } else {
        WINDOW_GEOMETRY_FILE
    }
}

/// The framebuffer for a native window whose content area is `window`
/// physical pixels: all of it, except that a window wider than
/// [`NATIVE_MAX_ASPECT`] gets a frame of that aspect at full height.
fn native_frame((width, height): (u32, u32), desktop: bool) -> (u32, u32) {
    if desktop {
        // The desktop layout is made for the whole window.
        return (width.max(1), height.max(1));
    }
    let widest = (f64::from(height) * NATIVE_MAX_ASPECT).round() as u32;
    (width.min(widest).max(1), height.max(1))
}

/// Physical pixels for a size in points at a display's scale factor.
fn to_physical((width, height): (f64, f64), scale: f64) -> (u32, u32) {
    let px = |v: f64| (v * scale).round().max(1.0) as u32;
    (px(width), px(height))
}

/// `GIDEON_DESKTOP_WINDOW=WxH[,WxH…]` (points): the native window opens at
/// the first size and takes each later one in turn, [`TEST_SIZE_INTERVAL`]
/// apart — a hook for checking resizes without touching the window.
fn parse_window_sizes(text: &str) -> Result<Vec<(f64, f64)>> {
    text.split(',')
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            parse_size(s)
                .map(|(w, h)| (f64::from(w), f64::from(h)))
                .context("GIDEON_DESKTOP_WINDOW")
        })
        .collect()
}

/// Where and how big the native window was when it last closed.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WindowGeometry {
    /// Outer top-left corner, physical pixels (global desktop space).
    x: i32,
    y: i32,
    /// Content size, points.
    width: f64,
    height: f64,
}

fn read_window_geometry(dir: &Path, desktop: bool) -> Option<WindowGeometry> {
    // Before the layouts kept separate frames there was only the one file,
    // and the app (the desktop layout) wrote it: start from that.
    let text = std::fs::read_to_string(dir.join(geometry_file(desktop)))
        .or_else(|e| {
            if desktop {
                std::fs::read_to_string(dir.join(WINDOW_GEOMETRY_FILE))
            } else {
                Err(e)
            }
        })
        .ok()?;
    let mut it = text.split_whitespace();
    let geometry = WindowGeometry {
        x: it.next()?.parse().ok()?,
        y: it.next()?.parse().ok()?,
        width: it.next()?.parse().ok()?,
        height: it.next()?.parse().ok()?,
    };
    (geometry.width.is_finite() && geometry.height.is_finite()).then_some(geometry)
}

fn store_window_geometry(dir: &Path, desktop: bool, g: WindowGeometry) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(
        dir.join(geometry_file(desktop)),
        format!("{} {} {:.0} {:.0}\n", g.x, g.y, g.width, g.height),
    )?;
    Ok(())
}

/// A screen, as winit reports it: physical pixels and the scale factor.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ScreenRect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
}

impl ScreenRect {
    fn of(m: &MonitorHandle) -> Self {
        let (p, s) = (m.position(), m.size());
        Self {
            x: p.x,
            y: p.y,
            width: s.width,
            height: s.height,
            scale: m.scale_factor(),
        }
    }

    fn contains(&self, x: i32, y: i32) -> bool {
        let (x, y) = (i64::from(x), i64::from(y));
        let (left, top) = (i64::from(self.x), i64::from(self.y));
        (left..left + i64::from(self.width)).contains(&x)
            && (top..top + i64::from(self.height)).contains(&y)
    }

    /// The screen in points.
    fn logical(&self) -> (f64, f64) {
        (
            f64::from(self.width) / self.scale,
            f64::from(self.height) / self.scale,
        )
    }
}

/// The native window's opening size (points) and outer position (physical
/// pixels; `None` leaves it to macOS): `requested` (the test hook) or the
/// `stored` size, else [`DEFAULT_WINDOW_HEIGHT`] of the screen at
/// `aspect` ([`NATIVE_MAX_ASPECT`] for the Kobo layout, [`DESKTOP_ASPECT`]
/// for the desktop layout); never smaller than [`MIN_WINDOW`] and always on
/// the visible part of a screen — the stored one's if it still exists
/// (a monitor may have been unplugged since), else the main one.
fn place_window(
    stored: Option<WindowGeometry>,
    requested: Option<(f64, f64)>,
    screens: &[ScreenRect],
    main: Option<ScreenRect>,
    aspect: f64,
) -> ((f64, f64), Option<(i32, i32)>) {
    let on_screen = stored.and_then(|g| screens.iter().copied().find(|s| s.contains(g.x, g.y)));
    let Some(screen) = on_screen.or(main).or_else(|| screens.first().copied()) else {
        let size = requested.unwrap_or((600.0, 800.0));
        return ((size.0.max(MIN_WINDOW.0), size.1.max(MIN_WINDOW.1)), None);
    };
    let (screen_w, screen_h) = screen.logical();
    // The visible area below the menu bar, less the title bar.
    let (max_w, max_h) = (screen_w, (screen_h - MENU_BAR_PT - TITLE_BAR_PT).max(1.0));
    let (w, h) = requested
        .or(stored.map(|g| (g.width, g.height)))
        .unwrap_or_else(|| {
            let h = screen_h * DEFAULT_WINDOW_HEIGHT;
            (h * aspect, h)
        });
    let w = w.min(max_w).max(MIN_WINDOW.0.min(max_w));
    let h = h.min(max_h).max(MIN_WINDOW.1.min(max_h));

    // Physical extent of the whole window, and the visible area for it.
    let (outer_w, outer_h) = to_physical((w, h + TITLE_BAR_PT), screen.scale);
    let top = screen.y + (MENU_BAR_PT * screen.scale).round() as i32;
    let left = screen.x;
    let right = screen.x + screen.width as i32 - outer_w as i32;
    let bottom = screen.y + screen.height as i32 - outer_h as i32;
    let (x, y) = match (stored, on_screen) {
        (Some(g), Some(_)) => (g.x, g.y),
        _ => (
            screen.x + (screen.width as i32 - outer_w as i32) / 2,
            top + (bottom - top) / 2,
        ),
    };
    let x = x.min(right).max(left);
    let y = y.min(bottom).max(top);
    ((w, h), Some((x, y)))
}

/// Coalesces a live resize: the window reports every step of a drag, the
/// app lays out once the size settles ([`RESIZE_SETTLE`]), or every
/// [`RESIZE_MAX_WAIT`] while the drag goes on.
#[derive(Debug, Default)]
struct ResizeDebounce {
    /// The newest size, when the burst began, and when it last changed.
    pending: Option<((u32, u32), Instant, Instant)>,
}

impl ResizeDebounce {
    fn note(&mut self, size: (u32, u32), now: Instant) {
        let first = self.pending.map_or(now, |(_, first, _)| first);
        self.pending = Some((size, first, now));
    }

    fn due_at(&self) -> Option<Instant> {
        self.pending
            .map(|(_, first, last)| (last + RESIZE_SETTLE).min(first + RESIZE_MAX_WAIT))
    }

    /// The size to lay out now, if one is due.
    fn take_due(&mut self, now: Instant) -> Option<(u32, u32)> {
        if self.due_at().is_some_and(|due| due <= now) {
            self.pending.take().map(|(size, _, _)| size)
        } else {
            None
        }
    }
}

/// Copy dropped files into the library and say what arrived, as the app
/// hears it. Shared by the window and the `drop` script command.
pub(crate) fn import_dropped(files: &[PathBuf], library: &Path) -> PointerEvent {
    let books = ui::books_dir_for(library);
    let got = crate::import::import_files(files, library, &books);
    for (file, why) in &got.skipped {
        eprintln!("gideon: not imported: {} ({why})", file.display());
    }
    PointerEvent::Imported {
        manga: u32::try_from(got.manga).unwrap_or(u32::MAX),
        books: u32::try_from(got.books).unwrap_or(u32::MAX),
    }
}

/// What the app thread tells the window.
#[derive(Debug)]
enum UserEvent {
    /// A new frame is waiting in [`Shared`].
    Frame,
    /// The app loop ended (closed from the UI, or after the window closed).
    AppExited,
    /// The `--script` finished: close the window.
    ScriptDone,
    /// A menu bar item was chosen (its id).
    Menu(String),
    /// The desktop layout: show this pointer.
    Cursor(ui::DeskCursor),
    /// The desktop layout: show or hide the pointer.
    CursorVisible(bool),
    /// The desktop layout: enter or leave full screen.
    Fullscreen(bool),
}

/// The newest frame not yet presented. Frames replace each other (only the
/// latest matters), but a Full refresh is never downgraded by a Partial that
/// lands before the window caught up, so `--eink` still flashes.
#[derive(Default)]
struct Shared {
    pending: Option<Frame>,
}

struct WindowApp {
    /// The emulated Kobo panel, or `None` for a native window.
    panel: Option<DeviceProfile>,
    scale: Option<f64>,
    eink: bool,
    shared: Arc<Mutex<Shared>>,
    /// Input to the app; `None` once the window asked to close.
    sender: Option<PointerSender>,
    /// Hands a native window's first framebuffer size to the app thread.
    size_tx: Option<mpsc::Sender<(u32, u32)>>,
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    /// The frame on screen.
    shown: Option<Frame>,
    /// When the current `--eink` flash began.
    flash_started: Option<Instant>,
    /// Left mouse button held: a finger on the panel, at this panel point.
    contact: Option<(u32, u32)>,
    /// Last cursor position, in window pixels.
    cursor: (f64, f64),
    modifiers: ModifiersState,
    closing_since: Option<Instant>,
    /// The app thread, until its result is collected.
    worker: Option<JoinHandle<Result<()>>>,
    /// The close grace period ran out with the app still busy.
    grace_expired: bool,
    /// We asked the event loop to exit (as opposed to AppKit terminating
    /// the app from its Quit menu item).
    exit_requested: bool,
    /// `GIDEON_DESKTOP_CAPTURE=out.png`: save every presented window buffer.
    capture: Option<PathBuf>,
    /// Native: window size changes not yet handed to the app.
    resize: ResizeDebounce,
    /// Native: the framebuffer size the app was last given.
    sent_size: Option<(u32, u32)>,
    /// Native, unscripted: where the window's frame is remembered.
    geometry_dir: Option<PathBuf>,
    /// `GIDEON_DESKTOP_WINDOW` sizes still to apply (points).
    test_sizes: std::collections::VecDeque<(f64, f64)>,
    next_test_size: Option<Instant>,
    /// The desktop layout: the frame is the whole window, and the mouse
    /// wheel, hover, right button and keyboard reach the app as themselves.
    desktop: bool,
    /// The window's scale factor, for the desktop layout's points.
    ui_scale: SharedScale,
    /// The manga library, where dropped files are copied.
    library: PathBuf,
    /// Files dropped since the event loop last went idle: one drag of
    /// several files is one import.
    dropped: Vec<PathBuf>,
    /// Whether the window is full screen, shared with the app thread.
    fullscreen: Arc<std::sync::atomic::AtomicBool>,
    _proxy: EventLoopProxy<UserEvent>,
    /// The desktop layout's menu bar, kept alive while it shows.
    menu: Option<muda::Menu>,
}

/// What the window should paint right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Paint {
    Black,
    White,
    Frame,
}

/// The `--eink` flash: black, then white, then the frame.
fn flash_phase(started: Option<Instant>, now: Instant) -> Paint {
    match started.map(|s| now.saturating_duration_since(s)) {
        Some(t) if t < FLASH_PHASE => Paint::Black,
        Some(t) if t < FLASH_PHASE * 2 => Paint::White,
        _ => Paint::Frame,
    }
}

/// Native: copy `frame` 1:1 into a `window`-sized buffer, centred (see
/// [`frame_offset`]) on [`MARGIN_PX`]. A frame larger than the window —
/// the last one, while a shrink is still being laid out — is cropped
/// from its top-left corner, matching [`window_to_frame`].
fn paint_native(buffer: &mut [u32], (bw, bh): (u32, u32), frame: &Frame) {
    let (fw, fh) = (frame.width, frame.height);
    if (fw, fh) != (bw, bh) {
        buffer.fill(MARGIN_PX);
    }
    let (ox, oy) = frame_offset((bw, bh), (fw, fh));
    let (copy_w, copy_h) = (fw.min(bw) as usize, fh.min(bh) as usize);
    for row in 0..copy_h {
        let src = &frame.pixels[row * fw as usize..][..copy_w];
        let dst_start = (oy as usize + row) * bw as usize + ox as usize;
        buffer[dst_start..dst_start + copy_w].copy_from_slice(src);
    }
}

/// Kobo emulation: nearest-neighbour scale of the panel into the window
/// (pixel-exact at --scale 0.5 on a 2x Retina screen).
fn paint_scaled(buffer: &mut [u32], (bw, bh): (u32, u32), frame: &Frame) {
    let (bw, bh) = (bw as usize, bh as usize);
    let (fw, fh) = (frame.width as usize, frame.height as usize);
    let xs: Vec<usize> = (0..bw).map(|x| x * fw / bw).collect();
    for y in 0..bh {
        let src = &frame.pixels[(y * fh / bh) * fw..][..fw];
        let dst = &mut buffer[y * bw..][..bw];
        for (d, &sx) in dst.iter_mut().zip(&xs) {
            *d = src[sx];
        }
    }
}

/// The page key a desktop key stands for, as the evdev code a Bluetooth
/// remote would send (`gesture::remote_key_to_page` decides the direction).
fn remote_key(code: KeyCode) -> Option<u16> {
    Some(match code {
        KeyCode::ArrowLeft => gesture::KEY_LEFT,
        KeyCode::ArrowRight => gesture::KEY_RIGHT,
        KeyCode::ArrowUp => gesture::KEY_UP,
        KeyCode::ArrowDown => gesture::KEY_DOWN,
        KeyCode::PageUp => gesture::KEY_PAGEUP,
        KeyCode::PageDown => gesture::KEY_PAGEDOWN,
        KeyCode::Space => gesture::KEY_SPACE,
        KeyCode::Enter => gesture::KEY_ENTER,
        _ => return None,
    })
}

/// A desktop-layout key. Named keys by their physical code; characters by
/// the text the keyboard layout typed, except under ⌘ (whose shortcuts are
/// matched by key position, as AppKit's menus are for these letters).
fn desk_key(code: KeyCode, text: Option<&str>, mods: Mods) -> Option<DeskKey> {
    Some(match code {
        KeyCode::ArrowUp => DeskKey::Up,
        KeyCode::ArrowDown => DeskKey::Down,
        KeyCode::ArrowLeft => DeskKey::Left,
        KeyCode::ArrowRight => DeskKey::Right,
        KeyCode::Enter | KeyCode::NumpadEnter => DeskKey::Enter,
        KeyCode::Escape => DeskKey::Escape,
        KeyCode::Tab => DeskKey::Tab,
        KeyCode::Backspace => DeskKey::Backspace,
        KeyCode::Delete => DeskKey::Delete,
        KeyCode::Space => DeskKey::Space,
        KeyCode::PageUp => DeskKey::PageUp,
        KeyCode::PageDown => DeskKey::PageDown,
        KeyCode::Home => DeskKey::Home,
        KeyCode::End => DeskKey::End,
        _ if mods.cmd || mods.ctrl => DeskKey::Char(code_char(code)?),
        _ => {
            let mut chars = text?.chars().filter(|c| !c.is_control());
            let c = chars.next()?;
            DeskKey::Char(c)
        }
    })
}

/// A key whose text is more than one character (some layouts type two at
/// once): typed as text, since no single [`DeskKey::Char`] can carry it.
/// `None` for everything else, which [`desk_key`] maps.
fn typed_text(code: KeyCode, text: Option<&str>, mods: Mods) -> Option<Vec<char>> {
    if mods.cmd || mods.ctrl || matches!(code, KeyCode::Space | KeyCode::Tab) {
        return None;
    }
    let chars: Vec<char> = text?.chars().filter(|c| !c.is_control()).collect();
    (chars.len() > 1).then_some(chars)
}

/// The unshifted US character a key position stands for.
fn code_char(code: KeyCode) -> Option<char> {
    let s = format!("{code:?}");
    if let Some(l) = s.strip_prefix("Key") {
        return l.chars().next().map(|c| c.to_ascii_lowercase());
    }
    if let Some(d) = s.strip_prefix("Digit") {
        return d.chars().next();
    }
    Some(match code {
        KeyCode::Comma => ',',
        KeyCode::Period => '.',
        KeyCode::Slash => '/',
        KeyCode::BracketLeft => '[',
        KeyCode::BracketRight => ']',
        KeyCode::Minus => '-',
        KeyCode::Equal => '=',
        KeyCode::Semicolon => ';',
        KeyCode::Quote => '\'',
        KeyCode::Backslash => '\\',
        _ => return None,
    })
}

/// A wheel or trackpad scroll in frame pixels; positive reveals what is
/// below. A mouse wheel notch is 40 points (AppKit's line scroll).
fn wheel_pixels(delta: MouseScrollDelta, scale: f64) -> i32 {
    match delta {
        MouseScrollDelta::LineDelta(_, y) => (-y as f64 * 40.0 * scale).round() as i32,
        MouseScrollDelta::PixelDelta(p) => (-p.y).round() as i32,
    }
}

/// What a left-button change means to the app. `contact` is the finger
/// on the panel (its last point), if any. A release outside the window can
/// get lost, leaving a contact stuck down; the next press then lifts it
/// first, so that press starts a gesture of its own.
fn left_button(
    contact: &mut Option<(u32, u32)>,
    state: ElementState,
    at: (u32, u32),
) -> Vec<PointerEvent> {
    let (x, y) = at;
    match state {
        ElementState::Pressed => {
            let mut events = Vec::new();
            if let Some((lx, ly)) = contact.take() {
                events.push(PointerEvent::Up { x: lx, y: ly });
            }
            *contact = Some(at);
            events.push(PointerEvent::Down { x, y });
            events
        }
        ElementState::Released => match contact.take() {
            Some(_) => vec![PointerEvent::Up { x, y }],
            None => Vec::new(),
        },
    }
}

/// Wait up to `grace` for the app thread to finish; true if it did.
fn wait_for_app(worker: &JoinHandle<Result<()>>, grace: Duration) -> bool {
    let deadline = Instant::now() + grace;
    while !worker.is_finished() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

impl WindowApp {
    /// The app thread's result, once the event loop is done.
    fn finish(&mut self) -> Result<()> {
        match self.worker.take() {
            Some(worker) => app_thread_result(worker, self.grace_expired),
            None => Ok(()),
        }
    }

    /// Enter or leave macOS full screen: the window's own Space, as the
    /// green button does (winit's borderless full screen on macOS is the
    /// native `toggleFullScreen:`).
    fn set_fullscreen(&mut self, on: bool) {
        if let Some(w) = &self.window {
            w.set_fullscreen(on.then_some(Fullscreen::Borderless(None)));
            self.fullscreen.store(
                w.fullscreen().is_some(),
                std::sync::atomic::Ordering::Relaxed,
            );
        }
    }

    fn exit(&mut self, event_loop: &ActiveEventLoop) {
        self.save_geometry();
        self.exit_requested = true;
        event_loop.exit();
    }

    fn send(&self, event: PointerEvent) {
        if let Some(sender) = &self.sender {
            sender.send(event);
        }
    }

    fn window_size(&self) -> (u32, u32) {
        let size = self
            .window
            .as_ref()
            .map(|w| w.inner_size())
            .unwrap_or_default();
        (size.width, size.height)
    }

    /// The cursor in app (frame) coordinates. Native: 1:1 with the frame
    /// on screen; `None` on a margin, or before the first frame, unless
    /// `clamp` (a drag already on the frame keeps reporting its edge).
    /// Kobo emulation: scaled to the panel, always on it.
    fn frame_point(&self, clamp: bool) -> Option<(u32, u32)> {
        let window = self.window_size();
        if let Some(panel) = self.panel {
            return Some(window_to_screen(
                self.cursor,
                window,
                (panel.width, panel.height),
            ));
        }
        let frame = self.shown.as_ref().map(|f| (f.width, f.height))?;
        if clamp {
            Some(window_to_frame_clamped(self.cursor, window, frame))
        } else {
            window_to_frame(self.cursor, window, frame)
        }
    }

    /// The menu bar (desktop layout): its items arrive as
    /// [`UserEvent::Menu`] on the event loop.
    fn install_menu(&mut self) {
        let proxy = Mutex::new(self._proxy.clone());
        muda::MenuEvent::set_event_handler(Some(std::sync::Arc::new(
            move |event: muda::MenuEvent| {
                if let Ok(proxy) = proxy.lock() {
                    let _ = proxy.send_event(UserEvent::Menu(event.id.0));
                }
            },
        )));
        match crate::desktop_menu::install() {
            Ok(menu) => self.menu = Some(menu),
            Err(e) => eprintln!("gideon: couldn't build the menu bar: {e}"),
        }
    }

    /// Ask the app to close: closing its input ends `UiApp::run` with
    /// `Exit::Close`. The loop exits when the app reports back (or after
    /// a grace period, if it is stuck in something slow).
    fn close(&mut self, event_loop: &ActiveEventLoop) {
        self.save_geometry();
        self.sender = None;
        self.size_tx = None;
        if let Some(w) = &self.window {
            w.set_visible(false);
        }
        if self.closing_since.is_none() {
            self.closing_since = Some(Instant::now());
            event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + CLOSE_GRACE));
        }
    }

    /// Remember a native window's frame for the next launch (once, while
    /// it is still on screen).
    fn save_geometry(&mut self) {
        let (Some(dir), Some(window)) = (self.geometry_dir.take(), self.window.as_ref()) else {
            return;
        };
        // Full screen is the screen's size, not the window's.
        if window.fullscreen().is_some() {
            return;
        }
        let Ok(position) = window.outer_position() else {
            return;
        };
        let size: LogicalSize<f64> = window.inner_size().to_logical(window.scale_factor());
        let geometry = WindowGeometry {
            x: position.x,
            y: position.y,
            width: size.width,
            height: size.height,
        };
        if let Err(e) = store_window_geometry(&dir, self.desktop, geometry) {
            eprintln!("gideon: couldn't save the window size: {e:#}");
        }
    }

    fn default_scale(&self, event_loop: &ActiveEventLoop, panel: DeviceProfile) -> f64 {
        let fit = event_loop
            .primary_monitor()
            .map(|m| {
                let logical_h = m.size().height as f64 / m.scale_factor();
                // Leave room for the menu bar and the title bar.
                (logical_h - 120.0) / f64::from(panel.height)
            })
            .unwrap_or(0.5);
        fit.clamp(0.2, 0.5)
    }

    /// Native: the window changed size (a drag, the green button, a move
    /// to a screen with another scale factor). Repaint the frame we have
    /// now, centred, and lay the app out for the new size once it settles.
    fn window_resized(&mut self, event_loop: &ActiveEventLoop) {
        if self.panel.is_some() {
            return;
        }
        let now = Instant::now();
        self.resize
            .note(native_frame(self.window_size(), self.desktop), now);
        self.flush_resize(now);
        if let Some(w) = &self.window {
            w.request_redraw();
        }
        self.schedule(event_loop);
    }

    /// Hand a settled window size to the app (unless it already has it).
    fn flush_resize(&mut self, now: Instant) {
        let Some((width, height)) = self.resize.take_due(now) else {
            return;
        };
        if self.sent_size == Some((width, height)) {
            return;
        }
        if let Some(tx) = &self.size_tx {
            // Not started yet: this is its first size.
            if tx.send((width, height)).is_ok() {
                self.size_tx = None;
            }
        } else {
            self.send(PointerEvent::Resize { width, height });
        }
        self.sent_size = Some((width, height));
    }

    fn redraw(&mut self) {
        let (Some(window), Some(surface)) = (self.window.as_ref(), self.surface.as_mut()) else {
            return;
        };
        let size = window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            return;
        };
        if surface.resize(w, h).is_err() {
            return;
        }
        let Ok(mut buffer) = surface.buffer_mut() else {
            return;
        };
        let window_px = (size.width, size.height);
        match (flash_phase(self.flash_started, Instant::now()), &self.shown) {
            (Paint::Black, _) => buffer.fill(0x0000_0000),
            (Paint::White, _) => buffer.fill(0x00FF_FFFF),
            (Paint::Frame, None) if self.panel.is_none() => buffer.fill(MARGIN_PX),
            (Paint::Frame, None) => buffer.fill(0x00FF_FFFF),
            (Paint::Frame, Some(frame)) if self.panel.is_none() => {
                paint_native(&mut buffer, window_px, frame)
            }
            (Paint::Frame, Some(frame)) => paint_scaled(&mut buffer, window_px, frame),
        }
        if let Some(path) = &self.capture {
            // Debug aid: what the window shows, without needing macOS
            // screen-recording permission.
            let rgb: Vec<u8> = buffer
                .iter()
                .flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8])
                .collect();
            if let Some(img) = image::RgbImage::from_raw(size.width, size.height, rgb) {
                let _ = img.save(path);
            }
        }
        let _ = buffer.present();
    }

    /// Keep the event loop awake for whatever comes due next: a flash
    /// phase change, a settling resize, the next test size.
    fn schedule(&self, event_loop: &ActiveEventLoop) {
        if self.closing_since.is_some() {
            return;
        }
        let flash = self.flash_started.and_then(|started| {
            match flash_phase(Some(started), Instant::now()) {
                Paint::Black => Some(started + FLASH_PHASE),
                Paint::White => Some(started + FLASH_PHASE * 2),
                Paint::Frame => None,
            }
        });
        let next = [flash, self.resize.due_at(), self.next_test_size]
            .into_iter()
            .flatten()
            .min();
        event_loop.set_control_flow(match next {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        });
    }

    /// `GIDEON_DESKTOP_WINDOW`: apply the next size once it is due.
    fn apply_test_size(&mut self, now: Instant) {
        if self.next_test_size.is_none_or(|at| at > now) {
            return;
        }
        self.next_test_size = None;
        if let (Some((w, h)), Some(window)) = (self.test_sizes.pop_front(), &self.window) {
            eprintln!("gideon: GIDEON_DESKTOP_WINDOW: resizing to {w}x{h} points");
            let _ = window.request_inner_size(LogicalSize::new(w, h));
            if !self.test_sizes.is_empty() {
                self.next_test_size = Some(now + TEST_SIZE_INTERVAL);
            }
        }
    }

    /// The window for a native run: resizable, at the remembered (or a
    /// portrait default) size on a visible screen.
    fn native_attributes(
        &mut self,
        event_loop: &ActiveEventLoop,
    ) -> winit::window::WindowAttributes {
        let desktop = self.desktop;
        let stored = self
            .geometry_dir
            .as_deref()
            .and_then(|dir| read_window_geometry(dir, desktop));
        let requested = self.test_sizes.pop_front();
        let screens: Vec<ScreenRect> = event_loop
            .available_monitors()
            .map(|m| ScreenRect::of(&m))
            .collect();
        let main = event_loop.primary_monitor().map(|m| ScreenRect::of(&m));
        let ((w, h), position) = place_window(
            stored,
            requested,
            &screens,
            main,
            if self.desktop {
                DESKTOP_ASPECT
            } else {
                NATIVE_MAX_ASPECT
            },
        );
        let mut attrs = Window::default_attributes()
            .with_title("gideon")
            .with_inner_size(LogicalSize::new(w, h))
            .with_min_inner_size(LogicalSize::new(MIN_WINDOW.0, MIN_WINDOW.1))
            .with_resizable(true);
        if let Some((x, y)) = position {
            attrs = attrs.with_position(PhysicalPosition::new(x, y));
        }
        attrs
    }
}

impl ApplicationHandler<UserEvent> for WindowApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = match self.panel {
            Some(panel) => {
                let scale = self
                    .scale
                    .unwrap_or_else(|| self.default_scale(event_loop, panel));
                Window::default_attributes()
                    .with_title(format!(
                        "gideon — {} ({}x{})",
                        panel.name, panel.width, panel.height
                    ))
                    .with_inner_size(LogicalSize::new(
                        f64::from(panel.width) * scale,
                        f64::from(panel.height) * scale,
                    ))
                    .with_resizable(false)
            }
            None => self.native_attributes(event_loop),
        }
        .with_active(false);
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                eprintln!("gideon: couldn't open a window: {e}");
                self.close(event_loop);
                return;
            }
        };
        let surface = softbuffer::Context::new(window.clone())
            .and_then(|ctx| softbuffer::Surface::new(&ctx, window.clone()));
        match surface {
            Ok(s) => self.surface = Some(s),
            Err(e) => {
                eprintln!("gideon: couldn't create a drawing surface: {e}");
                self.close(event_loop);
                return;
            }
        }
        self.ui_scale.set(window.scale_factor());
        // The desktop layout's text fields take the input method's text:
        // dead-key accents and CJK conversions arrive as `Ime::Commit`.
        // Plain keys still come as key events (winit forwards any key the
        // input method did not compose).
        if self.desktop {
            window.set_ime_allowed(true);
            // Appearance → System follows macOS from the first frame.
            let dark = window.theme() == Some(winit::window::Theme::Dark);
            self.send(PointerEvent::Appearance { dark });
        }
        self.window = Some(window.clone());
        if self.desktop && self.menu.is_none() {
            self.install_menu();
        }
        if self.panel.is_none() {
            // The app's first size: the window's, at once.
            let PhysicalSize { width, height } = window.inner_size();
            let now = Instant::now();
            self.resize
                .note(native_frame((width, height), self.desktop), now);
            self.flush_resize(now + RESIZE_MAX_WAIT);
        }
        window.request_redraw();
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Frame => {
                let frame = self.shared.lock().unwrap().pending.take();
                if let Some(frame) = frame {
                    if self.eink && frame.mode == RefreshMode::Full {
                        self.flash_started = Some(Instant::now());
                    }
                    if self.shown.is_none() && !self.test_sizes.is_empty() {
                        self.next_test_size = Some(Instant::now() + TEST_SIZE_INTERVAL);
                    }
                    self.shown = Some(frame);
                    if let Some(w) = &self.window {
                        w.request_redraw();
                    }
                    self.schedule(event_loop);
                }
            }
            UserEvent::AppExited => self.exit(event_loop),
            UserEvent::ScriptDone => self.close(event_loop),
            UserEvent::Menu(id) => match crate::desktop_menu::action(&id) {
                Some(crate::desktop_menu::MenuAction::Close) => self.close(event_loop),
                Some(crate::desktop_menu::MenuAction::Key(key, mods)) => {
                    self.send(PointerEvent::DeskKey { key, mods });
                }
                None => {}
            },
            UserEvent::Cursor(cursor) => {
                if let Some(w) = &self.window {
                    // winit only touches AppKit when the shape changes.
                    w.set_cursor(cursor_icon(cursor));
                }
            }
            UserEvent::CursorVisible(visible) => {
                if let Some(w) = &self.window {
                    w.set_cursor_visible(visible);
                }
            }
            UserEvent::Fullscreen(on) => self.set_fullscreen(on),
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        if self.dropped.is_empty() {
            return;
        }
        let files = std::mem::take(&mut self.dropped);
        let Some(sender) = self.sender.clone() else {
            return;
        };
        let library = self.library.clone();
        // Copying a large archive must not stall the window.
        let _ = std::thread::Builder::new()
            .name("gideon-import".into())
            .spawn(move || {
                sender.send(import_dropped(&files, &library));
            });
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        if let StartCause::ResumeTimeReached { .. } = cause {
            if let Some(since) = self.closing_since {
                if since.elapsed() >= CLOSE_GRACE {
                    self.grace_expired = true;
                    self.exit(event_loop);
                }
                return;
            }
            let now = Instant::now();
            self.flush_resize(now);
            self.apply_test_size(now);
            if let Some(w) = &self.window {
                w.request_redraw();
            }
            self.schedule(event_loop);
        }
    }

    /// The loop is ending. Normally because we asked (the app exited, or
    /// the grace period ran out); but the default macOS app menu's Quit
    /// (Cmd-Q, or Quit from the Dock) goes to `NSApplication terminate:`,
    /// which ends the process right after this returns — `run_app` never
    /// returns, so nothing after it runs. Give the app the same close and
    /// grace period here, and exit with its result.
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        if self.exit_requested {
            return;
        }
        self.save_geometry();
        self.sender = None;
        self.size_tx = None;
        if let Some(worker) = &self.worker {
            self.grace_expired = !wait_for_app(worker, CLOSE_GRACE);
        }
        let code = match self.finish() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("Error: {e:?}");
                1
            }
        };
        std::process::exit(code);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => self.close(event_loop),
            WindowEvent::DroppedFile(path) if self.desktop => self.dropped.push(path),
            WindowEvent::RedrawRequested => self.redraw(),
            // A move to a screen with another scale factor changes the
            // physical size too (a Resized follows): re-render sharp.
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(w) = &self.window {
                    self.ui_scale.set(w.scale_factor());
                    // The green button goes full screen without asking us.
                    self.fullscreen.store(
                        w.fullscreen().is_some(),
                        std::sync::atomic::Ordering::Relaxed,
                    );
                }
                self.window_resized(event_loop)
            }
            // macOS switched light/dark: Appearance → System repaints.
            WindowEvent::ThemeChanged(theme) if self.desktop => {
                self.send(PointerEvent::Appearance {
                    dark: theme == winit::window::Theme::Dark,
                });
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = (position.x, position.y);
                if self.contact.is_some() {
                    if let Some((x, y)) = self.frame_point(true) {
                        self.contact = Some((x, y));
                        self.send(PointerEvent::Move { x, y });
                    }
                } else if self.desktop {
                    if let Some((x, y)) = self.frame_point(false) {
                        self.send(PointerEvent::Hover { x, y });
                    }
                }
            }
            // The desktop layout: a right-click (or a control-click) is a
            // context click, the wheel and trackpad scroll.
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Right,
                ..
            } if self.desktop => {
                if let Some((x, y)) = self.frame_point(false) {
                    self.send(PointerEvent::Secondary { x, y });
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } if self.desktop && self.modifiers.control_key() => {
                if let Some((x, y)) = self.frame_point(false) {
                    self.send(PointerEvent::Secondary { x, y });
                }
            }
            WindowEvent::MouseWheel { delta, .. } if self.desktop => {
                if let Some((x, y)) = self.frame_point(false) {
                    let scale = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
                    let dy = wheel_pixels(delta, scale);
                    if dy != 0 {
                        self.send(PointerEvent::Wheel { x, y, dy });
                    }
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                // A press on a margin is no touch; a release ends the
                // contact wherever it is.
                let at = self.frame_point(state == ElementState::Released);
                if let Some(at) = at {
                    for event in left_button(&mut self.contact, state, at) {
                        self.send(event);
                    }
                }
            }
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        physical_key: PhysicalKey::Code(code),
                        state: ElementState::Pressed,
                        text,
                        ..
                    },
                ..
            } if self.desktop => {
                let m = self.modifiers;
                let mods = Mods {
                    cmd: m.super_key(),
                    shift: m.shift_key(),
                    alt: m.alt_key(),
                    ctrl: m.control_key(),
                };
                // ⌘W and ⌘Q close; Esc is the app's Back and never quits.
                // ⌃⌘F is the Mac's full screen, on every screen: the View
                // menu's Enter Full Screen when the menu bar is up, here
                // otherwise.
                if mods.cmd && matches!(code, KeyCode::KeyW | KeyCode::KeyQ) {
                    self.close(event_loop);
                } else if mods.cmd && mods.ctrl && code == KeyCode::KeyF {
                    // Never the app's (a ⌘ shortcut would leave the reader).
                    if self.menu.is_none() {
                        let on = self
                            .window
                            .as_ref()
                            .is_some_and(|w| w.fullscreen().is_none());
                        self.set_fullscreen(on);
                    }
                } else if let Some(chars) = typed_text(code, text.as_deref(), mods) {
                    for ch in chars {
                        self.send(PointerEvent::Text(ch));
                    }
                } else if let Some(key) = desk_key(code, text.as_deref(), mods) {
                    self.send(PointerEvent::DeskKey { key, mods });
                }
            }
            // An input method finished composing (an accent from a dead
            // key, a CJK conversion): type what it produced.
            WindowEvent::Ime(Ime::Commit(text)) if self.desktop => {
                for ch in text.chars().filter(|c| !c.is_control()) {
                    self.send(PointerEvent::Text(ch));
                }
            }
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        physical_key: PhysicalKey::Code(code),
                        state: ElementState::Pressed,
                        repeat: false,
                        ..
                    },
                ..
            } => {
                let cmd = self.modifiers.super_key();
                match code {
                    KeyCode::Escape => self.close(event_loop),
                    KeyCode::KeyW | KeyCode::KeyQ if cmd => self.close(event_loop),
                    other => {
                        if let Some(key) = remote_key(other) {
                            self.send(PointerEvent::Key(key));
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_app_is_built_without_updates() {
        // Its updater would install the Kobo ARM binary over this one.
        let dir = tempfile::tempdir().unwrap();
        let (_sender, input) = input_channel();
        let display = DesktopDisplay::new(600, 800, Box::new(|_| {}));
        let app = build_app(display, input, dir.path(), None, dir.path(), false);
        assert!(!app.updates_enabled());
        assert!(app.dmg_updates_enabled(), "the .dmg updater replaces it");
    }

    #[test]
    fn restart_builds_a_fresh_app_that_lands_on_the_landing_screen() {
        // The power menu's Restart: on the Kobo a re-exec, here a new app
        // over the same display and input. Re-running the old app instead
        // repainted the power menu it was chosen from.
        use gideon_device::{FakeInput, UiEvent};
        let (w, h) = (600, 800);
        let l = ui::UiLayout::new(w, h);
        let events = vec![
            // The power icon, top right of the landing screen (Today)…
            UiEvent::Tap {
                x: w - 2,
                y: l.title_h / 2,
            },
            // …then its Restart row (row 0 is Wi-Fi, 2 is Close).
            UiEvent::Tap {
                x: w / 2,
                y: l.row_top(1) + l.row_h / 2,
            },
        ];
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("Manga");
        std::fs::create_dir_all(&library).unwrap();
        let (tx, rx) = mpsc::channel::<Frame>();
        let sink: FrameSink = Box::new(move |f| {
            let _ = tx.send(f);
        });
        let display = DesktopDisplay::new(w, h, sink);
        let mut frames: Vec<Frame> = Vec::new();
        let mut builds = Vec::new();
        run_until_closed(display, FakeInput::new(events), |display, input| {
            frames.extend(rx.try_iter());
            builds.push(frames.len());
            ui::UiApp::new(
                display,
                input,
                ui::AidokuGateway::new(dir.path().join("data")),
                library.clone(),
            )
            .with_books_dir(dir.path().join("Books"))
            .with_settings_dir(dir.path().join("data"))
            .with_clock(|| 1_700_000_000)
        })
        .unwrap();
        frames.extend(rx.try_iter());

        assert_eq!(builds.len(), 2, "Restart built a second app");
        let restarted = builds[1];
        assert!(restarted >= 2 && restarted < frames.len(), "{builds:?}");
        let first = &frames[0];
        let menu = &frames[restarted - 1];
        let after = &frames[restarted];
        assert_ne!(menu.pixels, first.pixels, "the power menu was on screen");
        assert_eq!(
            after.pixels, first.pixels,
            "the first frame after Restart is the landing screen, not the power menu"
        );
        assert_eq!(after.mode, RefreshMode::Full);
    }

    #[test]
    fn an_app_error_reaches_the_exit_code_even_when_signalled_before_the_thread_ends() {
        // The exit signal fires while the thread is still unwinding out of
        // its closure; checking `is_finished` at that moment used to drop
        // the error and exit 0.
        let (tx, rx) = mpsc::channel();
        let worker = spawn_app_thread(
            || Err(anyhow!("library vanished")),
            move || {
                let _ = tx.send(());
                // Keep the thread alive past the signal, as a slow unwind would.
                std::thread::sleep(Duration::from_millis(100));
            },
        )
        .unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!worker.is_finished(), "still running when signalled");
        let err = app_thread_result(worker, false).unwrap_err();
        assert!(format!("{err:#}").contains("library vanished"), "{err:#}");
    }

    #[test]
    fn a_panicking_app_still_closes_the_window_and_fails() {
        let (tx, rx) = mpsc::channel();
        let worker = spawn_app_thread(
            || panic!("boom (expected by this test)"),
            move || {
                let _ = tx.send(());
            },
        )
        .unwrap();
        rx.recv_timeout(Duration::from_secs(5))
            .expect("the exit signal fires on panic, so the window closes");
        let err = app_thread_result(worker, false).unwrap_err();
        assert_eq!(err.to_string(), "app thread panicked");
    }

    #[test]
    fn a_clean_exit_and_an_abandoned_busy_app_both_succeed() {
        let worker = spawn_app_thread(|| Ok(()), || {}).unwrap();
        assert!(app_thread_result(worker, false).is_ok());

        // Past the grace period with the app still busy: quit anyway.
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let busy = spawn_app_thread(
            move || {
                let _ = release_rx.recv();
                Err(anyhow!("too late to matter"))
            },
            || {},
        )
        .unwrap();
        assert!(!wait_for_app(&busy, Duration::from_millis(20)));
        assert!(app_thread_result(busy, true).is_ok());
        drop(release_tx);
    }

    #[test]
    fn a_lost_mouse_up_is_released_before_the_next_press() {
        let mut contact = None;
        assert_eq!(
            left_button(&mut contact, ElementState::Pressed, (10, 20)),
            vec![PointerEvent::Down { x: 10, y: 20 }]
        );
        // The release happened outside the window and never arrived; the
        // finger was last seen at (40, 50).
        contact = Some((40, 50));
        assert_eq!(
            left_button(&mut contact, ElementState::Pressed, (300, 400)),
            vec![
                PointerEvent::Up { x: 40, y: 50 },
                PointerEvent::Down { x: 300, y: 400 }
            ]
        );
        assert_eq!(
            left_button(&mut contact, ElementState::Released, (305, 401)),
            vec![PointerEvent::Up { x: 305, y: 401 }]
        );
        // A stray release with nothing down is ignored.
        assert_eq!(
            left_button(&mut contact, ElementState::Released, (1, 1)),
            vec![]
        );
    }

    #[test]
    fn eink_flash_goes_black_then_white_then_shows_the_frame() {
        let t0 = Instant::now();
        assert_eq!(flash_phase(None, t0), Paint::Frame);
        assert_eq!(flash_phase(Some(t0), t0), Paint::Black);
        assert_eq!(flash_phase(Some(t0), t0 + FLASH_PHASE), Paint::White);
        assert_eq!(flash_phase(Some(t0), t0 + FLASH_PHASE * 2), Paint::Frame);
    }

    #[test]
    fn arrow_and_page_keys_map_to_remote_page_turns() {
        use gideon_device::UiEvent;
        let turn = |k| remote_key(k).and_then(gesture::remote_key_to_page);
        assert_eq!(turn(KeyCode::ArrowRight), Some(UiEvent::RemoteNext));
        assert_eq!(turn(KeyCode::PageDown), Some(UiEvent::RemoteNext));
        assert_eq!(turn(KeyCode::ArrowLeft), Some(UiEvent::RemotePrev));
        assert_eq!(turn(KeyCode::PageUp), Some(UiEvent::RemotePrev));
        assert_eq!(turn(KeyCode::KeyA), None);
        assert_eq!(remote_key(KeyCode::Escape), None, "Esc closes instead");
    }

    #[test]
    fn app_library_resolves_env_then_stored_then_documents_then_default() {
        let p = PathBuf::from;
        let home = Some(p("/Users/me"));
        let docs = p("/Users/me/Documents/Manga");
        let default = p("/Users/me/Documents/gideon/Manga");
        let all_exist = |_: &Path| true;
        let none_exist = |_: &Path| false;

        // GIDEON_LIBRARY wins, even over a stored folder, and needn't exist.
        assert_eq!(
            resolve_library(
                Some(p("/env")),
                Some(p("/stored")),
                home.clone(),
                none_exist
            ),
            Some((p("/env"), LibrarySource::Env))
        );
        // An empty GIDEON_LIBRARY counts as unset.
        assert_eq!(
            resolve_library(Some(p("")), Some(p("/stored")), home.clone(), all_exist),
            Some((p("/stored"), LibrarySource::Stored))
        );
        // The stored folder beats ~/Documents/Manga...
        assert_eq!(
            resolve_library(None, Some(p("/stored")), home.clone(), all_exist),
            Some((p("/stored"), LibrarySource::Stored))
        );
        // ...unless it is gone (an unplugged drive).
        let only_docs = |q: &Path| q == Path::new("/Users/me/Documents/Manga");
        assert_eq!(
            resolve_library(None, Some(p("/stored")), home.clone(), only_docs),
            Some((docs, LibrarySource::Documents))
        );
        // Nothing known: the managed default, never a prompt.
        assert_eq!(
            resolve_library(None, Some(p("/stored")), home, none_exist),
            Some((default, LibrarySource::Default))
        );
        // No home folder at all: nothing to fall back on.
        assert_eq!(resolve_library(None, None, None, all_exist), None);
    }

    #[test]
    fn first_launch_creates_and_stores_the_default_library() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let data = tmp.path().join("data");

        let (library, source) = library_for(&data, None, Some(home.clone())).unwrap();
        assert_eq!(source, LibrarySource::Default);
        assert_eq!(library, home.join("Documents/gideon/Manga"));
        assert!(library.is_dir(), "Manga/ is created");
        assert!(
            home.join("Documents/gideon/Books").is_dir(),
            "Books/ beside it, as on the Kobo"
        );
        assert_eq!(
            ui::books_dir_for(&library),
            home.join("Documents/gideon/Books")
        );
        assert_eq!(read_stored_library(&data), Some(library.clone()));

        // The next launch finds it stored.
        assert_eq!(
            library_for(&data, None, Some(home.clone())).unwrap(),
            (library, LibrarySource::Stored)
        );
    }

    #[test]
    fn an_existing_documents_manga_is_used_and_nothing_is_created() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let docs = home.join("Documents/Manga");
        std::fs::create_dir_all(&docs).unwrap();
        let data = tmp.path().join("data");

        assert_eq!(
            library_for(&data, None, Some(home.clone())).unwrap(),
            (docs, LibrarySource::Documents)
        );
        assert!(!home.join("Documents/gideon").exists());
        assert_eq!(read_stored_library(&data), None);
    }

    #[test]
    fn gideon_library_is_taken_as_given() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let data = tmp.path().join("data");
        let env = tmp.path().join("elsewhere");
        assert_eq!(
            library_for(&data, Some(env.clone()), Some(home.clone())).unwrap(),
            (env, LibrarySource::Env)
        );
        assert!(!home.exists(), "nothing created under HOME");
    }

    #[test]
    fn stored_library_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        assert_eq!(read_stored_library(&data), None);
        store_library(&data, Path::new("/Volumes/Drive/My Manga")).unwrap();
        assert_eq!(
            read_stored_library(&data),
            Some(PathBuf::from("/Volumes/Drive/My Manga"))
        );
    }

    #[test]
    fn bundle_executable_is_detected() {
        assert!(is_bundle_executable(Path::new(
            "/Applications/gideon.app/Contents/MacOS/gideon"
        )));
        assert!(!is_bundle_executable(Path::new("target/release/gideon")));
        assert!(!is_bundle_executable(Path::new(
            "/tmp/gideon/Contents/MacOS/gideon"
        )));
    }

    #[test]
    fn native_is_the_default_and_scripted_runs_get_a_fixed_panel() {
        let args = DesktopArgs::default();
        assert_eq!(args.panel(false).unwrap(), None, "a native window");
        // --script, --headless, --screenshot: the Libra Colour panel the
        // e2e scripts' coordinates are written for.
        assert_eq!(args.panel(true).unwrap(), Some(DeviceProfile::LIBRA_COLOUR));
        // --scale is Kobo emulation.
        let scaled = DesktopArgs {
            scale: Some(0.4),
            ..DesktopArgs::default()
        };
        assert_eq!(
            scaled.panel(false).unwrap(),
            Some(DeviceProfile::LIBRA_COLOUR)
        );
        // --size wins, scripted or not.
        let sized = DesktopArgs {
            size: Some("2560x1600".into()),
            ..DesktopArgs::default()
        };
        for scripted in [false, true] {
            let p = sized.panel(scripted).unwrap().unwrap();
            assert_eq!((p.width, p.height), (2560, 1600));
        }
    }

    #[test]
    fn sizes_parse() {
        assert_eq!(parse_size("1600x2200").unwrap(), (1600, 2200));
        assert_eq!(parse_size(" 1200 X 1600 ").unwrap(), (1200, 1600));
        for bad in [
            "1600",
            "x",
            "0x800",
            "100x800",
            "1600x99999",
            "axb",
            "-5x800",
        ] {
            assert!(parse_size(bad).is_err(), "{bad}");
        }
        assert_eq!(
            parse_window_sizes("600x800,1400x900").unwrap(),
            vec![(600.0, 800.0), (1400.0, 900.0)]
        );
        assert!(parse_window_sizes("600x800,huge").is_err());
    }

    fn native_frame_kobo(size: (u32, u32)) -> (u32, u32) {
        native_frame(size, false)
    }

    #[test]
    fn the_desktop_layout_frame_is_the_whole_window() {
        assert_eq!(native_frame((2560, 1600), true), (2560, 1600));
        assert_eq!(native_frame((1440, 900), true), (1440, 900));
        assert_eq!(native_frame((0, 0), true), (1, 1));
    }

    #[test]
    fn the_native_frame_is_the_window_up_to_a_portrait_aspect() {
        // Portrait and square-ish-but-narrow windows: all of it, 1:1.
        assert_eq!(native_frame_kobo((1200, 1600)), (1200, 1600));
        assert_eq!(native_frame_kobo((1000, 1600)), (1000, 1600));
        assert_eq!(native_frame_kobo((840, 1120)), (840, 1120));
        // Wider than 3:4: the portrait layout at full height, centred.
        assert_eq!(native_frame_kobo((2560, 1600)), (1200, 1600));
        assert_eq!(native_frame_kobo((1600, 1600)), (1200, 1600));
        assert_eq!(native_frame_kobo((0, 0)), (1, 1));
    }

    #[test]
    fn points_become_physical_pixels_at_the_scale_factor() {
        assert_eq!(to_physical((600.0, 800.0), 2.0), (1200, 1600));
        assert_eq!(to_physical((600.0, 800.0), 1.0), (600, 800));
        assert_eq!(to_physical((601.5, 800.25), 1.5), (902, 1200));
        // The same window moved to a 1x screen: half the pixels, laid out
        // again rather than scaled.
        assert_eq!(
            native_frame_kobo(to_physical((900.0, 1200.0), 1.0)),
            (900, 1200)
        );
        assert_eq!(
            native_frame_kobo(to_physical((900.0, 1200.0), 2.0)),
            (1800, 2400)
        );
    }

    #[test]
    fn a_frame_narrower_than_the_window_is_painted_centred_on_margins() {
        let frame = Frame {
            width: 2,
            height: 2,
            pixels: vec![1, 2, 3, 4],
            mode: RefreshMode::Full,
        };
        let mut buffer = vec![0; 4 * 2];
        paint_native(&mut buffer, (4, 2), &frame);
        let m = MARGIN_PX;
        assert_eq!(buffer, vec![m, 1, 2, m, m, 3, 4, m]);
        // A frame bigger than the window: its top-left corner.
        let mut small = vec![0; 1];
        paint_native(&mut small, (1, 1), &frame);
        assert_eq!(small, vec![1]);
        // The exact size: a straight copy.
        let mut exact = vec![0; 4];
        paint_native(&mut exact, (2, 2), &frame);
        assert_eq!(exact, vec![1, 2, 3, 4]);
    }

    #[test]
    fn a_live_resize_is_laid_out_once_it_settles_or_every_max_wait() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut d = ResizeDebounce::default();
        assert_eq!(d.due_at(), None);
        d.note((800, 1000), t0);
        d.note((820, 1000), ms(20));
        assert_eq!(d.take_due(ms(60)), None, "still moving");
        assert_eq!(d.take_due(ms(100)), Some((820, 1000)), "settled");
        assert_eq!(d.take_due(ms(500)), None, "nothing left");

        // A drag that never pauses is still laid out every max wait.
        let mut d = ResizeDebounce::default();
        for step in 0..30u64 {
            d.note((800 + step as u32, 1000), ms(step * 10));
        }
        assert_eq!(d.due_at(), Some(t0 + RESIZE_MAX_WAIT));
        assert_eq!(d.take_due(ms(250)), Some((829, 1000)));
    }

    fn screen(x: i32, y: i32, w: u32, h: u32, scale: f64) -> ScreenRect {
        ScreenRect {
            x,
            y,
            width: w,
            height: h,
            scale,
        }
    }

    #[test]
    fn a_first_window_is_a_portrait_reading_size_centred_on_the_main_screen() {
        // A 1512x982-point Retina MacBook screen.
        let main = screen(0, 0, 3024, 1964, 2.0);
        let ((w, h), pos) = place_window(None, None, &[main], Some(main), NATIVE_MAX_ASPECT);
        assert!((h - 982.0 * DEFAULT_WINDOW_HEIGHT).abs() < 0.01, "{h}");
        assert!((w - h * 0.75).abs() < 0.01, "{w}");
        let (x, y) = pos.unwrap();
        let outer_w = (w * 2.0).round() as i32;
        assert!((x - (3024 - outer_w) / 2).abs() <= 1, "centred: {x}");
        assert!(y >= (MENU_BAR_PT * 2.0) as i32, "below the menu bar: {y}");
    }

    #[test]
    fn the_desktop_layout_opens_a_landscape_window_capped_to_the_screen() {
        let main = screen(0, 0, 3024, 1964, 2.0);
        let ((w, h), _) = place_window(None, None, &[main], Some(main), DESKTOP_ASPECT);
        assert!((h - 982.0 * DEFAULT_WINDOW_HEIGHT).abs() < 0.01, "{h}");
        assert!((w - h * 1.6).abs() < 0.01, "{w}");
        assert!(w >= FULL_SIDEBAR_POINTS, "wide enough for the full sidebar");
        // A narrow screen caps the width.
        let small = screen(0, 0, 1024, 768, 1.0);
        let ((w, _), _) = place_window(None, None, &[small], Some(small), DESKTOP_ASPECT);
        assert!(w <= 1024.0, "{w}");
    }

    #[test]
    fn a_stored_window_is_restored_and_kept_on_a_visible_screen() {
        let main = screen(0, 0, 3024, 1964, 2.0);
        let external = screen(3024, -200, 2560, 1440, 1.0);
        let screens = [main, external];
        // On the external screen: restored as it was.
        let stored = WindowGeometry {
            x: 3200,
            y: 0,
            width: 700.0,
            height: 900.0,
        };
        assert_eq!(
            place_window(Some(stored), None, &screens, Some(main), NATIVE_MAX_ASPECT),
            ((700.0, 900.0), Some((3200, 0)))
        );
        // Hanging off the bottom right of it: pulled back on, and too tall
        // for it: clamped to its visible height.
        let off = WindowGeometry {
            x: 5500,
            y: 1200,
            width: 900.0,
            height: 2000.0,
        };
        let ((w, h), pos) = place_window(Some(off), None, &screens, Some(main), NATIVE_MAX_ASPECT);
        assert_eq!(w, 900.0);
        assert_eq!(h, 1440.0 - MENU_BAR_PT - TITLE_BAR_PT);
        let (x, y) = pos.unwrap();
        assert_eq!(x, 3024 + 2560 - 900);
        assert_eq!(y, -200 + MENU_BAR_PT as i32);
        // That monitor is gone: the main screen instead, centred.
        let ((w, _), pos) =
            place_window(Some(stored), None, &[main], Some(main), NATIVE_MAX_ASPECT);
        assert_eq!(w, 700.0);
        assert!(main.contains(pos.unwrap().0, pos.unwrap().1));
        // Never below the minimum.
        let tiny = WindowGeometry {
            width: 10.0,
            height: 10.0,
            ..stored
        };
        assert_eq!(
            place_window(Some(tiny), None, &screens, Some(main), NATIVE_MAX_ASPECT).0,
            MIN_WINDOW
        );
        // The test hook's size beats the stored one.
        assert_eq!(
            place_window(
                Some(stored),
                Some((600.0, 800.0)),
                &screens,
                Some(main),
                NATIVE_MAX_ASPECT
            )
            .0,
            (600.0, 800.0)
        );
    }

    #[test]
    fn window_geometry_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_window_geometry(dir.path(), false), None);
        let g = WindowGeometry {
            x: -1200,
            y: 64,
            width: 720.0,
            height: 960.0,
        };
        store_window_geometry(dir.path(), false, g).unwrap();
        assert_eq!(read_window_geometry(dir.path(), false), Some(g));
        // The desktop layout starts from the old shared file…
        assert_eq!(read_window_geometry(dir.path(), true), Some(g));
        let wide = WindowGeometry {
            width: 1440.0,
            height: 900.0,
            ..g
        };
        store_window_geometry(dir.path(), true, wide).unwrap();
        // …then each layout keeps its own frame.
        assert_eq!(read_window_geometry(dir.path(), true), Some(wide));
        assert_eq!(read_window_geometry(dir.path(), false), Some(g));
        std::fs::write(dir.path().join(WINDOW_GEOMETRY_FILE), "garbage").unwrap();
        assert_eq!(read_window_geometry(dir.path(), false), None);
    }

    #[test]
    fn a_resize_lays_the_running_app_out_again_at_the_new_size() {
        // The app starts at 600x800; the window then settles at 900x1200.
        // The next frame must be the new size and match what an app built
        // at that size draws: the layout was recomputed, not stretched.
        use gideon_device::{FakeInput, UiEvent};
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("Manga");
        std::fs::create_dir_all(&library).unwrap();
        let first_frame = |(w, h): (u32, u32), events: Vec<UiEvent>| -> Vec<Frame> {
            let (tx, rx) = mpsc::channel::<Frame>();
            let sink: FrameSink = Box::new(move |f| {
                let _ = tx.send(f);
            });
            let mut app = ui::UiApp::new(
                DesktopDisplay::new(w, h, sink),
                FakeInput::new(events),
                ui::AidokuGateway::new(dir.path().join("data")),
                library.clone(),
            )
            .with_books_dir(dir.path().join("Books"))
            .with_settings_dir(dir.path().join("data"))
            .with_clock(|| 1_700_000_000);
            app.run().unwrap();
            drop(app);
            rx.try_iter().collect()
        };
        let resized = first_frame(
            (600, 800),
            vec![UiEvent::Resize {
                width: 900,
                height: 1200,
            }],
        );
        assert_eq!(resized.len(), 2, "the first paint, then one for the resize");
        assert_eq!((resized[0].width, resized[0].height), (600, 800));
        let after = &resized[1];
        assert_eq!((after.width, after.height), (900, 1200));
        assert_eq!(after.mode, RefreshMode::Full, "every pixel moved");

        // The nav bar spans the new width: its active (Today) underline
        // sits in the second quarter of the 900 px row, at the bottom.
        let px = |x: u32, y: u32| after.pixels[(y * after.width + x) as usize];
        let rust = |p: u32| p != 0x00FF_FFFF && (p >> 16) & 0xFF > 0x90;
        assert!(rust(px(900 * 3 / 8, 1199)), "{:06x}", px(337, 1199));
        assert!(!rust(px(900 * 5 / 8, 1199)), "not under Discover");

        let fresh = first_frame((900, 1200), vec![]);
        assert_eq!(
            after.pixels, fresh[0].pixels,
            "identical to an app laid out at 900x1200 from the start"
        );
    }

    #[test]
    fn the_layout_defaults_to_kobo_for_an_emulated_panel_and_desktop_otherwise() {
        let base = DesktopArgs::default;
        assert_eq!(base().layout().unwrap(), Layout::Desktop, "a native window");
        let sized = DesktopArgs {
            size: Some("1440x900".into()),
            script: Some("x.gdscript".into()),
            ..base()
        };
        assert_eq!(sized.layout().unwrap(), Layout::Desktop);
        // The existing e2e scripts: a scripted run on the Libra Colour.
        let scripted = DesktopArgs {
            script: Some("x.gdscript".into()),
            ..base()
        };
        assert_eq!(scripted.layout().unwrap(), Layout::Kobo);
        let device = DesktopArgs {
            device: Some("clara".into()),
            ..base()
        };
        assert_eq!(device.layout().unwrap(), Layout::Kobo);
        let forced = DesktopArgs {
            device: Some("clara".into()),
            layout: Some("desktop".into()),
            ..base()
        };
        assert_eq!(forced.layout().unwrap(), Layout::Desktop);
        let bad = DesktopArgs {
            layout: Some("tablet".into()),
            ..base()
        };
        assert!(bad.layout().is_err());
    }

    #[test]
    fn device_profiles_parse() {
        let args = |d: &str| DesktopArgs {
            device: Some(d.into()),
            ..DesktopArgs::default()
        };
        assert_eq!(
            args("libra-colour").panel(false).unwrap(),
            Some(DeviceProfile::LIBRA_COLOUR)
        );
        assert_eq!(
            args("clara").panel(false).unwrap(),
            Some(DeviceProfile::CLARA)
        );
        assert!(args("kindle").panel(false).is_err());
    }
}
