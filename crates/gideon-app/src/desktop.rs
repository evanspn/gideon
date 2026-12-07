//! `gideon browse` in a macOS window (feature `desktop`): the real UI on a
//! simulated panel, for fast UI iteration without a Kobo.
//!
//! macOS insists the window event loop runs on the main thread, while
//! [`ui::UiApp`] is a blocking loop that pulls events and pushes frames. So
//! the app runs on a worker thread against the window-agnostic pieces in
//! `gideon_device::desktop`, and the main thread only moves pixels and input:
//!
//! * `DesktopDisplay::flush` hands each frame to [`Shared`] and wakes the
//!   event loop, which presents it (optionally with an e-ink flash on
//!   `RefreshMode::Full`, see `--eink`);
//! * mouse down/drag/up become touch down/move/up in panel coordinates and go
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
    input_channel, window_to_screen, DesktopDisplay, DesktopInput, DeviceProfile, Frame, FrameSink,
    PointerEvent, PointerSender,
};
use gideon_device::{gesture, LightControl, RefreshMode};
use gideon_render::FitMode;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::window::{Window, WindowId};

use crate::{data_dir, desktop_script, ui};

/// Desktop-only `browse` options.
#[derive(clap::Args, Debug, Clone)]
pub struct DesktopArgs {
    /// Device to simulate: libra-colour (1264x1680) or clara (1072x1448).
    #[arg(long, default_value = "libra-colour")]
    pub device: String,
    /// Window size as a fraction of the panel's pixels (in points, so 0.5
    /// is pixel-exact on a Retina screen). Default: 0.5, smaller if the
    /// screen is too short.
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
}

impl Default for DesktopArgs {
    fn default() -> Self {
        DesktopArgs {
            device: "libra-colour".into(),
            scale: None,
            eink: false,
            script: None,
            script_out: None,
            headless: false,
        }
    }
}

impl DesktopArgs {
    fn profile(&self) -> Result<DeviceProfile> {
        DeviceProfile::by_name(&self.device).ok_or_else(|| {
            let known: Vec<&str> = DeviceProfile::ALL.iter().map(|p| p.name).collect();
            anyhow!(
                "unknown --device {:?}: expected one of {}",
                self.device,
                known.join(", ")
            )
        })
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
    let profile = args.profile()?;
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
    match (script, screenshot) {
        (Some(job), screenshot) if args.headless || screenshot.is_some() => {
            run_script_headless(library, profile, start, job, screenshot.as_deref())
        }
        (None, Some(out)) => screenshot_first_frame(library, profile, start, &out),
        (script, _) => run_window(library, profile, start, args, script),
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
    job: ScriptJob,
    first_frame: Option<&Path>,
) -> Result<()> {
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
                run_app(&library, profile, start, sink, input)
            },
            || {},
        )?
    };
    let panel = (profile.width, profile.height);
    let result =
        desktop_script::Runner::new(sender, &watch, job.out_dir.clone(), panel).run(&job.lines);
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
    profile: DeviceProfile,
    start: Option<ui::StartScreen>,
    sink: FrameSink,
    input: DesktopInput,
) -> Result<()> {
    let data_dir = data_dir();
    let display = DesktopDisplay::new(profile.width, profile.height, sink);
    run_until_closed(display, input, |display, input| {
        build_app(display, input, library, start, &data_dir)
    })
}

