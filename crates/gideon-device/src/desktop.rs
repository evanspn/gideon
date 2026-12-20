//! Desktop backend pieces: a display that hands finished frames to a window,
//! and an input source fed with mouse/keyboard events from that window.
//!
//! Nothing here knows about a windowing toolkit — it is plain `std`, so it
//! compiles (and is tested) everywhere. The window itself lives in
//! gideon-app's `desktop` module (feature `desktop`, macOS), which runs the
//! toolkit's event loop on the main thread and the app on a worker thread:
//!
//! * the app draws into a [`DesktopDisplay`]; every `flush` sends a
//!   [`Frame`] to the window through a sink closure;
//! * the window maps mouse positions to screen coordinates with
//!   [`window_to_screen`] and sends [`PointerEvent`]s through a
//!   [`PointerSender`]; the app reads them from the paired [`DesktopInput`],
//!   which classifies them with the same gesture code as the Kobo touch panel
//!   ([`crate::gesture`]) — taps, swipes, drags, holds and long-presses.
//!
//! Dropping every [`PointerSender`] closes the input: the app's event loop
//! then ends with `Exit::Close`, exactly as when the Kobo input goes away.
//!
//! None of this exercises Kobo device code (framebuffer ioctls, evdev, MTK
//! Wi-Fi/Bluetooth, suspend); it exists for fast UI iteration.

use std::collections::VecDeque;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gideon_render::{GrayPage, RgbPage};

use crate::gesture::{
    classify_gesture, classify_hold, classify_motion, queue, remote_key_to_page, LONG_PRESS_MS,
};
use crate::input::{DeskKey, InputSource, Mods, UiEvent};
use crate::{blit_into, blit_rgb_into, overlay_into, Display, Error, RefreshMode, Result};

/// A Kobo model the desktop window can impersonate: its panel resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceProfile {
    pub name: &'static str,
    pub width: u32,
    pub height: u32,
}

impl DeviceProfile {
    /// Kobo Libra Colour (and Libra 2): 1264x1680. The default.
    pub const LIBRA_COLOUR: Self = Self {
        name: "libra-colour",
        width: 1264,
        height: 1680,
    };
    /// Kobo Clara family (Clara HD / 2E / BW / Colour): 1072x1448.
    pub const CLARA: Self = Self {
        name: "clara",
        width: 1072,
        height: 1448,
    };

    pub const ALL: [Self; 2] = [Self::LIBRA_COLOUR, Self::CLARA];

    /// Look a profile up by name (case-insensitive).
    pub fn by_name(name: &str) -> Option<Self> {
        let name = name.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|p| p.name == name)
    }
}

/// Map a position inside the window (in the window's own pixels, any
/// scale) to panel coordinates, clamped to the panel. Kobo emulation
/// (`--device`): the window shows the whole panel, stretched to the
/// window's size.
pub fn window_to_screen(
    (x, y): (f64, f64),
    (window_w, window_h): (u32, u32),
    (screen_w, screen_h): (u32, u32),
) -> (u32, u32) {
    let map = |v: f64, window: u32, screen: u32| -> u32 {
        if window == 0 || screen == 0 {
            return 0;
        }
        let scaled = (v * f64::from(screen) / f64::from(window)).floor();
        scaled.clamp(0.0, f64::from(screen - 1)) as u32
    };
    (map(x, window_w, screen_w), map(y, window_h, screen_h))
}

/// Native mode: the window's content area IS the framebuffer, in physical
/// pixels — no scaling. Where a frame is smaller than the window (a wide
/// window showing the portrait layout, or the last frame while a resize is
/// still being laid out) it is centred, with neutral margins around it.
/// This is the top-left corner of the frame inside the window.
pub fn frame_offset(
    (window_w, window_h): (u32, u32),
    (frame_w, frame_h): (u32, u32),
) -> (u32, u32) {
    (
        window_w.saturating_sub(frame_w) / 2,
        window_h.saturating_sub(frame_h) / 2,
    )
}

