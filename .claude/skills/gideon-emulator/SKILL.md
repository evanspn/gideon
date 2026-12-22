---
name: gideon-emulator
description: Smoke-test gideon in the emulated Kobo Libra Colour via kobo-emulator. Covers a release tag or a local build, driving the UI at human speed and screenshotting each step. Use when asked to smoke test gideon, check a UI change without a device, or reproduce a UI bug.
---

# gideon smoke test in kobo-emulator

Setup is in CLAUDE.md, under "Emulator". If `scripts/emulator.sh` reports that
kobo-emulator is missing or not set up, follow that section, or ask the user for
the firmware zip path.

1. **Start** with `scripts/emulator.sh start [vX.Y.Z]` for a release.
   - To test a branch, build it first:
     `cross build --release --target armv7-unknown-linux-musleabihf -p gideon-app`.
   - Then pass the binary: `scripts/emulator.sh start target/armv7-unknown-linux-musleabihf/release/gideon`.
   - The library is a real CC BY comic (Pepper&Carrot ep. 1, 5 pages) in `/mnt/onboard/Manga`.
   - `scripts/emulator.sh ls` lists devices and their state. If `gideon` is already
     running, the user may be using it: ask before starting, restarting or stopping it.
   - `scripts/emulator.sh restart` reruns the last start (same binary and options)
     without downloading again.
2. **Drive at human speed.**
   - Run one `scripts/emulator.sh tap X Y` per step, in portrait pixels (1264x1680).
   - Wait about 5 s between steps.
   - After each tap, run `scripts/emulator.sh shot <scratch>/stepN.png` and look at it
     before choosing the next tap.
   - `no new frame` means the tap had no visible effect. That is a finding: report it.
3. **Standard route** (coordinates for v1.0.39 layout; re-check against screenshots):
   - Today tab: 473,1620. "Waiting for you" first row: 154,1104 (opens the reader).
   - In the reader: next page 1150,840, previous page 110,840, centre 632,840 (back
     to Today).
   - Today should then show "Continue … page N of 5" and the pages-read count.
   - Library tab: 157,1620. Discover: 790,1620. Settings: 1105,1620.
4. **Report** each step with its screenshot, then run `scripts/emulator.sh stop`.

Limits: the emulator has no MTK kernel, no Wi-Fi/Bluetooth, no suspend and no e-ink
waveforms (kobo-emulator README, "Fidelity"). A pass is not evidence about the exit
path, sleep, Bluetooth or refresh modes. Those need a device.
Don't switch the user's Herdr layout or focus. The kobo-screen panel shows the run live.
