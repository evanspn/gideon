//! `gideon browse --script FILE` (feature `desktop`): drive the real app
//! from a line-based script and check what it draws, headless or in the
//! live window, without OS-level mouse injection.
//!
//! The script runs on its own thread and sends [`PointerEvent`]s, with real
//! timing, into the same channel the window's mouse uses, so the Kobo
//! gesture classifiers and the real `UiApp` handle them. Every flush the app
//! makes is recorded in a [`FrameWatch`], which `wait-frame`, `shot` and the
//! `expect-*` commands read.
//!
//! ```text
//! # comment (whole lines only)
//! tap X Y                     # a click: down, 60 ms, up
//! swipe X1 Y1 X2 Y2 [ms]      # a drag (default 300 ms)
//! hold X Y [ms]               # a long-press (default 1000 ms)
//! select X1 Y1 X2 Y2          # a long-press at 1, then a drag to 2 (text)
//! key left|right|up|down|pageup|pagedown|space|enter|esc
//! rclick X Y                  # desktop layout: a right-click
//! hover X Y                   # desktop layout: the pointer moves here
//! appearance dark|light       # desktop: macOS switches appearance
//! scroll X Y DY               # desktop layout: wheel, DY px (+ = down)
//! dkey [cmd+][alt+][shift+][ctrl+]NAME  # desktop layout: a key, e.g.
//!                             # cmd+1, down, enter, esc, a, cmd+alt+s
//! type "TEXT"                 # desktop layout: type TEXT, a key per
//!                             # character (\" and \\ escape)
//! wait MS
//! wait-frame [timeout_ms]     # the next flush since the last input (default 5000)
//! shot NAME.png               # save the newest frame to the output dir
//! expect-flush full|partial   # the newest flush's RefreshMode
//! expect-flushes full|partial # every flush since the last input began
//! expect-pixel X Y #rrggbb [tol]
//! expect-changed              # the newest frame differs from the last shot
//! wait-pixel X Y #rrggbb [tol] [timeout_ms]  # until a frame has it there
//!                             # (default 10000; for work of unknown length)
//! quit
//! ```
//!
//! Coordinates are panel pixels of the fixed panel a scripted run uses:
//! Libra Colour (1264x1680), or the `--device` / `--size` given. `key esc`
//! closes the app, as Esc does in the window (so it ends the script like
//! `quit`). The first failed expectation writes `fail.png`, prints
//! `FAIL line N: ...` and makes the process exit non-zero.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use gideon_device::desktop::{Frame, PointerEvent, PointerSender};
use gideon_device::{gesture, DeskKey, Mods, RefreshMode};

/// How long a `tap` keeps the button down.
const TAP_MS: u64 = 60;
/// Default `swipe` duration.
const SWIPE_MS: u64 = 300;
/// Default `hold` duration: comfortably past the long-press time.
const HOLD_MS: u64 = 1000;
/// Default `wait-frame` timeout.
const WAIT_FRAME_MS: u64 = 5000;
/// Default `wait-pixel` timeout.
const WAIT_PIXEL_MS: u64 = 10_000;
/// A step of a `swipe`: one motion report per (roughly) display frame.
const SWIPE_STEP: Duration = Duration::from_millis(16);
/// After a flush, wait this long for more before calling the screen
/// settled: one gesture often repaints more than once (a list, then its
/// covers as they load).
const SETTLE: Duration = Duration::from_millis(250);
/// How long to wait for the app's first frame before the script starts.
const FIRST_FRAME: Duration = Duration::from_secs(120);

/// A key the script can press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// A Bluetooth-remote key, as its evdev code.
    Remote(u16),
    /// Esc: closes the app, as in the window.
    Esc,
}

/// One script command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Tap {
        x: u32,
        y: u32,
    },
    Swipe {
        from: (u32, u32),
        to: (u32, u32),
        ms: u64,
    },
    Hold {
        x: u32,
        y: u32,
        ms: u64,
    },
    /// Press and hold, then drag: a text selection.
    Select {
        from: (u32, u32),
        to: (u32, u32),
    },
    Key(Key),
    Wait(u64),
    WaitFrame(u64),
    Shot(String),
    ExpectFlush(RefreshMode),
    ExpectFlushes(RefreshMode),
    ExpectPixel {
        x: u32,
        y: u32,
        rgb: u32,
        tol: u8,
    },
    ExpectChanged,
    /// Wait until the newest frame has `rgb` at (x, y), or fail.
    WaitPixel {
        x: u32,
        y: u32,
        rgb: u32,
        tol: u8,
        ms: u64,
    },
    Quit,
    RightClick {
        x: u32,
        y: u32,
    },
    Hover {
        x: u32,
        y: u32,
    },
    Scroll {
        x: u32,
        y: u32,
        dy: i32,
    },
    DeskKey(DeskKey, Mods),
    /// macOS switches to dark (`true`) or light appearance, as the
    /// window's `ThemeChanged` reports it.
    Appearance(bool),
    /// Typed text, a key per character, as the window sends them.
    Type(String),
    /// Files dropped on the window (paths as written, relative to the
    /// directory gideon runs in).
    Drop(Vec<PathBuf>),
}

