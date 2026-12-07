#!/bin/sh
# Build gideon.app (the `desktop` feature as a double-clickable macOS app),
# zip it as gideon-desktop-macos-arm64.zip and wrap it in a drag-to-install
# disk image, gideon-desktop-macos-arm64.dmg (scripts/make-dmg.sh).
#
#   scripts/package-macos.sh [out-dir]       # default out-dir: dist/
#
# The bundle is ad-hoc signed (codesign -s -) so Apple Silicon will run it.
# It is NOT notarized: Gatekeeper blocks a downloaded copy until it is
# opened with right-click > Open, or `xattr -dr com.apple.quarantine gideon.app`.
set -eu
cd "$(dirname "$0")/.."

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

codesign --force --deep -s - "$app"

zip_path="$out/gideon-desktop-macos-arm64.zip"
rm -f "$zip_path"
# ditto keeps the bundle and its signature intact; no AppleDouble ._ files.
ditto -c -k --norsrc --noextattr --keepParent "$app" "$zip_path"
scripts/make-dmg.sh "$app" "$out/gideon-desktop-macos-arm64.dmg"
echo "Built $app (version $version), $zip_path and $out/gideon-desktop-macos-arm64.dmg"