/// Native mode: map a window position (physical pixels) to the frame drawn
/// centred in it, 1:1. `None` outside the frame (a click on a margin).
pub fn window_to_frame(
    (x, y): (f64, f64),
    window: (u32, u32),
    frame: (u32, u32),
) -> Option<(u32, u32)> {
    let (ox, oy) = frame_offset(window, frame);
    let fx = (x - f64::from(ox)).floor();
    let fy = (y - f64::from(oy)).floor();
    let inside = |v: f64, len: u32| v >= 0.0 && v < f64::from(len);
    (inside(fx, frame.0) && inside(fy, frame.1)).then_some((fx as u32, fy as u32))
}

/// [`window_to_frame`], clamped to the frame's edge instead of refused: for
/// a drag that started on the frame and has since left it.
pub fn window_to_frame_clamped(
    (x, y): (f64, f64),
    window: (u32, u32),
    frame: (u32, u32),
) -> (u32, u32) {
    let (ox, oy) = frame_offset(window, frame);
    let clamp = |v: f64, off: u32, len: u32| -> u32 {
        (v - f64::from(off))
            .floor()
            .clamp(0.0, f64::from(len.saturating_sub(1))) as u32
    };
    (clamp(x, ox, frame.0), clamp(y, oy, frame.1))
}

/// A raw input event from the window, already in panel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerEvent {
    /// Mouse button pressed: a finger touches the panel.
    Down { x: u32, y: u32 },
    /// Mouse moved with the button held: the finger slides.
    Move { x: u32, y: u32 },
    /// Mouse button released: the finger lifts.
    Up { x: u32, y: u32 },
    /// A key, as its Linux evdev code (`crate::gesture::KEY_*`), routed
    /// through the Bluetooth-remote key table.
    Key(u16),
    /// Native mode: the window settled at a new framebuffer size (physical
    /// pixels). Delivered to the app as [`UiEvent::Resize`]; never lost to
    /// a drain, and only the newest of several pending ones is kept.
    Resize { width: u32, height: u32 },
    /// The window's light/dark appearance (macOS), at start and on change.
    /// Delivered as [`UiEvent::Appearance`]; like a resize, never lost to a
    /// drain.
    Appearance { dark: bool },
    /// Desktop layout: the mouse moved with no button down.
    Hover { x: u32, y: u32 },
    /// Desktop layout: a secondary click (right button, Control-click).
    Secondary { x: u32, y: u32 },
    /// Desktop layout: a scroll of `dy` frame pixels over (x, y);
    /// positive reveals what is below.
    Wheel { x: u32, y: u32, dy: i32 },
    /// Desktop layout: a key with its modifiers, passed through as
    /// [`UiEvent::Key`] rather than the remote table.
    DeskKey { key: DeskKey, mods: Mods },
    /// Desktop layout: a character of typed text (an input method's
    /// commit), passed through as [`UiEvent::Text`].
    Text(char),
    /// Desktop layout: dropped files were imported ([`UiEvent::Imported`]).
    Imported { manga: u32, books: u32 },
}

/// The window's end of the input channel. Cheap to clone; dropping every
/// clone closes the [`DesktopInput`].
#[derive(Debug, Clone)]
pub struct PointerSender(mpsc::Sender<PointerEvent>);

impl PointerSender {
    /// Send an event; `false` once the app has gone away.
    pub fn send(&self, event: PointerEvent) -> bool {
        self.0.send(event).is_ok()
    }
}

/// A connected sender / input pair.
pub fn input_channel() -> (PointerSender, DesktopInput) {
    let (tx, rx) = mpsc::channel();
    (PointerSender(tx), DesktopInput::new(rx))
}

/// The contact in progress (mouse button held).
#[derive(Debug, Clone, Copy)]
struct Contact {
    start: (u32, u32),
    at: (u32, u32),
    down_at: Instant,
    /// Already offered as a hold (once per contact, like the Kobo tracker).
    hold_offered: bool,
    /// Last in-flight position reported, so a still mouse sends no drags.
    reported: (u32, u32),
}

/// [`InputSource`] fed by a window through a [`PointerSender`].
pub struct DesktopInput {
    rx: mpsc::Receiver<PointerEvent>,
    contact: Option<Contact>,
    pending: VecDeque<UiEvent>,
}