/// `[cmd+][alt+][shift+][ctrl+]NAME` for `dkey`.
fn parse_desk_key(spec: &str) -> std::result::Result<(DeskKey, Mods), String> {
    let mut mods = Mods::default();
    let mut parts: Vec<&str> = spec.split('+').collect();
    // "cmd++" is ⌘ and the plus key.
    let name = if spec.ends_with("++") {
        parts.truncate(parts.len().saturating_sub(2));
        "+"
    } else {
        parts.pop().unwrap_or_default()
    };
    for m in parts {
        match m {
            "cmd" => mods.cmd = true,
            "alt" | "opt" => mods.alt = true,
            "shift" => mods.shift = true,
            "ctrl" => mods.ctrl = true,
            other => return Err(format!("dkey: unknown modifier {other:?}")),
        }
    }
    let key = match name {
        "up" => DeskKey::Up,
        "down" => DeskKey::Down,
        "left" => DeskKey::Left,
        "right" => DeskKey::Right,
        "enter" | "return" => DeskKey::Enter,
        "esc" | "escape" => DeskKey::Escape,
        "tab" => DeskKey::Tab,
        "backspace" => DeskKey::Backspace,
        "delete" => DeskKey::Delete,
        "space" => DeskKey::Space,
        "pageup" => DeskKey::PageUp,
        "pagedown" => DeskKey::PageDown,
        "home" => DeskKey::Home,
        "end" => DeskKey::End,
        "comma" => DeskKey::Char(','),
        other => {
            let mut chars = other.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => DeskKey::Char(c),
                _ => return Err(format!("dkey: unknown key {other:?}")),
            }
        }
    };
    Ok((key, mods))
}

/// A command and the (1-based) line it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub number: usize,
    pub command: Command,
}

/// A parse error or a failed step, tied to its script line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for Failure {}

/// Parse a whole script.
pub fn parse(src: &str) -> std::result::Result<Vec<Line>, Failure> {
    let mut lines = Vec::new();
    for (i, raw) in src.lines().enumerate() {
        let text = raw.trim();
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        let command = parse_command(text).map_err(|message| Failure {
            line: i + 1,
            message,
        })?;
        lines.push(Line {
            number: i + 1,
            command,
        });
    }
    Ok(lines)
}

/// `"TEXT"` for `type`: quoted, with `\"` and `\\` escapes.
fn parse_quoted(rest: &str) -> std::result::Result<String, String> {
    let inner = rest
        .strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .filter(|_| rest.len() >= 2)
        .ok_or_else(|| format!("type: expected \"TEXT\", got {rest:?}"))?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(e @ ('"' | '\\')) => out.push(e),
                other => return Err(format!("type: unknown escape \\{other:?}")),
            },
            '"' => return Err("type: an unescaped \" inside the text".to_string()),
            c => out.push(c),
        }
    }
    Ok(out)
}

