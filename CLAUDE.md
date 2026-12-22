# gideon — agent notes

## Bluetooth

gideon does NOT touch the Bluetooth radio at the kernel level — no rfkill, no
bluetoothctl, no hci*, no sysfs writes. Pairing is Nickel's job; gideon reads
already-connected devices, and manages BT power ONLY around suspend, ONLY via
the stack's own D-Bus interface (`com.kobo.mtk.bluedroid`,
`crates/gideon-device/src/bluetooth.rs`) — the mechanism the field-tested
kobo.koplugin uses. Power down before suspend, power up + `Device1.Connect`
paired devices after wake (`GIDEON_SUSPEND_BT=0` opts out). The MTK BT stack
needs the shared Wi-Fi radio up to start, so the wake path ties the two
restores together.

How it works:
- A paired BT page-turn remote shows up as a Linux evdev node. Device discovery
  lives in `crates/gideon-device/src/kobo_input.rs`; the key mapping
  (`remote_key_to_page`: standard HID keys to page turns; KEY_POWER stays a
  sleep key) and touch-gesture classification live in
  `crates/gideon-device/src/gesture.rs`, shared with the desktop build.
- The set of open remote nodes drives the Home screen Bluetooth indicator
  (`crates/gideon-app/src/ui/mod.rs`).
- Page direction from the remote is fixed across screen rotation.

Hard rule: never add radio manipulation (especially not on the exit path in
`installer/gideon-launch.sh`). PR #121 tried an rfkill soft-block on exit and it
crashed the Kobo on every exit in the field; reverted in PR #122.

Exit on MTK (Libra Colour, Clara BW/Colour): restarting Nickel in place
can panic the kernel (wmt_drv, koreader/koreader#12739; triggered by
Bluetooth having run this boot, and reportedly by Wi-Fi state too) inside
NickelMenu's failsafe window, which strands `libnm.so.failsafe` and removes
NickelMenu. So on MTK the launcher always returns to Nickel by a clean
reboot (`is_mtk_platform` in `installer/gideon-launch.sh`). Don't
"optimize" that back to an in-place restart, and don't replace it with a
D-Bus Bluetooth power-off before the restart: kobo.koplugin tested that and
the kernel still panics.

## Desktop build

`gideon-app --features desktop` (macOS; see README "Desktop (macOS)") runs
the real UI in a window for fast UI iteration. It does NOT exercise Kobo
device code paths — framebuffer ioctls and waveforms, evdev, MTK Wi-Fi/BT,
suspend — so it is never evidence that a device-side change works.

# Front-end work: demo first

UI work in this repo goes through the design review gallery before any code
lands here. Publish a self-contained mockup to `evanspn/demo-environment`
(its `design-review` skill has the procedure), send the link, and wait for
approval — feedback arrives as pinned comments in the gallery.

- Gallery: https://design-review-seven-brown.vercel.app
- Design mobile-first for iPhone 14 Pro Max (430x932 logical viewport).
- Tag published designs with this repo as `parent_repo`.

## E-ink refresh

Which refresh a repaint asks for is a user-visible design decision, not an
implementation detail. **Read `docs/REFRESH.md` before changing any
`render_current` / `flush` call.**

The short version: the panel has non-flashing partial waveforms for BOTH
grayscale and colour (GLR16 / GLRC16), and callers select
`RefreshMode::{Full, Partial}` while `kobo.rs` picks the waveform from
`last_blit_color`.

- **Partial** when a bounded region changes and the rest of the frame is
  byte-identical to what the panel already shows — a value, a row, a page
  turn, a sheet sliding over content that is not moving.
- **Full** when a whole screen changes, or when a region the panel has been
  holding stale behind something opaque is revealed again.

Hard rules: never flash for a one-line change; never flash to reveal a modal;
any surface that repaints partially in a loop must force a Full every N
repaints so ghosting has somewhere to go; and pin the mode in a test —
`MemoryDisplay.flushes` records every flush, and this codebase has already
shipped a comment claiming "this does not flash" that was false.

REAGL waveforms are paired with `UPDATE_MODE_FULL` on purpose. That flag is
about the update region, not the flash. "Fixing" that pairing breaks partial
refresh everywhere.

## Emulator (smoke tests without a device)

gideon runs in [kobo-emulator](https://github.com/evanspn/kobo-emulator). It uses the
Libra Colour's real firmware userland in Docker, with QEMU faking the framebuffer and
touch panel. One-time setup needs Docker, `gh`, and the user's own copy of firmware
4.46.23852:

```sh
git clone https://github.com/evanspn/kobo-emulator ../kobo-emulator   # or set KOBO_EMULATOR
../kobo-emulator/setup.sh path/to/kobo-update-4.46.23852.zip
../kobo-emulator/herdr/install.sh        # optional: live screen in a Herdr panel
```

Then:

```sh
scripts/emulator.sh start [vX.Y.Z | path/to/armv7 gideon]
scripts/emulator.sh tap X Y              # portrait pixels; prints "frame N" or "no new frame"
scripts/emulator.sh shot out.png
scripts/emulator.sh restart | ls | stop     # rerun last start, list devices, stop
```

The procedure for a smoke test is in the `gideon-emulator` skill. The emulator does not
model the MTK kernel, radios, suspend or e-ink waveforms. A pass there is not evidence
for Bluetooth, exit, sleep or refresh behaviour. Never commit firmware or anything
extracted from it.
