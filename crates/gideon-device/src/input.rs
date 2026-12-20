//! Touch input abstraction.
//!
//! [`InputSource`] is the blocking event stream the UI consumes. Backends:
//!
//! * [`FakeInput`] — scripted events for tests.
//! * `KoboTouch` (feature `kobo`, Linux) — evdev touch screen reader, see
//!   [`crate::kobo_input`].
//!
//! [`TouchTransform`] maps raw touch-panel coordinates to screen
//! coordinates: most Kobo panels are mounted rotated/mirrored relative to
//! the framebuffer.

use std::str::FromStr;

/// A user-interface event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiEvent {
    /// A finger tapped the screen at (x, y) in screen coordinates.
    Tap { x: u32, y: u32 },
    /// Physical page-forward button (Kobo Libra family: code 194, RPgFwd).
    /// These live on the device bezel, so the reader swaps them at 180° (held
    /// upside down, the two keys have physically traded places).
    PageForward,
    /// Physical page-back button (Kobo Libra family: code 193, RPgBack).
    PageBack,
    /// Next-page from a **Bluetooth remote**. Orientation-independent: a remote
    /// is a separate object in your hand, so rotating the device must NOT change
    /// which button turns forward (unlike the bezel buttons above).
    RemoteNext,
    /// Previous-page from a Bluetooth remote (orientation-independent).
    RemotePrev,
    /// A drag from (x0, y0) to (x1, y1) in screen coordinates — emitted on
    /// finger release when the travel exceeds the tap slop. Edge slides
    /// adjust the frontlight in the reader.
    Swipe { x0: u32, y0: u32, x1: u32, y1: u32 },
    /// The same drag, reported **while the finger is still down**: from its
    /// start (x0, y0) to where it is right now (x1, y1). A control that is
    /// being scrubbed — the quick-settings sliders — follows the finger with
    /// these and lands on the exact value from the closing [`UiEvent::Swipe`].
    /// Everything else ignores them, which is why they are a separate variant
    /// and not a `Swipe` with an "in flight" flag: no existing swipe handler
    /// can fire early by accident.
    ///
    /// These coalesce in the queue (see `kobo_input`): a slow repaint can
    /// never make the UI chase a stale finger position, it only makes the
    /// drag update less often.
    Drag { x0: u32, y0: u32, x1: u32, y1: u32 },
    /// A press held in place (≥600 ms without travel) — context actions,
    /// e.g. a library book's chapter list.
    LongPress { x: u32, y: u32 },
    /// The same press, reported **while the finger is still down**, once it
    /// has been held in place for the long-press time. What follows is the
    /// usual stream: `Drag`s if the finger then moves, and on lift either a
    /// `Swipe` (it moved) or a `LongPress` (it did not). The book reader
    /// uses it to start a text selection that a drag then extends, the way
    /// a Kindle does; everything else ignores it and keeps acting on the
    /// `LongPress` at lift.
    Hold { x: u32, y: u32 },
    /// The user asked the device to sleep: power button pressed or the
    /// magnetic sleep cover closed (KOReader: KEY_POWER=116 press, sleep
    /// cover codes 59/35 press). Waking is *not* an event: the suspend call
    /// blocks until wakeup, and the key that woke the device is consumed by
    /// the input drain that follows it.
    Sleep,
    /// The accelerometer reported a new physical orientation: an *absolute*
    /// reading rotation in degrees clockwise (0/90/180/270). Emitted by the
    /// Kobo gyro (KOReader's `EV_MSC`/`MSC_RAW` gsensor codes). The UI only
    /// acts on it when the orientation is unlocked ("auto"); a locked
    /// orientation ignores it. Face-up / face-down report no rotation.
    Rotate { rotation: u32 },
    /// The display changed size (the desktop window was resized, or moved
    /// to a screen with a different scale factor): the UI resizes the
    /// display to `width` x `height` and lays itself out again. Never sent
    /// on a Kobo, whose panel is fixed.
    Resize { width: u32, height: u32 },
    /// Desktop only: macOS switched between light and dark appearance (and
    /// once when the window opens). Never sent on a Kobo.
    Appearance { dark: bool },
    /// Desktop layout only: the mouse moved with no button held, to (x, y).
    /// Drives hover highlights. Never sent on a Kobo (a finger cannot hover),
    /// and only the newest of several pending ones is kept.
    Hover { x: u32, y: u32 },
    /// Desktop layout only: a secondary click (right button, two-finger
    /// click, or Control-click) at (x, y) — what a long press is on the
    /// Kobo: the item's context actions.
    ContextClick { x: u32, y: u32 },
    /// Desktop layout only: the scroll wheel or a two-finger trackpad
    /// scroll over (x, y). `dy` is in screen pixels; positive moves the
    /// view down the list (reveals what is below). Pending scrolls add up.
    Scroll { x: u32, y: u32, dy: i32 },
    /// Desktop layout only: a key on the Mac keyboard, with its modifiers.
    /// The Kobo-layout desktop window still sends arrows and page keys as
    /// Bluetooth-remote turns instead.
    Key { key: DeskKey, mods: Mods },
    /// Desktop layout only: one character of text to type into the focused
    /// field — what an input method committed (an accent from a dead key,
    /// a CJK conversion), or a key whose text is more than one character.
    /// A plain key's character arrives as a [`DeskKey::Char`], because it
    /// is also a shortcut where no field has the keyboard.
    Text { ch: char },
    /// Desktop layout only: files dropped on the window were copied into
    /// the library, `manga` CBZs and `books` EPUBs or PDFs. The window does
    /// the copying (off the UI thread); the app shows what arrived.
    Imported { manga: u32, books: u32 },
}