/// The desktop app, configured from the saved settings.
fn build_app(
    display: DesktopDisplay,
    input: DesktopInput,
    library: &Path,
    start: Option<ui::StartScreen>,
    data_dir: &Path,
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
        .with_updates(false);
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
    out: &Path,
) -> Result<()> {
    let (frame_tx, frame_rx) = mpsc::channel::<Frame>();
    let (sender, input) = input_channel();
    let worker = spawn_app_thread(
        move || {
            let sink: FrameSink = Box::new(move |frame| {
                let _ = frame_tx.send(frame);
            });
            run_app(&library, profile, start, sink, input)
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

/// What the app thread tells the window.
#[derive(Debug)]
enum UserEvent {
    /// A new frame is waiting in [`Shared`].
    Frame,
    /// The app loop ended (closed from the UI, or after the window closed).
    AppExited,
    /// The `--script` finished: close the window.
    ScriptDone,
}

/// The newest frame not yet presented. Frames replace each other (only the
/// latest matters), but a Full refresh is never downgraded by a Partial that
/// lands before the window caught up, so `--eink` still flashes.
#[derive(Default)]
struct Shared {
    pending: Option<Frame>,
}

fn run_window(
    library: PathBuf,
    profile: DeviceProfile,
    start: Option<ui::StartScreen>,
    args: DesktopArgs,
    script: Option<ScriptJob>,
) -> Result<()> {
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
    let shared = Arc::new(Mutex::new(Shared::default()));
    let (sender, input) = input_channel();
    let watch = Arc::new(desktop_script::FrameWatch::default());

    let worker = {
        let shared = shared.clone();
        let watch = watch.clone();
        let frame_proxy = proxy.clone();
        let exit_proxy = proxy.clone();
        spawn_app_thread(
            move || {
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
                run_app(&library, profile, start, sink, input)
            },
            move || {
                let _ = exit_proxy.send_event(UserEvent::AppExited);
            },
        )?
    };

    // The script drives the app through its own clone of the window's
    // sender, then asks the window to close.
    let script_thread = match &script {
        Some(job) => {
            let sender = sender.clone();
            let watch = watch.clone();
            let lines = job.lines.clone();
            let out_dir = job.out_dir.clone();
            let panel = (profile.width, profile.height);
            let done = proxy.clone();
            Some(
                std::thread::Builder::new()
                    .name("gideon-script".into())
                    .spawn(move || {
                        let result =
                            desktop_script::Runner::new(sender, &watch, out_dir, panel).run(&lines);
                        let _ = done.send_event(UserEvent::ScriptDone);
                        result
                    })?,
            )
        }
        None => None,
    };

    let mut window_app = WindowApp {
        profile,
        scale: args.scale,
        eink: args.eink,
        shared,
        sender: Some(sender),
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
        _proxy: proxy,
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

struct WindowApp {
    profile: DeviceProfile,
    scale: Option<f64>,
    eink: bool,
    shared: Arc<Mutex<Shared>>,
    /// Input to the app; `None` once the window asked to close.
    sender: Option<PointerSender>,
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
    _proxy: EventLoopProxy<UserEvent>,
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

    fn exit(&mut self, event_loop: &ActiveEventLoop) {
        self.exit_requested = true;
        event_loop.exit();
    }

    fn send(&self, event: PointerEvent) {
        if let Some(sender) = &self.sender {
            sender.send(event);
        }
    }

    /// The cursor in panel coordinates.
    fn panel_point(&self) -> (u32, u32) {
        let size = self
            .window
            .as_ref()
            .map(|w| w.inner_size())
            .unwrap_or_default();
        window_to_screen(
            self.cursor,
            (size.width, size.height),
            (self.profile.width, self.profile.height),
        )
    }

    /// Ask the app to close: closing its input ends `UiApp::run` with
    /// `Exit::Close`. The loop exits when the app reports back (or after
    /// a grace period, if it is stuck in something slow).
    fn close(&mut self, event_loop: &ActiveEventLoop) {
        self.sender = None;
        if let Some(w) = &self.window {
            w.set_visible(false);
        }
        if self.closing_since.is_none() {
            self.closing_since = Some(Instant::now());
            event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + CLOSE_GRACE));
        }
    }

    fn default_scale(&self, event_loop: &ActiveEventLoop) -> f64 {
        let fit = event_loop
            .primary_monitor()
            .map(|m| {
                let logical_h = m.size().height as f64 / m.scale_factor();
                // Leave room for the menu bar and the title bar.
                (logical_h - 120.0) / f64::from(self.profile.height)
            })
            .unwrap_or(0.5);
        fit.clamp(0.2, 0.5)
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
        let (bw, bh) = (size.width as usize, size.height as usize);
        match (flash_phase(self.flash_started, Instant::now()), &self.shown) {
            (Paint::Black, _) => buffer.fill(0x0000_0000),
            (Paint::White, _) | (Paint::Frame, None) => buffer.fill(0x00FF_FFFF),
            (Paint::Frame, Some(frame)) => {
                // Nearest-neighbour scale of the panel into the window
                // (pixel-exact at --scale 0.5 on a 2x Retina screen).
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

    /// Keep the event loop awake for the next flash phase change.
    fn schedule(&self, event_loop: &ActiveEventLoop) {
        if self.closing_since.is_some() {
            return;
        }
        match self.flash_started {
            Some(started) if flash_phase(Some(started), Instant::now()) != Paint::Frame => {
                let elapsed = started.elapsed();
                let next = if elapsed < FLASH_PHASE {
                    started + FLASH_PHASE
                } else {
                    started + FLASH_PHASE * 2
                };
                event_loop.set_control_flow(ControlFlow::WaitUntil(next));
            }
            _ => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }
}

impl ApplicationHandler<UserEvent> for WindowApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let scale = self.scale.unwrap_or_else(|| self.default_scale(event_loop));
        let size = LogicalSize::new(
            f64::from(self.profile.width) * scale,
            f64::from(self.profile.height) * scale,
        );
        let attrs = Window::default_attributes()
            .with_title(format!(
                "gideon — {} ({}x{})",
                self.profile.name, self.profile.width, self.profile.height
            ))
            .with_inner_size(size)
            .with_resizable(false)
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
        self.window = Some(window.clone());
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
                    self.shown = Some(frame);
                    if let Some(w) = &self.window {
                        w.request_redraw();
                    }
                    self.schedule(event_loop);
                }
            }
            UserEvent::AppExited => self.exit(event_loop),
            UserEvent::ScriptDone => self.close(event_loop),
        }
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
        self.sender = None;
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
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = (position.x, position.y);
                if self.contact.is_some() {
                    let (x, y) = self.panel_point();
                    self.contact = Some((x, y));
                    self.send(PointerEvent::Move { x, y });
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                let at = self.panel_point();
                for event in left_button(&mut self.contact, state, at) {
                    self.send(event);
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
        let app = build_app(display, input, dir.path(), None, dir.path());
        assert!(!app.updates_enabled());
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
    fn device_profiles_parse() {
        let args = |d: &str| DesktopArgs {
            device: d.into(),
            scale: None,
            eink: false,
            script: None,
            script_out: None,
            headless: false,
        };
        assert_eq!(
            args("libra-colour").profile().unwrap(),
            DeviceProfile::LIBRA_COLOUR
        );
        assert_eq!(args("clara").profile().unwrap(), DeviceProfile::CLARA);
        assert!(args("kindle").profile().is_err());
    }
}