impl DesktopInput {
    fn new(rx: mpsc::Receiver<PointerEvent>) -> Self {
        Self {
            rx,
            contact: None,
            pending: VecDeque::new(),
        }
    }

    /// Feed one raw event through the gesture classifiers.
    fn push(&mut self, event: PointerEvent, now: Instant) {
        match event {
            PointerEvent::Down { x, y } => {
                self.contact = Some(Contact {
                    start: (x, y),
                    at: (x, y),
                    down_at: now,
                    hold_offered: false,
                    reported: (x, y),
                });
            }
            PointerEvent::Move { x, y } => {
                if let Some(c) = self.contact.as_mut() {
                    c.at = (x, y);
                    if c.reported != (x, y) {
                        c.reported = (x, y);
                        if let Some(event) = classify_motion(c.start, (x, y)) {
                            queue(&mut self.pending, event);
                        }
                    }
                }
            }
            PointerEvent::Up { x, y } => {
                if let Some(c) = self.contact.take() {
                    let held_ms = now.saturating_duration_since(c.down_at).as_millis() as u64;
                    queue(
                        &mut self.pending,
                        classify_gesture(c.start, (x, y), held_ms),
                    );
                }
            }
            PointerEvent::Key(code) => {
                if let Some(event) = remote_key_to_page(code) {
                    queue(&mut self.pending, event);
                }
            }
            PointerEvent::Hover { x, y } => {
                // Only where the pointer is now matters.
                self.pending.retain(|e| !matches!(e, UiEvent::Hover { .. }));
                self.pending.push_back(UiEvent::Hover { x, y });
            }
            PointerEvent::Secondary { x, y } => {
                self.pending.push_back(UiEvent::ContextClick { x, y });
            }
            PointerEvent::Wheel { x, y, dy } => {
                // A trackpad reports a scroll as dozens of small deltas: add
                // them up, so a slow repaint scrolls further, not later.
                if let Some(UiEvent::Scroll { dy: pending, .. }) = self.pending.back_mut() {
                    *pending = pending.saturating_add(dy);
                } else {
                    self.pending.push_back(UiEvent::Scroll { x, y, dy });
                }
            }
            PointerEvent::DeskKey { key, mods } => {
                self.pending.push_back(UiEvent::Key { key, mods });
            }
            PointerEvent::Text(ch) => {
                self.pending.push_back(UiEvent::Text { ch });
            }
            PointerEvent::Imported { manga, books } => {
                self.pending.push_back(UiEvent::Imported { manga, books });
            }
            PointerEvent::Resize { width, height } => {
                // The newest size replaces any still waiting: the app lays
                // out once, for where the window ended up.
                self.pending
                    .retain(|e| !matches!(e, UiEvent::Resize { .. }));
                self.pending.push_back(UiEvent::Resize { width, height });
            }
            PointerEvent::Appearance { dark } => {
                self.pending
                    .retain(|e| !matches!(e, UiEvent::Appearance { .. }));
                self.pending.push_back(UiEvent::Appearance { dark });
            }
        }
    }

    /// How long until the contact in progress becomes a hold, if one is.
    fn time_until_hold(&self, now: Instant) -> Option<Duration> {
        let c = self.contact.as_ref().filter(|c| !c.hold_offered)?;
        let due = c.down_at + Duration::from_millis(LONG_PRESS_MS);
        Some(due.saturating_duration_since(now))
    }

    /// Offer the contact as a hold once it has been down long enough.
    fn check_hold(&mut self, now: Instant) {
        if self.time_until_hold(now) != Some(Duration::ZERO) {
            return;
        }
        if let Some(c) = self.contact.as_mut() {
            c.hold_offered = true;
            if let Some(event) = classify_hold(c.start, c.at) {
                queue(&mut self.pending, event);
            }
        }
    }