/// A key on a desktop keyboard ([`UiEvent::Key`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeskKey {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Escape,
    Tab,
    Backspace,
    /// The forward delete key (fn-Backspace on a laptop).
    Delete,
    Space,
    PageUp,
    PageDown,
    Home,
    End,
    /// A printable key, as the character it types (lower case for letters;
    /// Shift is in [`Mods`]).
    Char(char),
}

impl DeskKey {
    /// The page turn this key stands for where a list or a reader pages:
    /// `Some(true)` forward, `Some(false)` back — the same directions the
    /// Bluetooth-remote table gives these keys.
    pub fn page_direction(self) -> Option<bool> {
        match self {
            DeskKey::Right | DeskKey::Down | DeskKey::PageDown | DeskKey::Space => Some(true),
            DeskKey::Left | DeskKey::Up | DeskKey::PageUp => Some(false),
            _ => None,
        }
    }
}

/// Modifier keys held with a [`DeskKey`]. `cmd` is the Mac's Command key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    pub cmd: bool,
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

impl Mods {
    /// No modifiers.
    pub const NONE: Mods = Mods {
        cmd: false,
        shift: false,
        alt: false,
        ctrl: false,
    };
    /// Command alone.
    pub const CMD: Mods = Mods {
        cmd: true,
        shift: false,
        alt: false,
        ctrl: false,
    };
}

/// A blocking source of UI events.
pub trait InputSource {
    /// Block until the next event arrives.
    fn next_event(&mut self) -> crate::Result<UiEvent>;

    /// Wait up to `timeout` for the next event: `Some(event)` if one arrived,
    /// `None` on timeout. Lets a caller poll for input while doing something
    /// else (e.g. show a cancellable "Connecting to Wi-Fi…" status without
    /// blocking the whole screen). Default: sleep the timeout and report no
    /// event — only the real hardware backend can poll mid-wait.
    fn poll_event(&mut self, timeout: std::time::Duration) -> crate::Result<Option<UiEvent>> {
        std::thread::sleep(timeout);
        Ok(None)
    }

    /// Drop any events that queued up while the UI was busy (e.g. taps made
    /// during a long download) so they don't fire stale actions. Default:
    /// no-op — test inputs replay their script unaffected.
    fn discard_queued(&mut self) {}

