#!/bin/sh
# Run every desktop e2e script headlessly against a fresh fixture library.
#
# ci/desktop-e2e/*.gdscript drive the Kobo layout on an emulated Libra
# Colour; ci/desktop-e2e/desktop/*.gdscript drive the desktop layout at
# 1440x900 against the richer fixture (make_fixture.py --rich).
#
#   ci/desktop-e2e/run.sh [path/to/gideon] [out-dir]
#
# Each script gets its own library (ci/make_fixture.py; reading progress is
# stored beside the CBZs) and its own GIDEON_DATA_DIR, so scripts never see
# each other's state. Shots go to <out-dir>/<script>/. Exits non-zero if
# any script fails. Update checks read ci/desktop-e2e/update-feed.json
# instead of GitHub, so the suite runs offline. Scripts named mal-* get
# the fixture's cached MyAnimeList list too (make_fixture.py --mal).
set -u
cd "$(dirname "$0")/../.." || exit 1

bin="${1:-target/release/gideon}"
out="${2:-${TMPDIR:-/tmp}/gideon-desktop-e2e}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
# Update checks read a local release list, never GitHub.
GIDEON_UPDATE_FEED="$PWD/ci/desktop-e2e/update-feed.json"
export GIDEON_UPDATE_FEED

failed=""
for script in ci/desktop-e2e/*.gdscript; do
    name="$(basename "$script" .gdscript)"
    case "$name" in
    mal-*) python3 ci/make_fixture.py "$work/$name/Manga" --mal >/dev/null ;;
    *) python3 ci/make_fixture.py "$work/$name/Manga" >/dev/null ;;
    esac
    rm -rf "${out:?}/$name"
    echo "== $name"
    if ! GIDEON_DATA_DIR="$work/$name/data" "$bin" browse \
        --library "$work/$name/Manga" --headless --layout kobo \
        --script "$script" --script-out "$out/$name"; then
        failed="$failed $name"
    fi
done

for script in ci/desktop-e2e/desktop/*.gdscript; do
    name="desktop-$(basename "$script" .gdscript)"
    case "$name" in
    desktop-mal-*) python3 ci/make_fixture.py "$work/$name/Manga" --mal >/dev/null ;;
    *) python3 ci/make_fixture.py "$work/$name/Manga" --rich >/dev/null ;;
    esac
    rm -rf "${out:?}/${name:?}"
    echo "== $name"
    if ! GIDEON_DATA_DIR="$work/$name/data" "$bin" browse \
        --library "$work/$name/Manga" --headless --layout desktop --size 1440x900 \
        --script "$script" --script-out "$out/$name"; then
        failed="$failed $name"
    fi
done

if [ -n "$failed" ]; then
    echo "failed:$failed (shots in $out)"
    exit 1
fi
echo "all desktop e2e scripts passed (shots in $out)"
