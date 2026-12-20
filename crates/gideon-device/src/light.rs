//! Kobo frontlight control: brightness and warmth ("night light").
//!
//! Paths and semantics from KOReader's Kobo device table for the Libra
//! Colour (`monza`, `frontend/device/kobo/device.lua` + `sysfs_light.lua`):
//!
//! * Brightness: write the percent (0–100) straight to
//!   `/sys/class/backlight/mxc_msp430.0/brightness`.
//! * Warmth: `/sys/class/backlight/lm3630a_led/color` on a native 0–10
//!   scale that is **inverted** (`nl_inverted`): 10 is cold, 0 is fully
//!   warm. Percent warmth is scaled to native and flipped before writing.
//!
//! Writes are best-effort: a missing node (different model, dev machine)
//! logs and carries on — light control must never crash the reader.
//! Everything is rooted at a configurable directory for tests.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Brightness/warmth control, abstract so the UI can be tested with a fake.
pub trait LightControl {
    /// Current brightness percent (0–100).
    fn brightness(&self) -> u8;
    /// Set brightness percent (clamped to 0–100).
    fn set_brightness(&mut self, percent: u8);
    /// Current warmth percent (0–100).
    fn warmth(&self) -> u8;
    /// Set warmth percent (clamped to 0–100).
    fn set_warmth(&mut self, percent: u8);

    /// Re-push the current levels to the hardware. The kernel powers the
    /// frontlight controller down across suspend (`gSleep_Mode_Suspend`),
    /// so waking up must write the levels again — KOReader does the same
    /// in `afterResume`.
    fn reapply(&mut self) {
        let (b, w) = (self.brightness(), self.warmth());
        self.set_brightness(b);
        self.set_warmth(w);
    }

    /// Input on the lamp has stopped (the finger lifted): put the final
    /// level on the hardware now and persist it. Default: nothing to do —
    /// a control that writes through on every set is always settled.
    fn settle(&mut self) {}

    /// Time has passed with no input: do any hardware write or settle that
    /// has come due. The UI calls this whenever its input wait returns.
    fn tick(&mut self) {}

    /// How long until [`Self::tick`] has something to do, or `None` when
    /// nothing is pending. The UI waits for input no longer than this, so
    /// the last level of a burst reaches the lamp without another event.
    fn due_in(&self) -> Option<Duration> {
        None
    }
}

/// Where [`CoalescedLight`] gets the time: the real clock on the device, a
/// hand-cranked one in tests.
pub trait Clock {
    fn now(&self) -> Instant;
}

/// The wall clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// At most one hardware write per channel per this interval while a level
/// is being dragged or tapped. The lamp IS the preview, so this is a
/// throttle (leading edge, then the latest value every interval), not a
/// trailing debounce that would leave the light still until the finger
/// stopped.
pub const LIGHT_WRITE_INTERVAL: Duration = Duration::from_millis(100);

/// Input counts as stopped after this long without a new level (repeated
/// taps have no lift that ends them): the final level is written and the
/// levels are persisted.
pub const LIGHT_SETTLE_AFTER: Duration = Duration::from_millis(250);

/// One lamp channel's coalescing state.
#[derive(Default)]
struct Channel {
    /// The level the UI asked for last (what the slider shows).
    value: u8,
    /// When the hardware was last written for this channel.
    last_write: Option<Instant>,
}

/// A [`LightControl`] that coalesces a stream of level changes into a
/// bounded number of hardware writes and a single settings save.
///
/// The UI side (`brightness()` / `warmth()`) moves on every set, so a
/// slider redraws per increment. The hardware gets the first value of a
/// burst at once, then the newest value at most every
/// [`LIGHT_WRITE_INTERVAL`] per channel — intermediate values are dropped —
/// and always the final value when input stops: on [`LightControl::settle`]
/// (touch-up) or after [`LIGHT_SETTLE_AFTER`] without a new level (driven by
/// [`LightControl::tick`]). Settling also calls `on_settle` with both
/// levels, once, if they differ from what was last persisted.
pub struct CoalescedLight<L: LightControl> {
    inner: L,
    clock: Box<dyn Clock>,
    on_settle: Box<dyn FnMut(u8, u8)>,
    brightness: Channel,
    warmth: Channel,
    /// When the last level arrived, while a burst is unsettled.
    last_input: Option<Instant>,
    /// The levels `on_settle` last saw (initially the starting levels).
    persisted: (u8, u8),
}