    /// Like [`Self::discard_queued`], but sleep requests survive the drain:
    /// taps made during a long download are stale, a sleep cover closed
    /// during it is not — the device must still go to sleep afterwards.
    /// Default: same as `discard_queued`.
    fn discard_taps(&mut self) {
        self.discard_queued();
    }

    /// Re-open the underlying devices after a suspend/resume cycle:
    /// kernels can re-register input nodes across suspend, leaving old
    /// fds dead. Default: no-op (fakes have nothing to reopen).
    fn refresh_devices(&mut self) {}

    /// Re-arm the accelerometer to the device's *current* physical
    /// orientation, returning the rotation to apply right now (if known).
    /// Called when auto-rotation is switched on, so the screen snaps to how
    /// the device is held instead of waiting for the next physical move.
    /// Default: `None` (fakes and headless have no accelerometer).
    fn resync_orientation(&mut self) -> Option<UiEvent> {
        None
    }

    /// Whether a Bluetooth page-turn remote is currently connected (its evdev
    /// node is open). Drives the Home bar's Bluetooth indicator. Default:
    /// `false` — fakes and headless have nothing paired.
    fn bluetooth_connected(&self) -> bool {
        false
    }
}

/// Test input source: replays a fixed list of events, then errors.
pub struct FakeInput {
    events: std::vec::IntoIter<UiEvent>,
    /// How often `refresh_devices` ran (the post-wake reopen), for tests.
    pub refreshes: usize,
    /// How often `discard_taps` ran (the post-slow-turn input flush), for
    /// tests.
    pub discard_taps_calls: usize,
    /// How often `discard_queued` ran (e.g. the reader-exit input flush), for
    /// tests. The script is left intact (fakes replay deterministically); only
    /// the count is recorded.
    pub discard_queued_calls: usize,
    /// What `resync_orientation` should report — the orientation the device
    /// is "held at" when auto-rotation re-arms (e.g. on wake). `None` mimics
    /// hardware that hasn't seen the accelerometer yet.
    pub resync: Option<u32>,
    /// What `bluetooth_connected` should report (a paired remote present).
    pub bluetooth: bool,
    /// How many `poll_event` calls report a timeout (no event) before the
    /// script continues. Lets tests exercise idle-timeout behavior.
    pub idle_timeouts: usize,
    /// How many `poll_event` calls report a timeout AFTER the script runs
    /// out, before it errors. Lets tests exercise what happens when input
    /// stops (an idle wait following the last event).
    pub idle_after: usize,
}

impl FakeInput {
    pub fn new(events: Vec<UiEvent>) -> Self {
        Self {
            events: events.into_iter(),
            refreshes: 0,
            discard_taps_calls: 0,
            discard_queued_calls: 0,
            resync: None,
            bluetooth: false,
            idle_timeouts: 0,
            idle_after: 0,
        }
    }

    /// Once the script is exhausted, make the next `count` calls to
    /// `poll_event` time out (report no event) before it errors — simulates
    /// the user stopping after the last scripted event.
    pub fn with_idle_after(mut self, count: usize) -> Self {
        self.idle_after = count;
        self
    }

    /// Make the first `count` calls to `poll_event` time out (report no
    /// event) before the script resumes — simulates an idle user.
    pub fn with_idle_timeouts(mut self, count: usize) -> Self {
        self.idle_timeouts = count;
        self
    }

    /// Make `resync_orientation` report `rotation` (degrees) — the device is
    /// held at that orientation when auto-rotation re-arms.
    pub fn with_resync(mut self, rotation: u32) -> Self {
        self.resync = Some(rotation);
        self
    }

    /// Report a Bluetooth remote as connected (for the Home indicator).
    pub fn with_bluetooth(mut self, connected: bool) -> Self {
        self.bluetooth = connected;
        self
    }
}

impl InputSource for FakeInput {
    fn next_event(&mut self) -> crate::Result<UiEvent> {
        self.events
            .next()
            .ok_or_else(|| crate::Error::Display("fake input exhausted".to_string()))
    }

