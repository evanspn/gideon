# gideon

[![CI](https://github.com/evanspn/gideon/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/evanspn/gideon/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/evanspn/gideon)](https://github.com/evanspn/gideon/releases/latest)
[![License: AGPL-3.0](https://img.shields.io/github/license/evanspn/gideon)](LICENSE)

**gideon** is a reading environment for Kobo e-readers, written in Rust. It
replaces the stock reading interface with its own library, EPUB reader and
reading statistics, and lets you send a book from your phone to the device:
upload it on the web dashboard, and the Kobo's next sync verifies the file and
places it in the library. Reading progress syncs offline-first, so a page
already reached is never lost.

<p align="center">
  <img src="docs/images/gideon-activity.png" alt="gideon's Today screen: reading streak, books and pages read, and a month calendar of reading sessions" width="640">
</p>

gideon is licensed AGPL-3.0 (the source runtime is ported from
[bobo](https://github.com/evanspn/bobo-koreader) and rakuyomi, which are AGPL).

## Features

- **Books** — the Library's **Books** tab lists every EPUB and PDF in
  `/mnt/onboard/Books` by its own title and author. Tap a book and *Read*
  opens it in gideon's own reader — the EPUB's chapters flowed as text, pages
  turned by tap, bezel button or remote, text size from the middle-tap menu,
  your place kept by paragraph — so reading a novel does not mean leaving the
  app. *Read in the Kobo reader* (closes gideon) hands PDFs, and books that
  are pictures rather than text, to the stock reader. The Discover → Books
  card browses OPDS catalogues (Project Gutenberg out of the box) and
  downloads EPUBs into the same folder. Add your own catalogue — a Calibre
  content server's address is enough, its OPDS feed is at `/opds` — under
  *Book catalogues* on the web dashboard; it reaches the Kobo on its next
  sync. (`book_catalogs` in `settings.json` still works for a device-only
  entry.)
- **Send a book from your phone** — the dashboard's *Send to Kobo* panel
  takes an EPUB, PDF or CBZ (up to 50 MB). It is checked on the phone (does
  the file start like what its extension says?), uploaded to a private,
  owner-scoped Supabase Storage bucket and queued; the device's next sync
  downloads it, checks it again (the ZIP is opened: EPUB container or comic
  pages) and places it where its reader looks: EPUB/PDF in the Kobo's
  library, CBZ in gideon's comics library. A file the device refuses stays
  listed on the phone with the reason. Files are deleted from storage once
  placed.
- **Sync** — reading progress and book places sync through Supabase,
  offline-first: the local store stays authoritative and works without a
  network, and merges are furthest-position-wins, so progress never rewinds
  whichever device synced last.
- **Automatic storage cleanup** — downloads you have finished are removed
  once they have been finished long enough (48 hours by default), never the
  one you are on and never your reading progress. A dry run shows what a
  cleanup would remove before anything is deleted, and a storage budget with
  least-recently-read eviction is the last resort when the disk is full.
- **Reading statistics** — the Today screen shows streaks, totals and an
  activity heatmap computed from the device's own progress store, so it is
  right offline; a calendar shows which book was read on which day.
- **Its own UI component library** — `gideon-render` provides design tokens,
  widgets and panels (stat tiles, heatmap, calendar, cover shelf) and the
  e-ink pipeline: scale-to-fit (contain / fit-width / fit-height), grayscale,
  Floyd–Steinberg dithering to the 16 gray levels Kobo panels display. The
  cover view is pixel-tested so nothing can overflow its cell.
- **OTA updates** — `gideon update` checks GitHub releases, downloads the
  bundle and swaps the binary atomically with a rollback copy.
- **Kobo display and input** — Linux framebuffer with mxcfb e-ink refresh
  ioctls (full/partial refresh policy), behind the `kobo` feature. Touch
  (tap / swipe / long-press), the Libra's physical page buttons,
  accelerometer auto-rotation, and **Bluetooth page-turn remotes** (volume /
  arrow / page keys → page turns), hot-plugged via inotify so a remote paired
  or reconnected after launch just works (`GIDEON_BT_REMOTE=0` to disable).
- **Settings** — `settings.json` (source lists, languages, book catalogues,
  storage limit, pre-download count, auto-update), parsed leniently.
- **Comics (CBZ) and catalog sources** — open `.cbz` archives with natural
  page ordering (`page2` before `page10`), junk filtering (`__MACOSX/`,
  dotfiles, `Thumbs.db`) and `ComicInfo.xml` metadata, in the Library's
  Manga tab with JSON-backed progress and resume. Catalog sources use the
  [Aidoku](https://github.com/Aidoku/Aidoku) WASM source runtime (ported from
  bobo): install any source from the community list, then search, browse
  chapters and download straight into the library (`gideon source install` /
  `gideon manga search|chapters|download`); fetched pages are packed into
  `.cbz` for offline reading, with atomic writes and a pre-download engine.

## Try it

```sh
cargo build --workspace

# Inspect a CBZ
cargo run -- info ~/manga/berserk-v1.cbz

# Render a page exactly like the e-ink pipeline would, to a PNG
cargo run -- render ~/manga/berserk-v1.cbz -p 12 -o page.png

# Scan a library and see reading progress
cargo run -- library ~/manga

# List manga sources from the preinstalled GitHub source list (same default as bobo)
cargo run -- sources
cargo run -- sources --add-list https://example.com/index.json

# Render the library cover view (cover grid with progress bars)
cargo run -- shelf ~/manga -o shelf.png

# Check for / install updates from GitHub releases
cargo run -- update --check
cargo run -- update

# Read interactively (n = next, p = prev, q = quit); progress is saved
cargo run -- read ~/manga/berserk-v1.cbz
```

## Installing on a Kobo

Download `gideon-kobo-vX.Y.Z.zip` from the
[latest release](https://github.com/evanspn/gideon/releases/latest) (or grab
the `gideon-kobo-bundle` artifact from the latest post-merge CI run for a
bleeding-edge build), unzip it, plug in your Kobo and run `./install.sh`.
Upgrades are in-place and
**never touch your data**: settings and progress live in
`.adds/gideon/data/`, which the installer backs up before each upgrade and
never writes to. See [installer/INSTALL.md](installer/INSTALL.md) for
details, on-device installs and uninstalling.

## Building for Kobo

Kobo devices are armv7 with an e-ink framebuffer. The `kobo` feature enables
the framebuffer backend:

```sh
cargo install cross
cross build --release --features gideon-app/kobo --target armv7-unknown-linux-musleabihf
```

(`cross` uses Docker images with a proper musl toolchain — the same approach
bobo uses; a plain gnueabihf compiler produces glibc/musl symbol mismatches
when linking the source runtime's C dependencies.)

The framebuffer must be in 8-bit grayscale mode (`fbdepth -d 8`, shipped with
KOReader, does this).

## Desktop (macOS)

For fast UI iteration, the `desktop` feature runs the real `gideon browse` UI
in a window on a Mac: the mouse is the finger (click = tap, drag = swipe,
hold = long-press), and the keys a Bluetooth remote sends turn pages —
Right, Down, PageDown, Space and Enter forward; Left, Up and PageUp back.
Esc, Cmd-W, Cmd-Q or closing the window closes, as gideon's own exit does.

```sh
cargo run -p gideon-app --features desktop --release -- browse --library path/to/manga
# or: scripts/desktop.sh [--library path/to/manga]   (no args = a sample library)
```

- By default the window is a normal resizable Mac window and the UI renders
  at its real size in physical pixels (sharp on Retina, no scaling),
  laying itself out again when the window settles at a new size. A window
  wider than 3:4 shows the portrait layout at full height, centred, with
  gray margins. The window's size and position are remembered
  (`desktop-window` in the data dir). `gideon.app` opened from Finder
  works the same way.
- `--device libra-colour|clara`: emulate a Kobo panel at its fixed
  resolution (1264x1680 / 1072x1448) in a fixed window, for pixel-exact
  checks against the device. `--scale 0.4`: that window's size (default
  0.5, smaller if the screen is too short); `--scale` alone means Libra
  Colour.
- `--size WxH`: a fixed framebuffer of that size instead (e.g. `--size
  1600x2200 --screenshot out.png` to check a desktop layout headlessly).
- `--eink`: flash black/white on every Full refresh, never on Partial.
- `--screenshot out.png`: render the first frame headlessly and exit.
  `GIDEON_DESKTOP_CAPTURE=out.png` saves what the live window shows;
  `GIDEON_DESKTOP_WINDOW=WxH[,WxH...]` (points) opens the window at the
  first size and resizes it to each later one, 1.5 s apart.
- Settings and sources live in `~/Library/Application Support/gideon`
  (override with `GIDEON_DATA_DIR`). That is not where the default
  (non-desktop) build keeps them (`~/.config/gideon`), so the two builds
  don't share settings or installed sources unless you point
  `GIDEON_DATA_DIR` at one of them.
- Any folder of CBZs works as a library; `python3 ci/make_fixture.py
  path/to/manga` makes a small sample. Books (EPUBs) go in a `Books/`
  folder beside the library folder, as on the Kobo.
- `--script flows.gdscript [--headless] [--script-out DIR]`: drive the app
  from a script instead of the mouse — `tap X Y`, `swipe X1 Y1 X2 Y2 [ms]`,
  `hold X Y [ms]`, `key left|right|pageup|pagedown|space|enter|esc`,
  `wait MS`, `wait-frame [timeout_ms]`, `shot NAME.png`,
  `expect-flush full|partial` (the newest flush), `expect-flushes
  full|partial` (every flush since the last input),
  `expect-pixel X Y #rrggbb [tol]`,
  `expect-changed`, `quit` (coordinates in panel pixels: `--script`,
  `--headless` and `--screenshot` use the Libra Colour panel unless
  `--device` or `--size` says otherwise). The first failed
  expectation saves `fail.png`, prints `FAIL line N: ...` and exits
  non-zero. Works headless and in the live window, without OS-level mouse
  injection. `ci/desktop-e2e/run.sh` runs the flows in `ci/desktop-e2e/`
  (CI does too); details in `crates/gideon-app/src/desktop_script.rs`.
- Battery, frontlight and suspend are stubbed. Wi-Fi and Bluetooth are not
  stubbed but skipped: their code checks for a Kobo (`on_device()`) and does
  nothing elsewhere, and source fetches use the Mac's network. Don't set
  `GIDEON_WIFI_FORCE=1` here — it makes the Wi-Fi code run the Kobo's device
  scripts. None of the Kobo device code (framebuffer, evdev, MTK radios,
  suspend) runs.
- "Check for updates" is off: updates are Kobo-only (the updater installs
  the Kobo ARM build). To update the app, install the newest release's
  .dmg over it (below), or rebuild from source.

### Install gideon.app

**From a release:** releases that change the Mac app carry a
`gideon-desktop-macos-arm64-v<version>.dmg` (Apple Silicon). A release ships
only the platforms its changes reach, so take the newest release that has
one: a Kobo-only release has none, and a Mac-only release isn't marked
Latest. Open it and
drag `gideon` onto the `Applications` link beside it, then eject the disk
image.

Release builds are signed with a Developer ID and notarized by Apple (the
ticket is stapled to the .dmg), so gideon opens like any other downloaded
app: macOS asks once to confirm opening an app from the internet, and
that's it.

> **Ad-hoc signed builds** — an older release from before signing was set
> up, a CI artifact, or a `.dmg` you built and copied to another Mac — are
> not notarized, and Gatekeeper blocks their first launch. Dismiss the
> warning, then either open System Settings > Privacy & Security, go to
> Security, click **Open Anyway** for gideon (offered for about an hour
> after the blocked launch) and enter your password; or clear the
> quarantine flag in Terminal:
> `xattr -dr com.apple.quarantine /Applications/gideon.app`. On macOS 14
> and earlier, right-click > Open > Open also works. `scripts/install-macos.sh`
> clears the flag for you.

To update, download the newest release's .dmg and drag `gideon` onto
`Applications` again, replacing the old copy (quit gideon first).

**From source:**

```sh
scripts/install-macos.sh          # build, then install to /Applications
scripts/install-macos.sh --user   # install to ~/Applications (no admin needed)
```

It builds `gideon.app` (`scripts/package-macos.sh`), quits a gideon running
from the install location, swaps the new copy in (staged beside the old one,
then moved into place), clears the quarantine flag and prints how to launch
it. Without `--user` it uses `/Applications` when you can write to it and
falls back to `~/Applications` otherwise; it never runs `sudo`.
`--no-build` reuses `dist/gideon.app`, `--app path/to/gideon.app` installs a
given bundle, and `--prefix DIR` installs into any folder.

**Packaging only:**

```sh
scripts/package-macos.sh   # -> dist/gideon.app, dist/gideon-desktop-macos-arm64.zip
                           #    and dist/gideon-desktop-macos-arm64.dmg
```

builds the release binary and wraps it in a double-clickable `gideon.app`
(arm64, icon drawn at build time by `scripts/make-icon.py`), a zip of it,
and a compressed drag-to-install disk image (`scripts/make-dmg.sh`: volume
`gideon` with `gideon.app` and an `Applications` link). CI uploads the zip
and the .dmg as the `gideon-desktop-macos-arm64` and
`gideon-desktop-macos-arm64-dmg` artifacts. Packaging signs ad-hoc unless
given a Developer ID (`MACOS_SIGN_IDENTITY` or `--identity`); then it signs
with the hardened runtime, and `scripts/notarize-macos.sh` notarizes and
staples the .dmg. The release workflow does both when its signing secrets
are set; the one-time setup is in
[docs/MACOS_SIGNING.md](docs/MACOS_SIGNING.md).

**Smoke-tested every release.** `ci/desktop-smoke.sh path/to/gideon.dmg`
checks a .dmg the way a user installs it: `hdiutil verify`, mount read-only,
the `gideon.app` + `Applications` layout, copy the app out, `codesign
--verify --deep --strict` and the Info.plist, a headless first frame
(1264x1680, not blank) and every `ci/desktop-e2e` script on the bundled
binary, then a real `open` launch under a scratch HOME that must log its
start, create the default library and quit cleanly. CI runs it on every
build; the release workflow runs it on the release's .dmg and attaches the
.dmg to the release only if it passes (failure output is uploaded as an
artifact).
For a signed release it also runs with `--expect-notarized`: `stapler
validate` and `spctl` must accept the .dmg, and `spctl` must report the app
as `source=Notarized Developer ID`.

Opened from Finder (no arguments), or with `browse` and no `--library`, it
browses a library folder, the first of:

1. `GIDEON_LIBRARY`, if set;
2. the folder used on an earlier launch, stored in
   `~/Library/Application Support/gideon/desktop-library` (one path; edit
   or delete the file to change it), if it still exists;
3. `~/Documents/Manga`, if it exists;
4. otherwise `~/Documents/gideon/Manga`, created (with `Books/` beside it,
   as on the Kobo) and stored as in 2.

It never asks for a folder. Downloads from Discover and the sources land in
that library; drop `.cbz` files into it from Finder to add your own.

Output goes to `~/Library/Logs/gideon/gideon.log` (rotated at 1 MB to
`gideon.log.1`). With arguments the binary is the usual CLI, e.g.
`open gideon.app --args browse --library ~/Manga --eink`, or run
`gideon.app/Contents/MacOS/gideon` directly from a terminal.

## Workspace layout

| Crate | What it does |
| --- | --- |
| `gideon-core` | CBZ parsing, ComicInfo metadata, library scanning, reading progress |
| `gideon-render` | Scale/grayscale/dither pipeline producing framebuffer-ready pages |
| `gideon-sources` | Aidoku/bobo-compatible source lists, source resolution, chapter→CBZ downloads |
| `gideon-device` | `Display` abstraction: in-memory backend for tests, Kobo mxcfb backend for hardware, desktop window backend |
| `gideon-app` | The `gideon` binary: CLI + reader session (page turns, refresh policy, resume) |

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
```

CI runs formatting, clippy (both feature sets), the full test suite, a CLI
smoke test against a generated CBZ, and a cross-check for the Kobo target.

### Releases

Releases are fully automatic: **every merge to main publishes a
semantically versioned GitHub Release** with the installable
`gideon-kobo-vX.Y.Z.zip` bundle attached — nothing to run, works from a
phone.

- Default: the patch version is bumped (0.1.0 → 0.1.1 → 0.1.2 …)
- Put `[minor]` or `[major]` in the merge commit message for bigger bumps,
  or trigger the Release workflow manually from the Actions tab with a
  bump choice
- Put `[skip release]` in the merge commit message to merge without
  releasing
- To pick an exact version, bump `Cargo.toml` in the PR (or run
  `scripts/release.sh X.Y.Z`) — an untagged version in `Cargo.toml` is
  released as-is

The release is only published after the full quality gate (fmt, clippy,
tests, installer tests) and the QEMU integration suite pass against the
exact armv7 binaries being shipped. Versions live in release tags — the
workflow never pushes commits to main, so it coexists with strict branch
protection.

After merges to main, a post-merge workflow goes further: it builds the real
armv7 Kobo binaries and runs integration tests against them under QEMU
user-mode emulation (`ci/qemu_integration.sh`), verifies the preinstalled
GitHub source list still resolves live, and uploads the Kobo binary as a
build artifact.

See [ROADMAP.md](ROADMAP.md) for where this is going, and
[docs/LESSONS.md](docs/LESSONS.md) for the mistakes from bobo's history that
gideon is designed not to repeat.
