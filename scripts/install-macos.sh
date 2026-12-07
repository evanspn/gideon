#!/bin/sh
# Build gideon.app and install it like a normal Mac app.
#
#   scripts/install-macos.sh [--user] [--prefix DIR] [--no-build] [--app PATH]
#
#   (default)     install to /Applications if it is writable by you,
#                 else to ~/Applications (with a note)
#   --user        install to ~/Applications (no admin rights needed)
#   --prefix DIR  install to DIR instead (testing, custom locations)
#   --no-build    reuse dist/gideon.app instead of running
#                 scripts/package-macos.sh first
#   --app PATH    install this gideon.app (e.g. one copied off the .dmg);
#                 implies --no-build
#
# A gideon running from the destination is asked to quit first (SIGTERM if
# it doesn't). The new copy is staged beside the old one and moved into
# place, so the destination never holds a half-copied app. The quarantine
# flag is removed from the installed copy. Never uses sudo: if the
# destination isn't writable it stops and says so.
set -eu
cd "$(dirname "$0")/.."

dest="" mode=default build=1 app=dist/gideon.app
while [ $# -gt 0 ]; do
    case "$1" in
        --user) mode=user; shift ;;
        --prefix) dest="${2:?--prefix needs a directory}"; mode=prefix; shift 2 ;;
        --no-build) build=0; shift ;;
        --app) app="${2:?--app needs a path}"; build=0; shift 2 ;;
        -h|--help) sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "install-macos: unknown option $1 (see --help)" >&2; exit 2 ;;
    esac
done

case "$mode" in
    user) dest="$HOME/Applications" ;;
    prefix) ;;
    default)
        if [ -d /Applications ] && [ -w /Applications ]; then
            dest=/Applications
        else
            dest="$HOME/Applications"
            echo "/Applications is not writable by $(id -un); installing to $dest instead."
            echo "(To install for all users, rerun this script from an admin account.)"
        fi ;;
esac

if [ "$build" = 1 ]; then
    scripts/package-macos.sh dist
fi
[ -x "$app/Contents/MacOS/gideon" ] || {
    echo "install-macos: $app is not a built gideon.app (run without --no-build)" >&2
    exit 1
}

mkdir -p "$dest" 2>/dev/null || true
if ! [ -d "$dest" ] || ! [ -w "$dest" ]; then
    echo "install-macos: can't write to $dest. Use --user to install to ~/Applications." >&2
    exit 1
fi
dest="$(cd "$dest" && pwd)"
target="$dest/gideon.app"

# Quit a gideon running from the copy being replaced (and only that one).
pids="$(pgrep -f "^$target/Contents/MacOS/gideon" || true)"
if [ -n "$pids" ]; then
    echo "Quitting the running gideon ($target)..."
    osascript -e "tell application \"$target\" to quit" >/dev/null 2>&1 &
    osa=$!
    i=0
    while pgrep -f "^$target/Contents/MacOS/gideon" >/dev/null; do
        i=$((i + 1))
        if [ "$i" = 20 ]; then
            # Ten seconds without quitting: ask harder.
            # shellcheck disable=SC2086
            kill -TERM $pids 2>/dev/null || true
        fi
        if [ "$i" -ge 40 ]; then
            kill "$osa" 2>/dev/null || true
            echo "install-macos: gideon (pid $pids) did not quit; close it and rerun." >&2
            exit 1
        fi
        sleep 0.5
    done
    kill "$osa" 2>/dev/null || true
fi

staged="$dest/.gideon.app.installing.$$"
old="$dest/.gideon.app.old.$$"
trap 'rm -rf "$staged"' EXIT
rm -rf "$staged"
ditto "$app" "$staged"
xattr -dr com.apple.quarantine "$staged" 2>/dev/null || true
codesign --verify --deep --strict "$staged"
# Two renames in one directory: the old app is moved aside and the new one
# moved in, so there is never a partly-copied gideon.app at $target.
if [ -e "$target" ]; then
    mv "$target" "$old"
fi
mv "$staged" "$target"
rm -rf "$old"

version="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$target/Contents/Info.plist" 2>/dev/null || echo '?')"
echo "Installed gideon $version to $target"
echo "Launch it from Launchpad/Spotlight, or: open \"$target\""