    /// Wait for input until `deadline` (forever when `None`), classifying as
    /// events arrive. Returns once something is pending or the deadline
    /// passes; errors when the window side has gone away.
    fn pump(&mut self, deadline: Option<Instant>) -> Result<()> {
        loop {
            let now = Instant::now();
            self.check_hold(now);
            if !self.pending.is_empty() {
                return Ok(());
            }
            let until_deadline = deadline.map(|d| d.saturating_duration_since(now));
            if until_deadline == Some(Duration::ZERO) {
                return Ok(());
            }
            let wait = until_deadline
                .into_iter()
                .chain(self.time_until_hold(now))
                .min();
            let received = match wait {
                Some(wait) => self.rx.recv_timeout(wait),
                None => self
                    .rx
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            };
            match received {
                Ok(event) => self.push(event, Instant::now()),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Error::Display("desktop window closed".to_string()));
                }
            }
        }
    }

    /// Drop everything queued and forget the contact in progress, like the
    /// Kobo reader's flush. A close is not lost: the channel stays
    /// disconnected and the next read reports it. Nor is a resize: the
    /// display must still follow the window, so the newest one survives.
    fn drain(&mut self) {
        let mut resize = self
            .pending
            .iter()
            .rev()
            .find(|e| matches!(e, UiEvent::Resize { .. }))
            .copied();
        let mut appearance = self
            .pending
            .iter()
            .rev()
            .find(|e| matches!(e, UiEvent::Appearance { .. }))
            .copied();
        while let Ok(event) = self.rx.try_recv() {
            match event {
                PointerEvent::Resize { width, height } => {
                    resize = Some(UiEvent::Resize { width, height });
                }
                PointerEvent::Appearance { dark } => {
                    appearance = Some(UiEvent::Appearance { dark });
                }
                _ => {}
            }
        }
        self.contact = None;
        self.pending.clear();
        self.pending.extend(resize);
        self.pending.extend(appearance);
    }
}

impl InputSource for DesktopInput {
    fn next_event(&mut self) -> Result<UiEvent> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Ok(event);
            }
            self.pump(None)?;
        }
    }

    fn poll_event(&mut self, timeout: Duration) -> Result<Option<UiEvent>> {
        if let Some(event) = self.pending.pop_front() {
            return Ok(Some(event));
        }
        self.pump(Some(Instant::now() + timeout))?;
        Ok(self.pending.pop_front())
    }

    fn discard_queued(&mut self) {
        self.drain();
    }

    fn discard_taps(&mut self) {
        // No sleep requests on the desktop, so nothing survives the drain.
        self.drain();
    }
}

/// A finished frame, ready to present: `0x00RRGGBB` pixels, row-major.
#[derive(Debug, Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
    /// The refresh the app asked for — the window can simulate e-ink with it.
    pub mode: RefreshMode,
}

impl Frame {
    /// Packed 8-bit RGB, e.g. for writing a PNG.
    pub fn to_rgb8(&self) -> Vec<u8> {
        self.pixels
            .iter()
            .flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8])
            .collect()
    }
}

/// Where flushed frames go (the window, or a screenshot).
pub type FrameSink = Box<dyn FnMut(Frame) + Send>;

/// [`Display`] that keeps a color backbuffer and hands a copy to a sink on
/// every flush. Color blits stay in color (like the Kaleido backend); gray
/// blits are shown as gray.
pub struct DesktopDisplay {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
    sink: FrameSink,
    /// Refresh modes recorded by `flush`, like `MemoryDisplay::flushes`.
    pub flushes: Vec<RefreshMode>,
}

fn gray_px(v: u8) -> u32 {
    let v = u32::from(v);
    (v << 16) | (v << 8) | v
}

impl DesktopDisplay {
    pub fn new(width: u32, height: u32, sink: FrameSink) -> Self {
        Self {
            width,
            height,
            pixels: vec![0x00FF_FFFF; (width * height) as usize],
            sink,
            flushes: Vec::new(),
        }
    }

    /// The current backbuffer as `0x00RRGGBB` pixels.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }
}

impl Display for DesktopDisplay {
    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn blit(&mut self, page: &GrayPage, offset_y: u32) -> Result<()> {
        let mut gray = vec![0xFF; self.pixels.len()];
        blit_into(&mut gray, self.width, self.height, page, offset_y);
        for (dst, &v) in self.pixels.iter_mut().zip(&gray) {
            *dst = gray_px(v);
        }
        Ok(())
    }