    fn poll_event(&mut self, _timeout: std::time::Duration) -> crate::Result<Option<UiEvent>> {
        // Scripted timeouts first (idle simulation), then replay the script
        // without sleeping. An exhausted script errors like `next_event` —
        // otherwise a poll loop in the code under test would spin forever.
        if self.idle_timeouts > 0 {
            self.idle_timeouts -= 1;
            return Ok(None);
        }
        match self.events.next() {
            Some(event) => Ok(Some(event)),
            None if self.idle_after > 0 => {
                self.idle_after -= 1;
                Ok(None)
            }
            None => Err(crate::Error::Display("fake input exhausted".to_string())),
        }
    }

    fn refresh_devices(&mut self) {
        self.refreshes += 1;
    }

    fn discard_taps(&mut self) {
        self.discard_taps_calls += 1;
    }

    fn discard_queued(&mut self) {
        // Count it but keep the scripted events, so tests replay deterministically
        // (real hardware drains its fds here).
        self.discard_queued_calls += 1;
    }

    fn resync_orientation(&mut self) -> Option<UiEvent> {
        self.resync.map(|rotation| UiEvent::Rotate { rotation })
    }

    fn bluetooth_connected(&self) -> bool {
        self.bluetooth
    }
}

/// How raw touch-panel coordinates map onto the screen.
///
/// Mirrors apply to the *raw* axes first, then `SwapXY` exchanges them. The
/// common Kobo mounting is [`TouchTransform::SwapXYMirrorX`]:
/// `screen_x = raw_y`, `screen_y = max_x - raw_x`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TouchTransform {
    Identity,
    SwapXY,
    MirrorX,
    MirrorY,
    SwapXYMirrorX,
    /// KOReader's base Kobo mapping (touch_mirrored_x after swap):
    /// screen_x = max - raw_y, screen_y = raw_x.
    #[default]
    SwapXYMirrorY,
    MirrorBoth,
    SwapXYMirrorBoth,
}

/// Scale `v` from `0..=max` to `0..=out - 1`.
fn scale(v: u32, max: u32, out: u32) -> u32 {
    if max == 0 || out == 0 {
        return 0;
    }
    ((v.min(max) as u64 * (out as u64 - 1) + (max as u64 / 2)) / max as u64) as u32
}

impl TouchTransform {
    /// Map a raw panel coordinate to screen coordinates. `max_x`/`max_y`
    /// are the raw axis maxima reported by the device; the result is scaled
    /// to `screen_w`/`screen_h`.
    pub fn apply(
        self,
        raw_x: u32,
        raw_y: u32,
        max_x: u32,
        max_y: u32,
        screen_w: u32,
        screen_h: u32,
    ) -> (u32, u32) {
        use TouchTransform::*;
        let (mx, my) = match self {
            Identity | SwapXY => (raw_x, raw_y),
            MirrorX | SwapXYMirrorX => (max_x.saturating_sub(raw_x.min(max_x)), raw_y),
            MirrorY | SwapXYMirrorY => (raw_x, max_y.saturating_sub(raw_y.min(max_y))),
            MirrorBoth | SwapXYMirrorBoth => (
                max_x.saturating_sub(raw_x.min(max_x)),
                max_y.saturating_sub(raw_y.min(max_y)),
            ),
        };
        if self.swaps() {
            // Raw Y becomes screen X; raw X becomes screen Y.
            (scale(my, max_y, screen_w), scale(mx, max_x, screen_h))
        } else {
            (scale(mx, max_x, screen_w), scale(my, max_y, screen_h))
        }
    }

    fn swaps(self) -> bool {
        matches!(
            self,
            TouchTransform::SwapXY
                | TouchTransform::SwapXYMirrorX
                | TouchTransform::SwapXYMirrorY
                | TouchTransform::SwapXYMirrorBoth
        )
    }