fn parse_command(text: &str) -> std::result::Result<Command, String> {
    if let Some(rest) = text.strip_prefix("type") {
        if rest.starts_with(char::is_whitespace) {
            return parse_quoted(rest.trim()).map(Command::Type);
        }
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let (name, args) = words.split_first().expect("non-empty line");
    let num = |i: usize, what: &str| -> std::result::Result<u64, String> {
        let word = args
            .get(i)
            .ok_or_else(|| format!("{name}: missing {what}"))?;
        word.parse::<u64>()
            .map_err(|_| format!("{name}: {what} {word:?} is not a whole number"))
    };
    let coord = |i: usize, what: &str| -> std::result::Result<u32, String> {
        u32::try_from(num(i, what)?).map_err(|_| format!("{name}: {what} is too large"))
    };
    let optional = |i: usize, what: &str, default: u64| -> std::result::Result<u64, String> {
        if args.len() > i {
            num(i, what)
        } else {
            Ok(default)
        }
    };
    let arity = |min: usize, max: usize| -> std::result::Result<(), String> {
        if args.len() < min || args.len() > max {
            let want = if min == max {
                format!("{min}")
            } else {
                format!("{min} to {max}")
            };
            Err(format!(
                "{name}: expected {want} arguments, got {}",
                args.len()
            ))
        } else {
            Ok(())
        }
    };
    let command = match *name {
        "tap" => {
            arity(2, 2)?;
            Command::Tap {
                x: coord(0, "x")?,
                y: coord(1, "y")?,
            }
        }
        "swipe" => {
            arity(4, 5)?;
            Command::Swipe {
                from: (coord(0, "x1")?, coord(1, "y1")?),
                to: (coord(2, "x2")?, coord(3, "y2")?),
                ms: optional(4, "duration", SWIPE_MS)?,
            }
        }
        "hold" => {
            arity(2, 3)?;
            Command::Hold {
                x: coord(0, "x")?,
                y: coord(1, "y")?,
                ms: optional(2, "duration", HOLD_MS)?,
            }
        }
        "select" => {
            arity(4, 4)?;
            Command::Select {
                from: (coord(0, "x1")?, coord(1, "y1")?),
                to: (coord(2, "x2")?, coord(3, "y2")?),
            }
        }
        "rclick" => {
            arity(2, 2)?;
            Command::RightClick {
                x: coord(0, "x")?,
                y: coord(1, "y")?,
            }
        }
        "hover" => {
            arity(2, 2)?;
            Command::Hover {
                x: coord(0, "x")?,
                y: coord(1, "y")?,
            }
        }
        "scroll" => {
            arity(3, 3)?;
            Command::Scroll {
                x: coord(0, "x")?,
                y: coord(1, "y")?,
                dy: args[2]
                    .parse()
                    .map_err(|_| format!("scroll: bad dy {:?}", args[2]))?,
            }
        }
        "appearance" => {
            arity(1, 1)?;
            Command::Appearance(match args[0] {
                "dark" => true,
                "light" => false,
                other => return Err(format!("appearance: {other:?} is not dark or light")),
            })
        }
        "drop" => {
            if args.is_empty() {
                return Err("drop: expected one or more files".into());
            }
            Command::Drop(args.iter().map(PathBuf::from).collect())
        }
        "dkey" => {
            arity(1, 1)?;
            let (key, mods) = parse_desk_key(args[0])?;
            Command::DeskKey(key, mods)
        }
        "key" => {
            arity(1, 1)?;
            Command::Key(match args[0] {
                "left" => Key::Remote(gesture::KEY_LEFT),
                "right" => Key::Remote(gesture::KEY_RIGHT),
                "up" => Key::Remote(gesture::KEY_UP),
                "down" => Key::Remote(gesture::KEY_DOWN),
                "pageup" => Key::Remote(gesture::KEY_PAGEUP),
                "pagedown" => Key::Remote(gesture::KEY_PAGEDOWN),
                "space" => Key::Remote(gesture::KEY_SPACE),
                "enter" => Key::Remote(gesture::KEY_ENTER),
                "esc" => Key::Esc,
                other => return Err(format!("key: unknown key {other:?}")),
            })
        }
        "wait" => {
            arity(1, 1)?;
            Command::Wait(num(0, "duration")?)
        }
        "wait-frame" => {
            arity(0, 1)?;
            Command::WaitFrame(optional(0, "timeout", WAIT_FRAME_MS)?)
        }
        "shot" => {
            arity(1, 1)?;
            let file = args[0];
            if !file.ends_with(".png") || file.contains('/') || file.contains('\\') {
                return Err(format!("shot: {file:?} must be a plain NAME.png"));
            }
            Command::Shot(file.to_string())
        }
        "expect-flush" => {
            arity(1, 1)?;
            Command::ExpectFlush(match args[0] {
                "full" => RefreshMode::Full,
                "partial" => RefreshMode::Partial,
                other => return Err(format!("expect-flush: {other:?} is not full or partial")),
            })
        }
        "expect-flushes" => {
            arity(1, 1)?;
            Command::ExpectFlushes(match args[0] {
                "full" => RefreshMode::Full,
                "partial" => RefreshMode::Partial,
                other => return Err(format!("expect-flushes: {other:?} is not full or partial")),
            })
        }
        "expect-pixel" => {
            arity(3, 4)?;
            let hex = args[2]
                .strip_prefix('#')
                .filter(|h| h.len() == 6)
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .ok_or_else(|| format!("expect-pixel: {:?} is not #rrggbb", args[2]))?;
            let tol = optional(3, "tolerance", 0)?;
            Command::ExpectPixel {
                x: coord(0, "x")?,
                y: coord(1, "y")?,
                rgb: hex,
                tol: u8::try_from(tol).map_err(|_| "expect-pixel: tolerance is 0-255")?,
            }
        }
        "wait-pixel" => {
            arity(3, 5)?;
            let hex = args[2]
                .strip_prefix('#')
                .filter(|h| h.len() == 6)
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .ok_or_else(|| format!("wait-pixel: {:?} is not #rrggbb", args[2]))?;
            let tol = optional(3, "tolerance", 0)?;
            Command::WaitPixel {
                x: coord(0, "x")?,
                y: coord(1, "y")?,
                rgb: hex,
                tol: u8::try_from(tol).map_err(|_| "wait-pixel: tolerance is 0-255")?,
                ms: optional(4, "timeout", WAIT_PIXEL_MS)?,
            }
        }
        "expect-changed" => {
            arity(0, 0)?;
            Command::ExpectChanged
        }
        "quit" => {
            arity(0, 0)?;
            Command::Quit
        }
        other => return Err(format!("unknown command {other:?}")),
    };
    Ok(command)
}

/// Whether two `0xRRGGBB` colours are within `tol` in every channel.
fn pixel_close(got: u32, want: u32, tol: u8) -> bool {
    [16, 8, 0].iter().all(|&shift| {
        let a = (got >> shift) & 0xFF;
        let b = (want >> shift) & 0xFF;
        a.abs_diff(b) <= u32::from(tol)
    })
}

/// Every flush the app makes, as the script sees it.
#[derive(Default)]
pub struct FrameWatch {
    state: Mutex<WatchState>,
    changed: Condvar,
}

#[derive(Default)]
struct WatchState {
    latest: Option<Frame>,
    /// The mode of every flush, in order (`flushes` long).
    modes: Vec<RefreshMode>,
    flushes: u64,
    last_flush: Option<Instant>,
}

impl FrameWatch {
    /// Record a flushed frame (called from the app's display sink).
    pub fn record(&self, frame: Frame) {
        let mut s = self.state.lock().unwrap();
        s.modes.push(frame.mode);
        s.latest = Some(frame);
        s.flushes += 1;
        s.last_flush = Some(Instant::now());
        self.changed.notify_all();
    }

    fn flushes(&self) -> u64 {
        self.state.lock().unwrap().flushes
    }

    /// The modes of the flushes after the first `since`.
    fn modes_since(&self, since: u64) -> Vec<RefreshMode> {
        let s = self.state.lock().unwrap();
        s.modes.get(since as usize..).unwrap_or_default().to_vec()
    }

    fn latest(&self) -> Option<Frame> {
        self.state.lock().unwrap().latest.clone()
    }

    /// Wait for a flush past `seen`, then for the screen to settle (no
    /// further flush for [`SETTLE`]). Returns the flush count, or `None` on
    /// timeout.
    fn wait_past(&self, seen: u64, timeout: Duration) -> Option<u64> {
        let deadline = Instant::now() + timeout;
        let mut s = self.state.lock().unwrap();
        while s.flushes <= seen {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            s = self.changed.wait_timeout(s, left).unwrap().0;
        }
        loop {
            let quiet_until = s.last_flush.expect("flushed") + SETTLE;
            let left = quiet_until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Some(s.flushes);
            }
            s = self.changed.wait_timeout(s, left).unwrap().0;
        }
    }
}