    fn blit_rgb(&mut self, page: &RgbPage, offset_y: u32) -> Result<()> {
        let mut rgb = vec![0xFF; self.pixels.len() * 3];
        blit_rgb_into(&mut rgb, self.width, self.height, page, offset_y);
        let (rgb, _) = rgb.as_chunks::<3>();
        for (dst, px) in self.pixels.iter_mut().zip(rgb) {
            *dst = (u32::from(px[0]) << 16) | (u32::from(px[1]) << 8) | u32::from(px[2]);
        }
        Ok(())
    }

    fn overlay(&mut self, page: &GrayPage, x: u32, y: u32) -> Result<()> {
        // Reuse the shared clipping maths on a gray copy of the region the
        // overlay covers, then write just those pixels back.
        let copy_w = page.width.min(self.width.saturating_sub(x));
        let copy_h = page.height.min(self.height.saturating_sub(y));
        if copy_w == 0 || copy_h == 0 {
            return Ok(());
        }
        let mut gray = vec![0u8; (copy_w * copy_h) as usize];
        overlay_into(&mut gray, copy_w, copy_h, page, 0, 0);
        for row in 0..copy_h {
            for col in 0..copy_w {
                let v = gray[(row * copy_w + col) as usize];
                self.pixels[((y + row) * self.width + x + col) as usize] = gray_px(v);
            }
        }
        Ok(())
    }

    /// Native mode follows the window: a new size starts from a white
    /// backbuffer, and the app repaints it in full.
    fn resize(&mut self, width: u32, height: u32) -> bool {
        if (width, height) == (self.width, self.height) || width == 0 || height == 0 {
            return false;
        }
        self.width = width;
        self.height = height;
        self.pixels = vec![0x00FF_FFFF; (width * height) as usize];
        true
    }

