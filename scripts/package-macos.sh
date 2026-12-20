#!/bin/sh
# Build gideon.app (the `desktop` feature as a double-clickable macOS app),
# zip it as gideon-desktop-macos-arm64.zip and wrap it in a drag-to-install
# disk image, gideon-desktop-macos-arm64.dmg (scripts/make-dmg.sh).
#
#   scripts/package-macos.sh [--identity ID] [out-dir]   # default out-dir: dist/
#
# Signing:
# - With a Developer ID identity (--identity, or MACOS_SIGN_IDENTITY: the
#   certificate's name, "Developer ID Application: NAME (TEAMID)", or its
#   SHA-1 hash from `security find-identity -v -p codesigning`), the binary
#   and then the bundle are signed inside-out with the hardened runtime and
#   a secure timestamp (no --deep, no entitlements: gideon needs none), and
#   the .dmg is signed too. Notarize the .dmg afterwards with
#   scripts/notarize-macos.sh; docs/MACOS_SIGNING.md has the setup.
# - Without one, the bundle is ad-hoc signed (codesign -s -) so Apple
#   Silicon will run it. That build is NOT notarized: Gatekeeper blocks a
#   downloaded copy until it is allowed in System Settings > Privacy &
#   Security (Open Anyway), or `xattr -dr com.apple.quarantine gideon.app`.
set -eu
cd "$(dirname "$0")/.."

identity="${MACOS_SIGN_IDENTITY:-}"
while [ $# -gt 0 ]; do
    case "$1" in
        --identity) identity="${2:?--identity needs a value}"; shift 2 ;;
        -h|--help) sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        -*) echo "package-macos: unknown option $1" >&2; exit 2 ;;
        *) break ;;
    esac
done

out="${1:-dist}"
mkdir -p "$out"
out="$(cd "$out" && pwd)"
target="${CARGO_TARGET_DIR:-target}"

export RUST_FONTCONFIG_DLOPEN=on FONTCONFIG_NO_PKG_CONFIG=1
cargo build -p gideon-app --features desktop --release

version="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)"
[ -n "$version" ] || { echo "couldn't read the workspace version" >&2; exit 1; }

app="$out/gideon.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$target/release/gideon" "$app/Contents/MacOS/gideon"

# Icon: drawn at build time (scripts/make-icon.py), so no binary in git.
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
python3 scripts/make-icon.py "$work/icon.png"
iconset="$work/gideon.iconset"
mkdir "$iconset"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$work/icon.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z "$double" "$double" "$work/icon.png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/gideon.icns"

cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleExecutable</key>
    <string>gideon</string>
    <key>CFBundleIconFile</key>
    <string>gideon</string>
    <key>CFBundleIdentifier</key>
    <string>io.github.evanspn.gideon</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>gideon</string>
    <key>CFBundleDisplayName</key>
    <string>gideon</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.books</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
EOF
plutil -lint "$app/Contents/Info.plist" >/dev/null

if [ -n "$identity" ]; then
    # Inside-out: the executable, then the bundle (which seals Info.plist
    # and Resources). --options runtime is the hardened runtime that
    # notarization requires; --timestamp asks Apple's timestamp server.
    for path in "$app/Contents/MacOS/gideon" "$app"; do
        codesign --force --options runtime --timestamp -s "$identity" "$path"
    done
    codesign --verify --strict --verbose=2 "$app"
else
    codesign --force --deep -s - "$app"
fi

zip_path="$out/gideon-desktop-macos-arm64.zip"
rm -f "$zip_path"
# ditto keeps the bundle and its signature intact; no AppleDouble ._ files.
ditto -c -k --norsrc --noextattr --keepParent "$app" "$zip_path"
dmg="$out/gideon-desktop-macos-arm64.dmg"
scripts/make-dmg.sh "$app" "$dmg"
if [ -n "$identity" ]; then
    codesign --force --timestamp -s "$identity" "$dmg"
    codesign --verify --strict --verbose=2 "$dmg"
    signed="signed (hardened runtime) with $identity"
else
    signed="ad-hoc signed"
fi
echo "Built $app (version $version, $signed), $zip_path and $dmg"