/// How a script ended without a failed expectation.
#[derive(Debug, PartialEq, Eq)]
pub enum Ending {
    /// `quit` or `key esc`.
    Quit,
    /// Ran off the end of the script.
    EndOfScript,
}

/// Runs a parsed script against an app through its input channel.
pub struct Runner<'a> {
    sender: PointerSender,
    watch: &'a FrameWatch,
    out_dir: PathBuf,
    panel: (u32, u32),
    /// Flushes already accounted for: `wait-frame` waits for a newer one.
    seen: u64,
    /// The flush count when the last input began (`expect-flushes`).
    input_mark: u64,
    /// Pixels of the last `shot` (or of the settled first frame).
    reference: Option<Vec<u32>>,
    /// The manga library, for `drop`.
    library: Option<PathBuf>,
}

impl<'a> Runner<'a> {
    pub fn new(
        sender: PointerSender,
        watch: &'a FrameWatch,
        out_dir: PathBuf,
        panel: (u32, u32),
    ) -> Self {
        Self {
            sender,
            watch,
            out_dir,
            panel,
            seen: 0,
            input_mark: 0,
            reference: None,
            library: None,
        }
    }

    /// The manga library the app runs on, for `drop`.
    pub fn with_library(mut self, library: PathBuf) -> Self {
        self.library = Some(library);
        self
    }

    /// Run every line. The sender is dropped on return, which (once the
    /// window's own sender is gone too) closes the app.
    pub fn run(mut self, lines: &[Line]) -> std::result::Result<Ending, Failure> {
        let first = lines.first().map_or(0, |l| l.number);
        self.seen = self
            .watch
            .wait_past(0, FIRST_FRAME)
            .ok_or_else(|| Failure {
                line: first,
                message: "the app drew no first frame".into(),
            })?;
        self.reference = self.watch.latest().map(|f| f.pixels);
        for line in lines {
            let fail = |message: String| Failure {
                line: line.number,
                message,
            };
            if self.step(&line.command).map_err(fail)? {
                return Ok(Ending::Quit);
            }
        }
        Ok(Ending::EndOfScript)
    }

    /// Write the newest frame to `fail.png` in the output dir.
    pub fn save_failure_shot(watch: &FrameWatch, out_dir: &Path) -> Option<PathBuf> {
        let frame = watch.latest()?;
        let path = out_dir.join("fail.png");
        save_png(&frame, &path).ok()?;
        Some(path)
    }

    fn send(&self, event: PointerEvent) -> std::result::Result<(), String> {
        if self.sender.send(event) {
            Ok(())
        } else {
            Err("the app has exited".into())
        }
    }

    fn check_point(&self, x: u32, y: u32) -> std::result::Result<(), String> {
        let (w, h) = self.panel;
        if x >= w || y >= h {
            return Err(format!("({x}, {y}) is outside the {w}x{h} panel"));
        }
        Ok(())
    }