    fn flush(&mut self, mode: RefreshMode) -> Result<()> {
        self.flushes.push(mode);
        (self.sink)(Frame {
            width: self.width,
            height: self.height,
            pixels: self.pixels.clone(),
            mode,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gesture::{KEY_LEFT, KEY_PAGEDOWN, KEY_PAGEUP, KEY_RIGHT, TAP_SLOP_PX};
    use std::sync::{Arc, Mutex};

    fn feed(events: &[(PointerEvent, u64)]) -> Vec<UiEvent> {
        // Drive `push` directly with synthetic timestamps (ms after start).
        let (_tx, mut input) = input_channel();
        let t0 = Instant::now();
        for &(event, ms) in events {
            input.push(event, t0 + Duration::from_millis(ms));
        }
        input.pending.into_iter().collect()
    }

    #[test]
    fn click_is_a_tap_where_the_button_came_up() {
        let got = feed(&[
            (PointerEvent::Down { x: 100, y: 200 }, 0),
            (PointerEvent::Up { x: 103, y: 205 }, 80),
        ]);
        assert_eq!(got, vec![UiEvent::Tap { x: 103, y: 205 }]);
    }

    #[test]
    fn drag_reports_in_flight_and_ends_as_a_swipe() {
        let far = 100 + TAP_SLOP_PX + 50;
        let got = feed(&[
            (PointerEvent::Down { x: 100, y: 500 }, 0),
            // Inside the slop: still a candidate tap, nothing reported.
            (PointerEvent::Move { x: 110, y: 500 }, 10),
            (PointerEvent::Move { x: far, y: 500 }, 20),
            (PointerEvent::Up { x: far, y: 500 }, 30),
        ]);
        assert_eq!(
            got,
            vec![
                UiEvent::Drag {
                    x0: 100,
                    y0: 500,
                    x1: far,
                    y1: 500
                },
                UiEvent::Swipe {
                    x0: 100,
                    y0: 500,
                    x1: far,
                    y1: 500
                },
            ]
        );
    }

    #[test]
    fn a_long_still_click_is_a_long_press() {
        let got = feed(&[
            (PointerEvent::Down { x: 50, y: 60 }, 0),
            (PointerEvent::Up { x: 50, y: 60 }, LONG_PRESS_MS + 10),
        ]);
        assert_eq!(got, vec![UiEvent::LongPress { x: 50, y: 60 }]);
    }

    #[test]
    fn holding_the_button_offers_a_hold_by_the_clock() {
        let (tx, mut input) = input_channel();
        assert!(tx.send(PointerEvent::Down { x: 7, y: 9 }));
        // Nothing moves: the hold must arrive from the timer alone.
        let first = input.poll_event(Duration::from_millis(LONG_PRESS_MS + 500));
        assert_eq!(first.unwrap(), Some(UiEvent::Hold { x: 7, y: 9 }));
        assert!(tx.send(PointerEvent::Up { x: 7, y: 9 }));
        assert_eq!(
            input.next_event().unwrap(),
            UiEvent::LongPress { x: 7, y: 9 }
        );
    }

    #[test]
    fn arrow_and_page_keys_turn_pages_like_a_remote() {
        let got = feed(&[
            (PointerEvent::Key(KEY_RIGHT), 0),
            (PointerEvent::Key(KEY_PAGEDOWN), 0),
            (PointerEvent::Key(KEY_LEFT), 0),
            (PointerEvent::Key(KEY_PAGEUP), 0),
            (PointerEvent::Key(1), 0), // KEY_ESC: not a page key
        ]);
        assert_eq!(
            got,
            vec![
                UiEvent::RemoteNext,
                UiEvent::RemoteNext,
                UiEvent::RemotePrev,
                UiEvent::RemotePrev,
            ]
        );
    }

    #[test]
    fn closing_the_window_ends_the_input() {
        let (tx, mut input) = input_channel();
        assert!(tx.send(PointerEvent::Down { x: 1, y: 1 }));
        assert!(tx.send(PointerEvent::Up { x: 1, y: 1 }));
        drop(tx);
        // Queued input is still delivered, then the close.
        assert_eq!(input.next_event().unwrap(), UiEvent::Tap { x: 1, y: 1 });
        assert!(input.next_event().is_err());
        assert!(input.poll_event(Duration::from_millis(1)).is_err());
    }

    #[test]
    fn discard_drops_queued_input_and_the_contact() {
        let (tx, mut input) = input_channel();
        tx.send(PointerEvent::Down { x: 1, y: 1 });
        tx.send(PointerEvent::Up { x: 1, y: 1 });
        tx.send(PointerEvent::Down { x: 5, y: 5 });
        input.discard_taps();
        // The lift of the dropped contact must not produce a tap.
        tx.send(PointerEvent::Up { x: 5, y: 5 });
        assert_eq!(input.poll_event(Duration::from_millis(5)).unwrap(), None);
    }

    #[test]
    fn window_positions_scale_to_the_panel() {
        let panel = (1264, 1680);
        // A half-size window (or a Retina window at 1x logical, 2x physical).
        assert_eq!(window_to_screen((0.0, 0.0), (632, 840), panel), (0, 0));
        assert_eq!(
            window_to_screen((316.0, 420.0), (632, 840), panel),
            (632, 840)
        );
        assert_eq!(
            window_to_screen((316.0, 420.0), (1264, 1680), panel),
            (316, 420)
        );
        // Outside the window (a drag that left it) clamps to the edge.
        assert_eq!(
            window_to_screen((-20.0, 9999.0), (632, 840), panel),
            (0, 1679)
        );
    }

    #[test]
    fn a_narrower_frame_is_centred_and_mapped_one_to_one() {
        // A 2400x1600 window showing a 1200x1600 frame: 600 px margins.
        let (window, frame) = ((2400, 1600), (1200, 1600));
        assert_eq!(frame_offset(window, frame), (600, 0));
        assert_eq!(window_to_frame((600.0, 0.0), window, frame), Some((0, 0)));
        assert_eq!(
            window_to_frame((1799.6, 1599.9), window, frame),
            Some((1199, 1599))
        );
        assert_eq!(
            window_to_frame((1000.5, 400.2), window, frame),
            Some((400, 400))
        );
        // Clicks on the margins are no touches.
        assert_eq!(window_to_frame((599.9, 800.0), window, frame), None);
        assert_eq!(window_to_frame((1800.0, 800.0), window, frame), None);
        assert_eq!(window_to_frame((-1.0, -1.0), window, frame), None);
        // A drag that wandered onto a margin reports the frame's edge.
        assert_eq!(
            window_to_frame_clamped((10.0, 2000.0), window, frame),
            (0, 1599)
        );
        assert_eq!(
            window_to_frame_clamped((2399.0, -5.0), window, frame),
            (1199, 0)
        );
    }

    #[test]
    fn a_frame_filling_the_window_maps_straight_through() {
        let size = (1500, 2000);
        assert_eq!(frame_offset(size, size), (0, 0));
        assert_eq!(window_to_frame((0.0, 0.0), size, size), Some((0, 0)));
        assert_eq!(
            window_to_frame((1499.0, 1999.0), size, size),
            Some((1499, 1999))
        );
        assert_eq!(window_to_frame((1500.0, 10.0), size, size), None);
        // A frame larger than the window (a shrink not yet laid out) is
        // shown from its top-left corner.
        assert_eq!(frame_offset((800, 600), (1000, 1000)), (0, 0));
        assert_eq!(
            window_to_frame((799.0, 599.0), (800, 600), (1000, 1000)),
            Some((799, 599))
        );
    }

    #[test]
    fn resizes_coalesce_to_the_newest_and_keep_their_place() {
        let got = feed(&[
            (
                PointerEvent::Resize {
                    width: 900,
                    height: 1200,
                },
                0,
            ),
            (PointerEvent::Key(KEY_RIGHT), 1),
            (
                PointerEvent::Resize {
                    width: 1000,
                    height: 1300,
                },
                2,
            ),
        ]);
        assert_eq!(
            got,
            vec![
                UiEvent::RemoteNext,
                UiEvent::Resize {
                    width: 1000,
                    height: 1300
                },
            ]
        );
    }

    #[test]
    fn a_drain_keeps_the_newest_resize() {
        let (tx, mut input) = input_channel();
        tx.send(PointerEvent::Resize {
            width: 700,
            height: 900,
        });
        tx.send(PointerEvent::Down { x: 1, y: 1 });
        tx.send(PointerEvent::Up { x: 1, y: 1 });
        tx.send(PointerEvent::Resize {
            width: 800,
            height: 1000,
        });
        tx.send(PointerEvent::Key(KEY_LEFT));
        // Stale taps go; the display must still follow the window.
        input.discard_taps();
        assert_eq!(
            input.poll_event(Duration::from_millis(5)).unwrap(),
            Some(UiEvent::Resize {
                width: 800,
                height: 1000
            })
        );
        assert_eq!(input.poll_event(Duration::from_millis(5)).unwrap(), None);

        // Already classified and pending when the drain comes: kept too.
        tx.send(PointerEvent::Resize {
            width: 640,
            height: 480,
        });
        input
            .pump(Some(Instant::now() + Duration::from_millis(50)))
            .unwrap();
        input.discard_queued();
        assert_eq!(
            input.next_event().unwrap(),
            UiEvent::Resize {
                width: 640,
                height: 480
            }
        );
    }

    #[test]
    fn the_display_resizes_to_a_white_frame_of_the_new_size() {
        let frames: Arc<Mutex<Vec<Frame>>> = Arc::default();
        let sink_frames = frames.clone();
        let mut d =
            DesktopDisplay::new(4, 3, Box::new(move |f| sink_frames.lock().unwrap().push(f)));
        assert!(!d.resize(4, 3), "same size");
        assert!(!d.resize(0, 3), "degenerate");
        assert!(d.resize(6, 2));
        assert_eq!((d.width(), d.height()), (6, 2));
        assert_eq!(d.pixels(), &[0x00FF_FFFF; 12][..]);
        d.flush(RefreshMode::Full).unwrap();
        let frames = frames.lock().unwrap();
        assert_eq!((frames[0].width, frames[0].height), (6, 2));
        assert_eq!(frames[0].pixels.len(), 12);
    }

    #[test]
    fn profiles_resolve_by_name() {
        assert_eq!(
            DeviceProfile::by_name("Libra-Colour"),
            Some(DeviceProfile::LIBRA_COLOUR)
        );
        assert_eq!(DeviceProfile::by_name("clara"), Some(DeviceProfile::CLARA));
        assert_eq!(DeviceProfile::by_name("kindle"), None);
    }

    #[test]
    fn display_hands_every_flush_to_the_sink_and_records_the_mode() {
        let frames: Arc<Mutex<Vec<Frame>>> = Arc::default();
        let sink_frames = frames.clone();
        let mut d =
            DesktopDisplay::new(2, 1, Box::new(move |f| sink_frames.lock().unwrap().push(f)));
        let gray = GrayPage {
            width: 2,
            height: 1,
            pixels: vec![0x00, 0x80],
        };
        d.blit(&gray, 0).unwrap();
        d.flush(RefreshMode::Full).unwrap();
        let red = RgbPage {
            width: 2,
            height: 1,
            pixels: vec![255, 0, 0, 0, 0, 255],
        };
        d.blit_rgb(&red, 0).unwrap();
        d.overlay(
            &GrayPage {
                width: 1,
                height: 1,
                pixels: vec![0x40],
            },
            1,
            0,
        )
        .unwrap();
        d.flush(RefreshMode::Partial).unwrap();

        assert_eq!(d.flushes, vec![RefreshMode::Full, RefreshMode::Partial]);
        let frames = frames.lock().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].pixels, vec![0x000000, 0x808080]);
        assert_eq!(frames[0].mode, RefreshMode::Full);
        // Color stays color; the overlay is gray on top of it.
        assert_eq!(frames[1].pixels, vec![0xFF0000, 0x404040]);
        assert_eq!(frames[1].to_rgb8(), vec![255, 0, 0, 0x40, 0x40, 0x40]);
        assert_eq!(frames[1].mode, RefreshMode::Partial);
    }

    #[test]
    fn desktop_layout_pointer_events_pass_through_and_coalesce() {
        let got = feed(&[
            (PointerEvent::Hover { x: 1, y: 1 }, 0),
            (PointerEvent::Hover { x: 5, y: 9 }, 5),
            (
                PointerEvent::Wheel {
                    x: 10,
                    y: 20,
                    dy: 12,
                },
                10,
            ),
            (
                PointerEvent::Wheel {
                    x: 10,
                    y: 21,
                    dy: 30,
                },
                12,
            ),
            (PointerEvent::Secondary { x: 7, y: 8 }, 20),
            (
                PointerEvent::DeskKey {
                    key: DeskKey::Char('2'),
                    mods: Mods::CMD,
                },
                30,
            ),
        ]);
        assert_eq!(
            got,
            vec![
                // Only the newest hover survives; the two wheel deltas add up.
                UiEvent::Hover { x: 5, y: 9 },
                UiEvent::Scroll {
                    x: 10,
                    y: 20,
                    dy: 42
                },
                UiEvent::ContextClick { x: 7, y: 8 },
                UiEvent::Key {
                    key: DeskKey::Char('2'),
                    mods: Mods::CMD
                },
            ]
        );
    }

    #[test]
    fn typed_text_passes_through_in_order() {
        // An input method's commit ("é" from a dead key, then a CJK word)
        // arrives one character at a time, in order, and is never merged.
        let got = feed(&[
            (PointerEvent::Text('\u{e9}'), 0),
            (PointerEvent::Text('\u{65e5}'), 1),
            (PointerEvent::Text('\u{672c}'), 2),
        ]);
        assert_eq!(
            got,
            vec![
                UiEvent::Text { ch: '\u{e9}' },
                UiEvent::Text { ch: '\u{65e5}' },
                UiEvent::Text { ch: '\u{672c}' },
            ]
        );
    }

    #[test]
    fn desk_keys_page_the_way_the_remote_does() {
        assert_eq!(DeskKey::Down.page_direction(), Some(true));
        assert_eq!(DeskKey::Space.page_direction(), Some(true));
        assert_eq!(DeskKey::Up.page_direction(), Some(false));
        assert_eq!(DeskKey::PageUp.page_direction(), Some(false));
        assert_eq!(DeskKey::Enter.page_direction(), None);
    }
}