impl<L: LightControl> CoalescedLight<L> {
    /// Wrap `inner`, whose current levels are taken as already on the
    /// hardware and already persisted.
    pub fn new(inner: L, clock: Box<dyn Clock>, on_settle: Box<dyn FnMut(u8, u8)>) -> Self {
        let (b, w) = (inner.brightness(), inner.warmth());
        Self {
            inner,
            clock,
            on_settle,
            brightness: Channel {
                value: b,
                last_write: None,
            },
            warmth: Channel {
                value: w,
                last_write: None,
            },
            last_input: None,
            persisted: (b, w),
        }
    }

    /// The wrapped control (tests read the hardware side through it).
    pub fn inner(&self) -> &L {
        &self.inner
    }

    /// Write each channel whose level differs from the hardware, if its
    /// throttle window is open (or unconditionally with `force`).
    fn pump(&mut self, now: Instant, force: bool) {
        let open = |c: &Channel| {
            force
                || c.last_write
                    .is_none_or(|t| now.saturating_duration_since(t) >= LIGHT_WRITE_INTERVAL)
        };
        if self.brightness.value != self.inner.brightness() && open(&self.brightness) {
            self.inner.set_brightness(self.brightness.value);
            self.brightness.last_write = Some(now);
        }
        if self.warmth.value != self.inner.warmth() && open(&self.warmth) {
            self.inner.set_warmth(self.warmth.value);
            self.warmth.last_write = Some(now);
        }
    }

    fn settle_at(&mut self, now: Instant) {
        self.pump(now, true);
        self.last_input = None;
        let levels = (self.brightness.value, self.warmth.value);
        if levels != self.persisted {
            self.persisted = levels;
            (self.on_settle)(levels.0, levels.1);
        }
    }
}

impl<L: LightControl> LightControl for CoalescedLight<L> {
    fn brightness(&self) -> u8 {
        self.brightness.value
    }

    fn set_brightness(&mut self, percent: u8) {
        let now = self.clock.now();
        self.brightness.value = percent.min(100);
        self.last_input = Some(now);
        self.pump(now, false);
    }

    fn warmth(&self) -> u8 {
        self.warmth.value
    }

    fn set_warmth(&mut self, percent: u8) {
        let now = self.clock.now();
        self.warmth.value = percent.min(100);
        self.last_input = Some(now);
        self.pump(now, false);
    }

    /// Wake: whatever was pending lands first, then both channels are
    /// rewritten unconditionally (the controller lost them in suspend).
    fn reapply(&mut self) {
        let now = self.clock.now();
        self.settle_at(now);
        self.inner.reapply();
        self.brightness.last_write = Some(now);
        self.warmth.last_write = Some(now);
    }

    fn settle(&mut self) {
        let now = self.clock.now();
        self.settle_at(now);
    }

    fn tick(&mut self) {
        let now = self.clock.now();
        self.pump(now, false);
        if self
            .last_input
            .is_some_and(|t| now.saturating_duration_since(t) >= LIGHT_SETTLE_AFTER)
        {
            self.settle_at(now);
        }
    }

