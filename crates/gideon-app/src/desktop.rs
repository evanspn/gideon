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
//!
//! Device services are stubbed: a fixed battery level, an in-memory
//! frontlight, no suspend hook (sleep requests and idle suspend are off).
//! Wi-Fi and Bluetooth need no stub: off a Kobo, `gideon_device::network`
//! and `bluetooth` already no-op (and report the network as usable, so
//! source fetches go straight out over the Mac's connection) and no remote
//! is ever reported connected.

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex};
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
        std::thread::Builder::new()
            .name("gideon-app".into())
            .spawn(move || {
                let sink: FrameSink = Box::new(move |frame: Frame| {
                    first.lock().unwrap().get_or_insert_with(|| frame.clone());
                    watch.record(frame);
                });
                run_app(&library, profile, start, sink, input)
            })?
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
    let saved = gideon_core::Settings::load(&data_dir).unwrap_or_default();
    let display = DesktopDisplay::new(profile.width, profile.height, sink);
    let gateway = ui::AidokuGateway::new(data_dir.clone());
    let mut app = ui::UiApp::new(display, input, gateway, library.to_path_buf())
        .with_books_dir(ui::books_dir_for(library))
        .with_profile(&saved.active_profile)
        .with_reader_settings(
            FitMode::from_setting(&saved.reader_fit),
            saved.reader_rotation,
        )
        .with_lights(Box::new(DesktopLights {
            brightness: saved.frontlight_brightness.min(100) as u8,
            warmth: saved.frontlight_warmth.min(100) as u8,
        }))
        .with_settings_dir(data_dir)
        .with_battery(Box::new(|| Some(DESKTOP_BATTERY)))
        .with_charger(Box::new(|| false));
    if let Some(start) = start {
        app = app.with_start(start);
    }
    // No sleeper: the desktop never suspends (and so never idle-suspends).
    loop {
        match app.run()? {
            // On the Kobo this re-execs the binary; here the window stays,
            // so just run the loop again.
            ui::Exit::Restart => continue,
            ui::Exit::Close => return Ok(()),
        }
    }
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
    let worker = std::thread::Builder::new()
        .name("gideon-app".into())
        .spawn(move || {
            let sink: FrameSink = Box::new(move |frame| {
                let _ = frame_tx.send(frame);
            });
            run_app(&library, profile, start, sink, input)
        })?;
    let frame = frame_rx.recv_timeout(Duration::from_secs(120));
    drop(sender);
    let joined = worker
        .join()
        .map_err(|_| anyhow!("the app thread panicked"))?;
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
        std::thread::Builder::new()
            .name("gideon-app".into())
            .spawn(move || {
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
                let result = run_app(&library, profile, start, sink, input);
                if let Err(e) = &result {
                    eprintln!("gideon: {e:#}");
                }
                let _ = exit_proxy.send_event(UserEvent::AppExited);
                result
            })?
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
        pressed: false,
        cursor: (0.0, 0.0),
        modifiers: ModifiersState::empty(),
        closing_since: None,
        capture: std::env::var_os("GIDEON_DESKTOP_CAPTURE").map(PathBuf::from),
        _proxy: proxy,
    };
    event_loop.run_app(&mut window_app)?;
    drop(window_app);

    // The app normally finished first (that is what ends the loop); after a
    // forced quit it may still be mid-download, and the process exit ends it.
    let app = worker.is_finished().then(|| {
        worker
            .join()
            .unwrap_or_else(|_| Err(anyhow!("the app thread panicked")))
    });
    match (script, script_thread) {
        (Some(job), Some(thread)) => {
            let result = thread.join().unwrap_or_else(|_| {
                Err(desktop_script::Failure {
                    line: 0,
                    message: "the script thread panicked".into(),
                })
            });
            finish_script(&job, result, &watch, app)
        }
        _ => app.unwrap_or(Ok(())),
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
    /// Left mouse button held: a finger on the panel.
    pressed: bool,
    /// Last cursor position, in window pixels.
    cursor: (f64, f64),
    modifiers: ModifiersState,
    closing_since: Option<Instant>,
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

impl WindowApp {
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
            UserEvent::AppExited => event_loop.exit(),
            UserEvent::ScriptDone => self.close(event_loop),
        }
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        if let StartCause::ResumeTimeReached { .. } = cause {
            if let Some(since) = self.closing_since {
                if since.elapsed() >= CLOSE_GRACE {
                    event_loop.exit();
                }
                return;
            }
            if let Some(w) = &self.window {
                w.request_redraw();
            }
            self.schedule(event_loop);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => self.close(event_loop),
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = (position.x, position.y);
                if self.pressed {
                    let (x, y) = self.panel_point();
                    self.send(PointerEvent::Move { x, y });
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                let (x, y) = self.panel_point();
                match state {
                    ElementState::Pressed if !self.pressed => {
                        self.pressed = true;
                        self.send(PointerEvent::Down { x, y });
                    }
                    ElementState::Released if self.pressed => {
                        self.pressed = false;
                        self.send(PointerEvent::Up { x, y });
                    }
                    _ => {}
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
