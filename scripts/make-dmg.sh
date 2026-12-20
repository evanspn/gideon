#!/bin/sh
# Wrap gideon.app in a drag-to-install disk image: a compressed (UDZO)
# volume named "gideon" holding gideon.app and a link to /Applications.
#
#   scripts/make-dmg.sh [path/to/gideon.app] [out.dmg]
#
# Defaults: dist/gideon.app -> gideon-desktop-macos-arm64.dmg beside the app.
# scripts/package-macos.sh calls this after building the app. macOS tools
# only (hdiutil, ditto); no Finder scripting, so no background or icon
# layout — Finder shows the two items side by side.
set -eu
cd "$(dirname "$0")/.."

app="${1:-dist/gideon.app}"
[ -x "$app/Contents/MacOS/gideon" ] || {
    echo "make-dmg: $app is not a built gideon.app (run scripts/package-macos.sh)" >&2
    exit 1
}
dmg="${2:-$(dirname "$app")/gideon-desktop-macos-arm64.dmg}"

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
# ditto keeps the bundle's signature and symlinks intact.
ditto "$app" "$stage/gideon.app"
ln -s /Applications "$stage/Applications"

rm -f "$dmg"
# hdiutil create intermittently fails with "Resource busy" on CI runners
# (a Spotlight/XProtect race on the fresh image); a retry clears it.
attempt=1
until hdiutil create -quiet -volname gideon -srcfolder "$stage" -fs HFS+ \
    -format UDZO -imagekey zlib-level=9 -ov "$dmg"; do
    if [ "$attempt" -ge 3 ]; then
        echo "make-dmg: hdiutil create failed $attempt times" >&2
        exit 1
    fi
    attempt=$((attempt + 1))
    echo "make-dmg: hdiutil create failed; retrying ($attempt/3)" >&2
    sleep 3
done
echo "Built $dmg"