    fn due_in(&self) -> Option<Duration> {
        let now = self.clock.now();
        let pending = |c: &Channel, hw: u8| {
            (c.value != hw).then(|| match c.last_write {
                Some(t) => LIGHT_WRITE_INTERVAL.saturating_sub(now.saturating_duration_since(t)),
                None => Duration::ZERO,
            })
        };
        [
            pending(&self.brightness, self.inner.brightness()),
            pending(&self.warmth, self.inner.warmth()),
            self.last_input
                .map(|t| LIGHT_SETTLE_AFTER.saturating_sub(now.saturating_duration_since(t))),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}

impl<L: LightControl> Drop for CoalescedLight<L> {
    /// Leaving mid-burst (exit, restart) still lands and saves the level.
    fn drop(&mut self) {
        self.settle();
    }
}

/// Brightness sysfs node (percent, written as-is).
const WHITE_PATH: &str = "sys/class/backlight/mxc_msp430.0/brightness";
/// Warmth mixer sysfs node (native scale, inverted).
const MIXER_PATH: &str = "sys/class/backlight/lm3630a_led/color";
/// Native warmth scale maximum (KOReader `nl_max` for monza).
const NL_MAX: u8 = 10;

/// The real frontlight, via sysfs.
pub struct KoboFrontlight {
    root: PathBuf,
    brightness: u8,
    warmth: u8,
}

impl KoboFrontlight {
    /// Rooted at `/`, with the given starting levels (not yet applied —
    /// call [`Self::apply`] to push them to the hardware).
    pub fn new(brightness: u8, warmth: u8) -> Self {
        Self::with_root("/", brightness, warmth)
    }

    /// Rooted at `root` (tests pass a tempdir laid out like `/`).
    pub fn with_root(root: impl Into<PathBuf>, brightness: u8, warmth: u8) -> Self {
        Self {
            root: root.into(),
            brightness: brightness.min(100),
            warmth: warmth.min(100),
        }
    }

    /// Push the current levels to the hardware (startup restore).
    pub fn apply(&mut self) {
        self.write_white();
        self.write_mixer();
    }

    fn write_white(&self) {
        write_sysfs(&self.root.join(WHITE_PATH), u32::from(self.brightness));
    }

    fn write_mixer(&self) {
        // Percent → native 0..=NL_MAX, then invert: the mixer's 0 is warm.
        let native = (u32::from(self.warmth) * u32::from(NL_MAX) + 50) / 100;
        write_sysfs(
            &self.root.join(MIXER_PATH),
            u32::from(NL_MAX) - native.min(u32::from(NL_MAX)),
        );
    }
}

impl LightControl for KoboFrontlight {
    fn brightness(&self) -> u8 {
        self.brightness
    }

    fn set_brightness(&mut self, percent: u8) {
        self.brightness = percent.min(100);
        self.write_white();
    }

    fn warmth(&self) -> u8 {
        self.warmth
    }

    fn set_warmth(&mut self, percent: u8) {
        self.warmth = percent.min(100);
        self.write_mixer();
    }
}

fn write_sysfs(path: &Path, value: u32) {
    if let Err(e) = std::fs::write(path, value.to_string()) {
        eprintln!(
            "gideon light: writing {value} to {} failed: {e}",
            path.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, KoboFrontlight) {
        let dir = tempfile::tempdir().unwrap();
        for p in [WHITE_PATH, MIXER_PATH] {
            let path = dir.path().join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "0").unwrap();
        }
        let light = KoboFrontlight::with_root(dir.path(), 20, 0);
        (dir, light)
    }

    fn read(dir: &tempfile::TempDir, p: &str) -> String {
        std::fs::read_to_string(dir.path().join(p)).unwrap()
    }

    #[test]
    fn brightness_writes_percent_directly() {
        let (dir, mut light) = fixture();
        light.set_brightness(42);
        assert_eq!(read(&dir, WHITE_PATH), "42");
        assert_eq!(light.brightness(), 42);

        light.set_brightness(200); // clamped
        assert_eq!(read(&dir, WHITE_PATH), "100");
    }

    #[test]
    fn warmth_is_scaled_to_native_and_inverted() {
        let (dir, mut light) = fixture();
        // 0% warm = native 0 = mixer 10 (cold end, nl_inverted).
        light.set_warmth(0);
        assert_eq!(read(&dir, MIXER_PATH), "10");
        // 100% warm = native 10 = mixer 0 (fully warm).
        light.set_warmth(100);
        assert_eq!(read(&dir, MIXER_PATH), "0");
        // 50% = native 5 = mixer 5.
        light.set_warmth(50);
        assert_eq!(read(&dir, MIXER_PATH), "5");
    }

    #[test]
    fn apply_restores_both_channels() {
        let (dir, _) = fixture();
        let mut light = KoboFrontlight::with_root(dir.path(), 33, 100);
        light.apply();
        assert_eq!(read(&dir, WHITE_PATH), "33");
        assert_eq!(read(&dir, MIXER_PATH), "0");
    }

    // --- coalescing ---

    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    /// Hand-cranked clock shared between a test and the coalescer.
    #[derive(Clone)]
    struct FakeClock(Rc<Cell<Instant>>);

    impl FakeClock {
        fn new() -> Self {
            Self(Rc::new(Cell::new(Instant::now())))
        }
        fn advance(&self, ms: u64) {
            self.0.set(self.0.get() + Duration::from_millis(ms));
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            self.0.get()
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Write {
        B(u8),
        W(u8),
    }

    /// Light backend recording every hardware write.
    struct Recorder {
        levels: (u8, u8),
        writes: Rc<RefCell<Vec<Write>>>,
    }

    impl LightControl for Recorder {
        fn brightness(&self) -> u8 {
            self.levels.0
        }
        fn set_brightness(&mut self, p: u8) {
            self.levels.0 = p;
            self.writes.borrow_mut().push(Write::B(p));
        }
        fn warmth(&self) -> u8 {
            self.levels.1
        }
        fn set_warmth(&mut self, p: u8) {
            self.levels.1 = p;
            self.writes.borrow_mut().push(Write::W(p));
        }
    }

    type Saves = Rc<RefCell<Vec<(u8, u8)>>>;

    fn coalesced() -> (
        FakeClock,
        Rc<RefCell<Vec<Write>>>,
        Saves,
        CoalescedLight<Recorder>,
    ) {
        let clock = FakeClock::new();
        let writes = Rc::new(RefCell::new(Vec::new()));
        let saves: Saves = Rc::default();
        let s = saves.clone();
        let light = CoalescedLight::new(
            Recorder {
                levels: (20, 0),
                writes: writes.clone(),
            },
            Box::new(clock.clone()),
            Box::new(move |b, w| s.borrow_mut().push((b, w))),
        );
        (clock, writes, saves, light)
    }

    #[test]
    fn a_drag_writes_a_bounded_number_of_times_and_lands_on_the_final_value() {
        let (clock, writes, saves, mut light) = coalesced();
        // A 1 s drag from 20 to 80, one report every 10 ms: 61 increments.
        let mut elapsed = 0;
        for level in 21..=80u8 {
            light.set_brightness(level);
            assert_eq!(light.brightness(), level, "the UI value moves every step");
            light.tick(); // the UI ticks on every wait return
            clock.advance(10);
            elapsed += 10;
        }
        // Touch-up.
        light.settle();
        let w = writes.borrow().clone();
        let bound = (elapsed as u64).div_ceil(LIGHT_WRITE_INTERVAL.as_millis() as u64) + 1;
        assert!(
            (w.len() as u64) <= bound,
            "{} writes for a {elapsed} ms drag (bound {bound}): {w:?}",
            w.len()
        );
        assert!(w.len() < 20, "far fewer writes than increments: {w:?}");
        assert_eq!(w.first(), Some(&Write::B(21)), "leading edge is immediate");
        assert_eq!(w.last(), Some(&Write::B(80)), "the final value lands");
        assert_eq!(light.inner().brightness(), 80);
        assert_eq!(*saves.borrow(), [(80, 0)], "persisted once, at the end");

        // Nothing further after touch-up.
        let n = writes.borrow().len();
        for _ in 0..10 {
            clock.advance(100);
            light.tick();
        }
        light.settle();
        assert_eq!(writes.borrow().len(), n, "no writes after touch-up");
        assert_eq!(saves.borrow().len(), 1, "no second save");
        assert_eq!(light.due_in(), None, "nothing pending");
    }

    #[test]
    fn a_pause_mid_drag_puts_the_newest_level_on_the_lamp_without_another_event() {
        let (clock, writes, _, mut light) = coalesced();
        light.set_brightness(30); // written at once
        clock.advance(20);
        light.set_brightness(35); // inside the window: held back
        assert_eq!(*writes.borrow(), [Write::B(30)]);
        let due = light.due_in().expect("a write is pending");
        assert_eq!(
            due,
            Duration::from_millis(80),
            "due when the window reopens"
        );
        clock.advance(80);
        light.tick();
        assert_eq!(*writes.borrow(), [Write::B(30), Write::B(35)]);
    }

    #[test]
    fn repeated_taps_coalesce_and_settle_after_idle() {
        let (clock, writes, saves, mut light) = coalesced();
        // Five taps 40 ms apart, never a lift event to end them.
        for level in [30, 40, 50, 60, 70] {
            light.set_warmth(level);
            light.tick();
            clock.advance(40);
        }
        assert!(saves.borrow().is_empty(), "no save while tapping");
        let mid = writes.borrow().len();
        assert!(
            mid < 5,
            "taps inside one window coalesce: {:?}",
            writes.borrow()
        );
        // Idle: tick as the UI's input wait times out.
        while let Some(due) = light.due_in() {
            clock.advance(due.as_millis() as u64);
            light.tick();
        }
        assert_eq!(
            writes.borrow().last(),
            Some(&Write::W(70)),
            "final tap lands"
        );
        assert_eq!(light.inner().warmth(), 70);
        assert_eq!(*saves.borrow(), [(20, 70)], "persisted once after idle");
    }

    #[test]
    fn brightness_and_warmth_throttle_independently() {
        let (clock, writes, _, mut light) = coalesced();
        light.set_brightness(50);
        clock.advance(10);
        // Warmth's window is its own: a brightness write just now does not
        // hold back the first warmth write.
        light.set_warmth(50);
        assert_eq!(*writes.borrow(), [Write::B(50), Write::W(50)]);
    }

    #[test]
    fn a_burst_that_returns_to_the_start_does_not_save() {
        let (clock, _, saves, mut light) = coalesced();
        light.set_brightness(40);
        clock.advance(10);
        light.set_brightness(20);
        light.settle();
        assert_eq!(light.inner().brightness(), 20, "the hardware is back too");
        assert!(saves.borrow().is_empty(), "nothing changed on disk's terms");
    }

    #[test]
    fn reapply_lands_pending_levels_then_rewrites_both() {
        let (clock, writes, saves, mut light) = coalesced();
        light.set_brightness(30);
        clock.advance(10);
        light.set_brightness(31); // pending
        light.reapply();
        assert_eq!(
            *writes.borrow(),
            [Write::B(30), Write::B(31), Write::B(31), Write::W(0)]
        );
        assert_eq!(*saves.borrow(), [(31, 0)]);
    }

    #[test]
    fn dropping_mid_burst_still_lands_and_saves() {
        let (clock, writes, saves, mut light) = coalesced();
        light.set_brightness(30);
        clock.advance(10);
        light.set_brightness(45);
        drop(light);
        assert_eq!(writes.borrow().last(), Some(&Write::B(45)));
        assert_eq!(*saves.borrow(), [(45, 0)]);
    }

    #[test]
    fn missing_nodes_do_not_panic() {
        let dir = tempfile::tempdir().unwrap();
        let mut light = KoboFrontlight::with_root(dir.path(), 20, 0);
        light.set_brightness(50);
        light.set_warmth(50);
        light.apply();
    }
}