    /// Decompose into the (swap, mirror_x, mirror_y) algebra: mirrors apply
    /// to the raw axes first, then `swap` exchanges them (see [`Self::apply`]).
    fn decompose(self) -> (bool, bool, bool) {
        use TouchTransform::*;
        match self {
            Identity => (false, false, false),
            SwapXY => (true, false, false),
            MirrorX => (false, true, false),
            MirrorY => (false, false, true),
            SwapXYMirrorX => (true, true, false),
            SwapXYMirrorY => (true, false, true),
            MirrorBoth => (false, true, true),
            SwapXYMirrorBoth => (true, true, true),
        }
    }

    fn compose(swap: bool, mirror_x: bool, mirror_y: bool) -> Self {
        use TouchTransform::*;
        match (swap, mirror_x, mirror_y) {
            (false, false, false) => Identity,
            (true, false, false) => SwapXY,
            (false, true, false) => MirrorX,
            (false, false, true) => MirrorY,
            (true, true, false) => SwapXYMirrorX,
            (true, false, true) => SwapXYMirrorY,
            (false, true, true) => MirrorBoth,
            (true, true, true) => SwapXYMirrorBoth,
        }
    }

    /// Compose `quarter_turns` extra *clockwise* quarter-turn rotations onto
    /// this transform: the result maps raw panel coordinates to a screen
    /// whose content is rotated `quarter_turns × 90°` CW relative to what
    /// `self` targets (e.g. when the kernel refused the upright rotation
    /// and the framebuffer settled elsewhere).
    ///
    /// A CW quarter turn sends screen `(x, y)` to `(max_y - y, x)`; in the
    /// (swap, mirror) algebra that is "mirror the new screen-x source, then
    /// swap": a swapped transform un-swaps with mirror_x flipped, an
    /// un-swapped one swaps with mirror_y flipped.
    pub fn rotated_quarter_turns(self, quarter_turns: u32) -> TouchTransform {
        let (mut swap, mut mirror_x, mut mirror_y) = self.decompose();
        for _ in 0..(quarter_turns % 4) {
            if swap {
                swap = false;
                mirror_x = !mirror_x;
            } else {
                swap = true;
                mirror_y = !mirror_y;
            }
        }
        Self::compose(swap, mirror_x, mirror_y)
    }

    /// Read the transform from `GIDEON_TOUCH_TRANSFORM`, falling back to
    /// the per-device default for the Kobo `PRODUCT` codename (set by the
    /// stock system and inherited by our launcher), then the generic
    /// default.
    pub fn from_env() -> Self {
        if let Some(transform) = std::env::var("GIDEON_TOUCH_TRANSFORM")
            .ok()
            .and_then(|raw| raw.parse().ok())
        {
            return transform;
        }
        Self::default_for_product(std::env::var("PRODUCT").ok().as_deref())
    }

    /// Per-device defaults, taken from KOReader's Kobo device table
    /// (`touch_mirrored_x/y` per codename; Kobo panels report swapped axes).
    pub fn default_for_product(product: Option<&str>) -> Self {
        match product.map(|p| p.trim().to_ascii_lowercase()).as_deref() {
            // KOReader mirrors AFTER the axis swap; our variants mirror the
            // raw axes BEFORE swapping. Their monza mapping (mirrored_y):
            // screen_x = raw_y, screen_y = max - raw_x == our SwapXYMirrorX.
            Some("monza") | Some("monzakobo") | Some("monzatolino") => {
                TouchTransform::SwapXYMirrorX
            }
            // Clara BW / Clara Colour and the rest of the spa* family
            // (incl. Tolino variants): KOReader's base mapping (mirrored_x):
            // screen_x = max - raw_y == our SwapXYMirrorY.
            Some(p) if p.starts_with("spa") => TouchTransform::SwapXYMirrorY,
            _ => TouchTransform::default(),
        }
    }
}

