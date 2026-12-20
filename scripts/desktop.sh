#!/bin/sh
# Run gideon's browse UI in a macOS window (the `desktop` feature).
#
#   scripts/desktop.sh                                # sample library
#   scripts/desktop.sh --library path/to/manga [--eink] [--device clara] [--scale 0.4]
#
# Without arguments a small generated library (ci/make_fixture.py) is used.
# Any extra arguments go to `gideon browse`.
set -eu
cd "$(dirname "$0")/.."

export RUST_FONTCONFIG_DLOPEN=on FONTCONFIG_NO_PKG_CONFIG=1
cargo build -p gideon-app --features desktop --release

if [ $# -eq 0 ]; then
    lib="${TMPDIR:-/tmp}/gideon-desktop-sample/Manga"
    [ -d "$lib" ] || python3 ci/make_fixture.py "$lib"
    set -- --library "$lib"
fi
exec target/release/gideon browse "$@"