    /// Mark the start of an input: `wait-frame` now waits for a flush
    /// after this point.
    fn input_begins(&mut self) {
        self.seen = self.watch.flushes();
        self.input_mark = self.seen;
    }

    fn frame(&self) -> std::result::Result<Frame, String> {
        self.watch.latest().ok_or_else(|| "no frame yet".into())
    }

    /// Run one command; `Ok(true)` ends the script.
    fn step(&mut self, command: &Command) -> std::result::Result<bool, String> {
        match *command {
            Command::Tap { x, y } => {
                self.check_point(x, y)?;
                self.input_begins();
                self.send(PointerEvent::Down { x, y })?;
                std::thread::sleep(Duration::from_millis(TAP_MS));
                self.send(PointerEvent::Up { x, y })?;
            }
            Command::Swipe { from, to, ms } => {
                self.check_point(from.0, from.1)?;
                self.check_point(to.0, to.1)?;
                self.input_begins();
                self.send(PointerEvent::Down {
                    x: from.0,
                    y: from.1,
                })?;
                let steps = (ms / SWIPE_STEP.as_millis() as u64).max(1);
                let lerp = |a: u32, b: u32, i: u64| -> u32 {
                    (i64::from(a) + (i64::from(b) - i64::from(a)) * i as i64 / steps as i64) as u32
                };
                for i in 1..=steps {
                    std::thread::sleep(Duration::from_millis(ms / steps));
                    self.send(PointerEvent::Move {
                        x: lerp(from.0, to.0, i),
                        y: lerp(from.1, to.1, i),
                    })?;
                }
                self.send(PointerEvent::Up { x: to.0, y: to.1 })?;
            }
            Command::Select { from, to } => {
                self.check_point(from.0, from.1)?;
                self.check_point(to.0, to.1)?;
                self.input_begins();
                self.send(PointerEvent::Down {
                    x: from.0,
                    y: from.1,
                })?;
                std::thread::sleep(Duration::from_millis(HOLD_MS));
                let steps = (SWIPE_MS / SWIPE_STEP.as_millis() as u64).max(1);
                let lerp = |a: u32, b: u32, i: u64| -> u32 {
                    (i64::from(a) + (i64::from(b) - i64::from(a)) * i as i64 / steps as i64) as u32
                };
                for i in 1..=steps {
                    std::thread::sleep(SWIPE_STEP);
                    self.send(PointerEvent::Move {
                        x: lerp(from.0, to.0, i),
                        y: lerp(from.1, to.1, i),
                    })?;
                }
                self.send(PointerEvent::Up { x: to.0, y: to.1 })?;
            }
            Command::Hold { x, y, ms } => {
                self.check_point(x, y)?;
                self.input_begins();
                self.send(PointerEvent::Down { x, y })?;
                std::thread::sleep(Duration::from_millis(ms));
                self.send(PointerEvent::Up { x, y })?;
            }
            Command::Key(Key::Remote(code)) => {
                self.input_begins();
                self.send(PointerEvent::Key(code))?;
            }
            Command::Key(Key::Esc) | Command::Quit => return Ok(true),
            Command::RightClick { x, y } => {
                self.check_point(x, y)?;
                self.input_begins();
                self.send(PointerEvent::Secondary { x, y })?;
            }
            Command::Hover { x, y } => {
                self.check_point(x, y)?;
                self.input_begins();
                self.send(PointerEvent::Hover { x, y })?;
            }
            Command::Scroll { x, y, dy } => {
                self.check_point(x, y)?;
                self.input_begins();
                self.send(PointerEvent::Wheel { x, y, dy })?;
            }
            Command::DeskKey(key, mods) => {
                self.input_begins();
                self.send(PointerEvent::DeskKey { key, mods })?;
            }
            Command::Appearance(dark) => {
                self.input_begins();
                self.send(PointerEvent::Appearance { dark })?;
            }
            Command::Type(ref text) => {
                self.input_begins();
                for c in text.chars() {
                    let (key, shift) = match c {
                        ' ' => (DeskKey::Space, false),
                        c => (DeskKey::Char(c), c.is_uppercase()),
                    };
                    let mods = Mods {
                        shift,
                        ..Mods::NONE
                    };
                    self.send(PointerEvent::DeskKey { key, mods })?;
                    // About a fast typist's pace, so each key repaints.
                    std::thread::sleep(Duration::from_millis(15));
                }
            }
            Command::Drop(ref files) => {
                let library = self
                    .library
                    .clone()
                    .ok_or("drop: no library to import into")?;
                self.input_begins();
                // What the window does with a drop, on this thread.
                self.send(crate::desktop::import_dropped(files, &library))?;
            }
            Command::Wait(ms) => std::thread::sleep(Duration::from_millis(ms)),
            Command::WaitFrame(ms) => {
                self.seen = self
                    .watch
                    .wait_past(self.seen, Duration::from_millis(ms))
                    .ok_or_else(|| format!("no flush within {ms} ms"))?;
            }
            Command::Shot(ref name) => {
                let frame = self.frame()?;
                let path = self.out_dir.join(name);
                save_png(&frame, &path).map_err(|e| format!("{e:#}"))?;
                println!("  shot {} ({:?} flush)", path.display(), frame.mode);
                self.reference = Some(frame.pixels);
            }
            Command::ExpectFlush(want) => {
                let got = self.frame()?.mode;
                if got != want {
                    return Err(format!("expected a {want:?} flush, got {got:?}"));
                }
            }
            Command::ExpectFlushes(want) => {
                let modes = self.watch.modes_since(self.input_mark);
                if modes.is_empty() {
                    return Err("no flush since the last input".into());
                }
                if let Some(i) = modes.iter().position(|&m| m != want) {
                    return Err(format!(
                        "expected only {want:?} flushes since the last input, \
                         but flush {} of {} was {:?} ({modes:?})",
                        i + 1,
                        modes.len(),
                        modes[i]
                    ));
                }
                println!("  {} {want:?} flushes since the last input", modes.len());
            }
            Command::ExpectPixel { x, y, rgb, tol } => {
                self.check_point(x, y)?;
                let frame = self.frame()?;
                let got = frame.pixels[(y * frame.width + x) as usize];
                if !pixel_close(got, rgb, tol) {
                    return Err(format!(
                        "pixel ({x}, {y}) is #{got:06x}, expected #{rgb:06x} (tolerance {tol})"
                    ));
                }
            }
            Command::WaitPixel { x, y, rgb, tol, ms } => {
                self.check_point(x, y)?;
                let deadline = Instant::now() + Duration::from_millis(ms);
                loop {
                    let got = self
                        .watch
                        .latest()
                        .map(|f| f.pixels[(y * f.width + x) as usize]);
                    if got.is_some_and(|got| pixel_close(got, rgb, tol)) {
                        break;
                    }
                    if Instant::now() >= deadline {
                        let got = got.map_or("no frame".into(), |g| format!("#{g:06x}"));
                        return Err(format!(
                            "pixel ({x}, {y}) is {got} after {ms} ms, waited for #{rgb:06x} \
                             (tolerance {tol})"
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                self.seen = self.watch.flushes();
            }
            Command::ExpectChanged => {
                let frame = self.frame()?;
                if self.reference.as_deref() == Some(&frame.pixels[..]) {
                    return Err("the frame is unchanged since the last shot".into());
                }
            }
        }
        Ok(false)
    }
}

fn save_png(frame: &Frame, path: &Path) -> Result<()> {
    let image = image::RgbImage::from_raw(frame.width, frame.height, frame.to_rgb8())
        .context("frame has unexpected size")?;
    image
        .save(path)
        .with_context(|| format!("couldn't write {}", path.display()))
}

/// The output dir: `--script-out`, or a fresh temp dir.
pub fn out_dir(requested: Option<&Path>) -> Result<PathBuf> {
    let dir = match requested {
        Some(dir) => dir.to_path_buf(),
        None => {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis());
            std::env::temp_dir().join(format!("gideon-script-{}-{stamp}", std::process::id()))
        }
    };
    std::fs::create_dir_all(&dir).with_context(|| format!("couldn't create {}", dir.display()))?;
    Ok(dir)
}

/// Read and parse a script file; parse errors carry the file name.
pub fn load(path: &Path) -> Result<Vec<Line>> {
    let src = std::fs::read_to_string(path)
        .with_context(|| format!("couldn't read script {}", path.display()))?;
    parse(&src).map_err(|f| anyhow::anyhow!("{}: {f}", path.display()))
}

/// Report a script's result; `Err` means the process should exit non-zero.
pub fn report(
    script: &Path,
    result: std::result::Result<Ending, Failure>,
    watch: &FrameWatch,
    out_dir: &Path,
) -> std::result::Result<(), ()> {
    match result {
        Ok(ending) => {
            let how = match ending {
                Ending::Quit => "quit",
                Ending::EndOfScript => "end of script",
            };
            println!("PASS {} ({how})", script.display());
            Ok(())
        }
        Err(failure) => {
            let shot = Runner::save_failure_shot(watch, out_dir);
            eprintln!("FAIL {failure}");
            if let Some(shot) = shot {
                eprintln!("  screen at failure: {}", shot.display());
            }
            Err(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(text: &str) -> Command {
        let lines = parse(text).unwrap();
        assert_eq!(lines.len(), 1, "{text}");
        lines.into_iter().next().unwrap().command
    }

    fn error(text: &str) -> String {
        parse(text).unwrap_err().message
    }

    #[test]
    fn type_takes_quoted_text_with_escapes() {
        assert_eq!(one(r#"type "gam ma""#), Command::Type("gam ma".into()));
        assert_eq!(
            one(r#"type "say \"hi\" \\o/""#),
            Command::Type(r#"say "hi" \o/"#.into())
        );
        assert!(error("type gamma").contains("expected"));
        assert!(error(r#"type "a"b""#).contains("unescaped"));
    }

    #[test]
    fn parses_every_command() {
        assert_eq!(one("tap 10 20"), Command::Tap { x: 10, y: 20 });
        assert_eq!(
            one("swipe 1 2 3 4"),
            Command::Swipe {
                from: (1, 2),
                to: (3, 4),
                ms: SWIPE_MS
            }
        );
        assert_eq!(
            one("swipe 1 2 3 4 500"),
            Command::Swipe {
                from: (1, 2),
                to: (3, 4),
                ms: 500
            }
        );
        assert_eq!(
            one("hold 5 6"),
            Command::Hold {
                x: 5,
                y: 6,
                ms: HOLD_MS
            }
        );
        assert_eq!(
            one("hold 5 6 800"),
            Command::Hold {
                x: 5,
                y: 6,
                ms: 800
            }
        );
        assert_eq!(
            one("key right"),
            Command::Key(Key::Remote(gesture::KEY_RIGHT))
        );
        assert_eq!(
            one("key pagedown"),
            Command::Key(Key::Remote(gesture::KEY_PAGEDOWN))
        );
        assert_eq!(one("key esc"), Command::Key(Key::Esc));
        assert_eq!(one("wait 250"), Command::Wait(250));
        assert_eq!(one("wait-frame"), Command::WaitFrame(WAIT_FRAME_MS));
        assert_eq!(one("wait-frame 900"), Command::WaitFrame(900));
        assert_eq!(one("shot home.png"), Command::Shot("home.png".into()));
        assert_eq!(
            one("expect-flush partial"),
            Command::ExpectFlush(RefreshMode::Partial)
        );
        assert_eq!(
            one("expect-flushes partial"),
            Command::ExpectFlushes(RefreshMode::Partial)
        );
        assert_eq!(
            one("expect-pixel 1 2 #FF8000"),
            Command::ExpectPixel {
                x: 1,
                y: 2,
                rgb: 0xFF8000,
                tol: 0
            }
        );
        assert_eq!(
            one("expect-pixel 1 2 #000000 12"),
            Command::ExpectPixel {
                x: 1,
                y: 2,
                rgb: 0,
                tol: 12
            }
        );
        assert_eq!(one("expect-changed"), Command::ExpectChanged);
        assert_eq!(
            one("wait-pixel 1 2 #a85f38 8 20000"),
            Command::WaitPixel {
                x: 1,
                y: 2,
                rgb: 0xA85F38,
                tol: 8,
                ms: 20_000
            }
        );
        assert_eq!(
            one("wait-pixel 1 2 #000000"),
            Command::WaitPixel {
                x: 1,
                y: 2,
                rgb: 0,
                tol: 0,
                ms: WAIT_PIXEL_MS
            }
        );
        assert_eq!(one("quit"), Command::Quit);
        assert_eq!(one("rclick 5 6"), Command::RightClick { x: 5, y: 6 });
        assert_eq!(one("hover 5 6"), Command::Hover { x: 5, y: 6 });
        assert_eq!(one("appearance dark"), Command::Appearance(true));
        assert_eq!(one("appearance light"), Command::Appearance(false));
        assert_eq!(
            one("scroll 5 6 -120"),
            Command::Scroll {
                x: 5,
                y: 6,
                dy: -120
            }
        );
        assert_eq!(
            one("dkey down"),
            Command::DeskKey(DeskKey::Down, Mods::NONE)
        );
        assert_eq!(
            one("dkey cmd+1"),
            Command::DeskKey(DeskKey::Char('1'), Mods::CMD)
        );
        assert_eq!(
            one("dkey cmd+alt+s"),
            Command::DeskKey(
                DeskKey::Char('s'),
                Mods {
                    cmd: true,
                    alt: true,
                    ..Mods::NONE
                }
            )
        );
    }

    #[test]
    fn skips_comments_and_blanks_and_keeps_line_numbers() {
        let lines = parse("# open\n\n   tap 1 1\n  # note\nquit\n").unwrap();
        assert_eq!(
            lines,
            vec![
                Line {
                    number: 3,
                    command: Command::Tap { x: 1, y: 1 }
                },
                Line {
                    number: 5,
                    command: Command::Quit
                },
            ]
        );
    }

    #[test]
    fn rejects_bad_lines_with_their_number() {
        let err = parse("tap 1 1\nfly 2 2\n").unwrap_err();
        assert_eq!(err.line, 2);
        assert!(err.message.contains("unknown command"), "{}", err.message);

        assert!(error("tap 1").contains("expected 2 arguments"));
        assert!(error("tap 1 2 3").contains("expected 2 arguments"));
        assert!(error("tap -1 2").contains("not a whole number"));
        assert!(error("swipe 1 2 3").contains("expected 4 to 5"));
        assert!(error("key home").contains("unknown key"));
        assert!(error("expect-flush medium").contains("not full or partial"));
        assert!(error("expect-flushes medium").contains("not full or partial"));
        assert!(error("expect-pixel 1 2 red").contains("#rrggbb"));
        assert!(error("expect-pixel 1 2 #fff").contains("#rrggbb"));
        assert!(error("expect-pixel 1 2 #ffffff 300").contains("0-255"));
        assert!(error("shot ../x.png").contains("plain NAME.png"));
        assert!(error("shot x.jpg").contains("plain NAME.png"));
        assert!(error("quit now").contains("expected 0 arguments"));
    }

    fn frame(pixels: Vec<u32>, mode: RefreshMode) -> Frame {
        Frame {
            width: pixels.len() as u32,
            height: 1,
            pixels,
            mode,
        }
    }

    #[test]
    fn runs_expectations_against_recorded_frames() {
        let watch = FrameWatch::default();
        watch.record(frame(vec![0xFFFFFF, 0x000000], RefreshMode::Full));
        let (sender, mut input) = gideon_device::desktop::input_channel();
        let out = tempfile::tempdir().unwrap();
        let script = parse(
            "expect-flush full\n\
             expect-pixel 0 0 #fafafa 5\n\
             tap 1 0\n\
             wait-frame 2000\n\
             expect-flush partial\n\
             expect-changed\n\
             shot after.png\n\
             expect-pixel 1 0 #000000\n",
        )
        .unwrap();
        std::thread::scope(|s| {
            let runner = Runner::new(sender, &watch, out.path().to_path_buf(), (2, 1));
            let run = s.spawn(|| runner.run(&script));
            // Play the app: answer the tap with a partial repaint.
            use gideon_device::{InputSource, UiEvent};
            assert_eq!(input.next_event().unwrap(), UiEvent::Tap { x: 1, y: 0 });
            watch.record(frame(vec![0xFFFFFF, 0x101010], RefreshMode::Partial));
            let err = run.join().unwrap().unwrap_err();
            assert_eq!(err.line, 8);
            assert!(err.message.contains("#101010"), "{}", err.message);
        });
        assert!(out.path().join("after.png").exists());
        assert!(Runner::save_failure_shot(&watch, out.path()).is_some());
    }

    #[test]
    fn wait_frame_times_out_when_nothing_repaints() {
        let watch = FrameWatch::default();
        watch.record(frame(vec![0], RefreshMode::Full));
        let (sender, _input) = gideon_device::desktop::input_channel();
        let out = tempfile::tempdir().unwrap();
        let script = parse("key right\nwait-frame 50\n").unwrap();
        let err = Runner::new(sender, &watch, out.path().to_path_buf(), (1, 1))
            .run(&script)
            .unwrap_err();
        assert_eq!(err.line, 2);
        assert_eq!(err.message, "no flush within 50 ms");
    }

    #[test]
    fn expect_changed_fails_on_an_identical_frame_and_quit_stops() {
        let watch = FrameWatch::default();
        watch.record(frame(vec![7], RefreshMode::Full));
        let (sender, _input) = gideon_device::desktop::input_channel();
        let out = tempfile::tempdir().unwrap();
        let script = parse("quit\nexpect-changed\n").unwrap();
        let runner = Runner::new(sender.clone(), &watch, out.path().to_path_buf(), (1, 1));
        assert_eq!(runner.run(&script), Ok(Ending::Quit));
        let script = parse("expect-changed\n").unwrap();
        let err = Runner::new(sender, &watch, out.path().to_path_buf(), (1, 1))
            .run(&script)
            .unwrap_err();
        assert!(err.message.contains("unchanged"), "{}", err.message);
    }

    #[test]
    fn expect_flushes_checks_every_flush_since_the_input() {
        let watch = FrameWatch::default();
        watch.record(frame(vec![0], RefreshMode::Full));
        let (sender, mut input) = gideon_device::desktop::input_channel();
        let out = tempfile::tempdir().unwrap();
        let script = parse(
            "swipe 0 0 1 0 50\n\
             wait-frame 2000\n\
             expect-flushes partial\n\
             tap 0 0\n\
             wait-frame 2000\n\
             expect-flushes partial\n",
        )
        .unwrap();
        std::thread::scope(|s| {
            let runner = Runner::new(sender, &watch, out.path().to_path_buf(), (2, 1));
            let run = s.spawn(|| runner.run(&script));
            use gideon_device::InputSource;
            // The swipe: two Partial repaints (the Full landing frame came
            // before it and doesn't count).
            input.next_event().unwrap();
            watch.record(frame(vec![1], RefreshMode::Partial));
            watch.record(frame(vec![2], RefreshMode::Partial));
            // The tap: a Partial, then a Full.
            input.next_event().unwrap();
            watch.record(frame(vec![3], RefreshMode::Partial));
            watch.record(frame(vec![4], RefreshMode::Full));
            let err = run.join().unwrap().unwrap_err();
            assert_eq!(err.line, 6);
            assert!(
                err.message.contains("flush 2 of 2 was Full"),
                "{}",
                err.message
            );
        });
    }
}