impl FromStr for TouchTransform {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let normalized: String = raw
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        match normalized.as_str() {
            "identity" => Ok(Self::Identity),
            "swapxy" => Ok(Self::SwapXY),
            "mirrorx" => Ok(Self::MirrorX),
            "mirrory" => Ok(Self::MirrorY),
            "swapxymirrorx" => Ok(Self::SwapXYMirrorX),
            "swapxymirrory" => Ok(Self::SwapXYMirrorY),
            "mirrorboth" => Ok(Self::MirrorBoth),
            "swapxymirrorboth" => Ok(Self::SwapXYMirrorBoth),
            other => Err(format!("unknown touch transform '{other}'")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_input_replays_then_errors() {
        let mut input = FakeInput::new(vec![
            UiEvent::Tap { x: 1, y: 2 },
            UiEvent::Tap { x: 3, y: 4 },
        ]);
        assert_eq!(input.next_event().unwrap(), UiEvent::Tap { x: 1, y: 2 });
        assert_eq!(input.next_event().unwrap(), UiEvent::Tap { x: 3, y: 4 });
        assert!(input.next_event().is_err());
    }

    #[test]
    fn poll_event_replays_timeouts_then_events_then_errors() {
        // Scripted idle timeouts surface first (no event), then the script,
        // and an exhausted script errors like `next_event` — a poll loop in
        // code under test must terminate, not spin on `None` forever.
        let mut input = FakeInput::new(vec![UiEvent::Tap { x: 5, y: 6 }]).with_idle_timeouts(1);
        let t = std::time::Duration::from_millis(10);
        assert_eq!(input.poll_event(t).unwrap(), None);
        assert_eq!(
            input.poll_event(t).unwrap(),
            Some(UiEvent::Tap { x: 5, y: 6 })
        );
        assert!(input.poll_event(t).is_err());
    }

    // Raw panel: 0..=1000 both axes. Screen: 101x201 so scaled coordinates
    // are exact (raw/10 and raw/5).
    const MAX: u32 = 1000;
    const W: u32 = 101;
    const H: u32 = 201;

    fn apply(t: TouchTransform, x: u32, y: u32) -> (u32, u32) {
        t.apply(x, y, MAX, MAX, W, H)
    }

    #[test]
    fn identity_scales_axes() {
        assert_eq!(apply(TouchTransform::Identity, 0, 0), (0, 0));
        assert_eq!(apply(TouchTransform::Identity, 1000, 1000), (100, 200));
        assert_eq!(apply(TouchTransform::Identity, 500, 250), (50, 50));
    }

    #[test]
    fn swap_xy_exchanges_axes() {
        // raw (1000, 0): raw_y → screen x, raw_x → screen y.
        assert_eq!(apply(TouchTransform::SwapXY, 1000, 0), (0, 200));
        assert_eq!(apply(TouchTransform::SwapXY, 250, 500), (50, 50));
    }

    #[test]
    fn mirror_x_flips_horizontal() {
        assert_eq!(apply(TouchTransform::MirrorX, 0, 0), (100, 0));
        assert_eq!(apply(TouchTransform::MirrorX, 1000, 1000), (0, 200));
        assert_eq!(apply(TouchTransform::MirrorX, 250, 500), (75, 100));
    }

    #[test]
    fn mirror_y_flips_vertical() {
        assert_eq!(apply(TouchTransform::MirrorY, 0, 0), (0, 200));
        assert_eq!(apply(TouchTransform::MirrorY, 1000, 1000), (100, 0));
        assert_eq!(apply(TouchTransform::MirrorY, 500, 250), (50, 150));
    }

    #[test]
    fn mirror_both_flips_both() {
        assert_eq!(apply(TouchTransform::MirrorBoth, 0, 0), (100, 200));
        assert_eq!(apply(TouchTransform::MirrorBoth, 1000, 1000), (0, 0));
        assert_eq!(apply(TouchTransform::MirrorBoth, 250, 250), (75, 150));
    }

    #[test]
    fn swap_xy_mirror_x_matches_kobo_mounting() {
        // screen_x = raw_y, screen_y = max_x - raw_x.
        assert_eq!(apply(TouchTransform::SwapXYMirrorX, 0, 0), (0, 200));
        assert_eq!(apply(TouchTransform::SwapXYMirrorX, 1000, 1000), (100, 0));
        assert_eq!(apply(TouchTransform::SwapXYMirrorX, 250, 500), (50, 150));
    }

    #[test]
    fn swap_xy_mirror_y() {
        // screen_x = max_y - raw_y, screen_y = raw_x.
        assert_eq!(apply(TouchTransform::SwapXYMirrorY, 0, 0), (100, 0));
        assert_eq!(apply(TouchTransform::SwapXYMirrorY, 1000, 1000), (0, 200));
        assert_eq!(apply(TouchTransform::SwapXYMirrorY, 500, 250), (75, 100));
    }

    #[test]
    fn swap_xy_mirror_both() {
        // screen_x = max_y - raw_y, screen_y = max_x - raw_x.
        assert_eq!(apply(TouchTransform::SwapXYMirrorBoth, 0, 0), (100, 200));
        assert_eq!(apply(TouchTransform::SwapXYMirrorBoth, 1000, 1000), (0, 0));
        assert_eq!(apply(TouchTransform::SwapXYMirrorBoth, 250, 500), (50, 150));
    }

    #[test]
    fn degenerate_ranges_do_not_panic() {
        let t = TouchTransform::Identity;
        assert_eq!(t.apply(5, 5, 0, 0, 100, 100), (0, 0));
        assert_eq!(t.apply(5000, 5000, 100, 100, 100, 100), (99, 99));
        assert_eq!(t.apply(5, 5, 100, 100, 0, 0), (0, 0));
    }

    #[test]
    fn parses_from_str() {
        assert_eq!(
            "identity".parse::<TouchTransform>().unwrap(),
            TouchTransform::Identity
        );
        assert_eq!(
            "swap_xy_mirror_x".parse::<TouchTransform>().unwrap(),
            TouchTransform::SwapXYMirrorX
        );
        assert_eq!(
            "SwapXYMirrorBoth".parse::<TouchTransform>().unwrap(),
            TouchTransform::SwapXYMirrorBoth
        );
        assert_eq!(
            "mirror-both".parse::<TouchTransform>().unwrap(),
            TouchTransform::MirrorBoth
        );
        assert!("bogus".parse::<TouchTransform>().is_err());
        assert_eq!(TouchTransform::default(), TouchTransform::SwapXYMirrorY);
    }

    #[test]
    fn product_codename_selects_device_transform() {
        assert_eq!(
            TouchTransform::default_for_product(Some("monza")),
            TouchTransform::SwapXYMirrorX
        );
        assert_eq!(
            TouchTransform::default_for_product(Some(" MonzaKobo ")),
            TouchTransform::SwapXYMirrorX
        );
        // Any spa* codename (Clara family, incl. Tolino variants).
        assert_eq!(
            TouchTransform::default_for_product(Some("spaBW")),
            TouchTransform::SwapXYMirrorY
        );
        assert_eq!(
            TouchTransform::default_for_product(Some("spaColour")),
            TouchTransform::SwapXYMirrorY
        );
        assert_eq!(
            TouchTransform::default_for_product(Some(" spaTolinoBW ")),
            TouchTransform::SwapXYMirrorY
        );
        assert_eq!(
            TouchTransform::default_for_product(Some("frost")),
            TouchTransform::default()
        );
        assert_eq!(
            TouchTransform::default_for_product(None),
            TouchTransform::default()
        );
    }

    /// Rotate a screen point one quarter turn clockwise on a square screen
    /// of side `side`: (x, y) -> (side - 1 - y, x).
    fn rotate_point_cw(p: (u32, u32), side: u32) -> (u32, u32) {
        (side - 1 - p.1, p.0)
    }

    // Square geometry so screen dimensions survive rotation unchanged and
    // the scaled mapping is exact (raw 0..=1000 onto 101 px = raw/10).
    const SQ: u32 = 101;

    fn apply_sq(t: TouchTransform, x: u32, y: u32) -> (u32, u32) {
        t.apply(x, y, MAX, MAX, SQ, SQ)
    }

    #[test]
    fn rotated_quarter_turns_composes_with_apply() {
        // For every transform, every delta and a few sample points:
        // rotated transform == rotate the output of the original.
        let all = [
            TouchTransform::Identity,
            TouchTransform::SwapXY,
            TouchTransform::MirrorX,
            TouchTransform::MirrorY,
            TouchTransform::SwapXYMirrorX,
            TouchTransform::SwapXYMirrorY,
            TouchTransform::MirrorBoth,
            TouchTransform::SwapXYMirrorBoth,
        ];
        let samples = [(0, 0), (1000, 0), (0, 1000), (250, 500), (730, 90)];
        for t in all {
            for delta in 0..4u32 {
                for (rx, ry) in samples {
                    let mut expected = apply_sq(t, rx, ry);
                    for _ in 0..delta {
                        expected = rotate_point_cw(expected, SQ);
                    }
                    assert_eq!(
                        apply_sq(t.rotated_quarter_turns(delta), rx, ry),
                        expected,
                        "{t:?} rotated by {delta} quarter turns at raw ({rx}, {ry})"
                    );
                }
            }
        }
    }

    #[test]
    fn delta_zero_is_identity_composition() {
        assert_eq!(
            TouchTransform::SwapXYMirrorX.rotated_quarter_turns(0),
            TouchTransform::SwapXYMirrorX
        );
        // raw (250, 500) on monza: screen (50, 75) on the square screen.
        assert_eq!(apply_sq(TouchTransform::SwapXYMirrorX, 250, 500), (50, 75));
    }

    #[test]
    fn delta_one_maps_one_quarter_turn_clockwise() {
        // Identity + 1 CW turn: (x, y) -> (max_y - y, x) == SwapXYMirrorY.
        assert_eq!(
            TouchTransform::Identity.rotated_quarter_turns(1),
            TouchTransform::SwapXYMirrorY
        );
        let t = TouchTransform::Identity.rotated_quarter_turns(1);
        assert_eq!(apply_sq(t, 0, 0), (100, 0));
        assert_eq!(apply_sq(t, 1000, 0), (100, 100));
        assert_eq!(apply_sq(t, 250, 500), (50, 25));
    }

    #[test]
    fn delta_two_maps_a_half_turn() {
        // Identity + 180°: (x, y) -> (max - x, max - y) == MirrorBoth.
        assert_eq!(
            TouchTransform::Identity.rotated_quarter_turns(2),
            TouchTransform::MirrorBoth
        );
        let t = TouchTransform::Identity.rotated_quarter_turns(2);
        assert_eq!(apply_sq(t, 0, 0), (100, 100));
        assert_eq!(apply_sq(t, 1000, 0), (0, 100));
        assert_eq!(apply_sq(t, 250, 500), (75, 50));
    }

    #[test]
    fn delta_three_maps_one_quarter_turn_counterclockwise() {
        // Identity + 270° CW (= 90° CCW): (x, y) -> (y, max_x - x).
        assert_eq!(
            TouchTransform::Identity.rotated_quarter_turns(3),
            TouchTransform::SwapXYMirrorX
        );
        let t = TouchTransform::Identity.rotated_quarter_turns(3);
        assert_eq!(apply_sq(t, 0, 0), (0, 100));
        assert_eq!(apply_sq(t, 1000, 0), (0, 0));
        assert_eq!(apply_sq(t, 250, 500), (50, 75));
    }

    #[test]
    fn four_quarter_turns_round_trip() {
        for t in [
            TouchTransform::Identity,
            TouchTransform::SwapXYMirrorX,
            TouchTransform::MirrorBoth,
        ] {
            assert_eq!(t.rotated_quarter_turns(4), t);
            assert_eq!(
                t.rotated_quarter_turns(1).rotated_quarter_turns(3),
                t,
                "1 + 3 quarter turns must cancel for {t:?}"
            );
        }
    }
}
