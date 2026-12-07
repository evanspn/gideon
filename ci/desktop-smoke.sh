#!/bin/sh
# Smoke-test a gideon desktop disk image the way a user installs it.
#
#   ci/desktop-smoke.sh path/to/gideon.dmg [out-dir] [--expect-version X.Y.Z]
#                       [--expect-notarized] [--checks-only]
#                       [--expect-app-sha256 HASH]
#
# 1. hdiutil verify, then mount read-only at a private mountpoint;
# 2. the volume holds gideon.app and an Applications -> /Applications link;
# 3. copy the app out (as a drag to Applications would) and detach;
# 4. codesign --verify --deep --strict, plutil -lint Info.plist, arm64,
#    and (with --expect-version) the bundle and binary versions;
# 5. the bundled binary, headless: a first-frame screenshot on a fixture
#    library (1264x1680, not blank) and every ci/desktop-e2e script;
# 6. launch the copied app with `open -g -n` under a scratch HOME (no
#    arguments, as Finder does): wait for the "starting" line in
#    <home>/Library/Logs/gideon/gideon.log, check the default library
#    <home>/Documents/gideon/Manga was created, then quit it (AppleScript
#    quit, SIGTERM fallback) and confirm it exited.
#
# --expect-notarized (release builds with a Developer ID): also require
# that `stapler validate` and `spctl -t open --context
# context:primary-signature` accept the .dmg, and that the copied app has
# the hardened runtime and `spctl -t exec` reports it as
# "source=Notarized Developer ID".
#
# Every run writes <out-dir>/app.sha256: a hash over the copied app's files
# (paths and contents). --expect-app-sha256 fails unless the app matches it,
# and --checks-only stops after steps 1-4 (and the notarization checks). The
# release workflow uses the pair to run the slow steps 5-6 on a copy of the
# .dmg while Apple notarizes the original, then re-checks the stapled
# original quickly and proves it holds the very app that was exercised.
#
# Used by CI's macOS job and the release workflow. Exits non-zero on the
# first failure; the mount, the launched app and the scratch files are
# cleaned up either way, and screenshots and logs stay in out-dir
# (default: $TMPDIR/gideon-desktop-smoke) for upload.
set -u
repo="$(cd "$(dirname "$0")/.." && pwd)"

dmg="" out="" expect_version="" expect_notarized="" checks_only="" expect_app_sha=""
while [ $# -gt 0 ]; do
    case "$1" in
        --expect-version) expect_version="${2:?--expect-version needs a value}"; shift 2 ;;
        --expect-notarized) expect_notarized=1; shift ;;
        --checks-only) checks_only=1; shift ;;
        --expect-app-sha256) expect_app_sha="${2:?--expect-app-sha256 needs a value}"; shift 2 ;;
        -h|--help) sed -n '2,37p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        -*) echo "desktop-smoke: unknown option $1" >&2; exit 2 ;;
        *)
            if [ -z "$dmg" ]; then dmg="$1"
            elif [ -z "$out" ]; then out="$1"
            else echo "desktop-smoke: too many arguments" >&2; exit 2
            fi
            shift ;;
    esac
done
[ -n "$dmg" ] || { echo "usage: ci/desktop-smoke.sh path/to/gideon.dmg [out-dir] [--expect-version X.Y.Z] [--expect-notarized] [--checks-only] [--expect-app-sha256 HASH]" >&2; exit 2; }
[ -f "$dmg" ] || { echo "desktop-smoke: no such file: $dmg" >&2; exit 2; }
dmg="$(cd "$(dirname "$dmg")" && pwd)/$(basename "$dmg")"
out="${out:-${TMPDIR:-/tmp}/gideon-desktop-smoke}"
rm -rf "$out"
mkdir -p "$out"
out="$(cd "$out" && pwd)"

work="$(mktemp -d "${TMPDIR:-/tmp}/gideon-smoke.XXXXXX")"
work="$(cd "$work" && pwd -P)"
mnt="$work/mnt"
mounted=""
app_pid=""

cleanup() {
    status=$?
    if [ -n "$app_pid" ] && kill -0 "$app_pid" 2>/dev/null; then
        kill -TERM "$app_pid" 2>/dev/null
        sleep 2
        kill -KILL "$app_pid" 2>/dev/null
    fi
    if [ -n "$mounted" ]; then
        hdiutil detach "$mnt" -quiet 2>/dev/null || hdiutil detach "$mnt" -force -quiet 2>/dev/null
    fi
    # Keep the launched app's log with the other evidence.
    log="$work/home/Library/Logs/gideon/gideon.log"
    [ -f "$log" ] && cp "$log" "$out/app-launch-gideon.log"
    rm -rf "$work"
    if [ "$status" -eq 0 ]; then
        echo "desktop smoke PASSED (output in $out)"
    else
        echo "desktop smoke FAILED (screenshots and logs in $out)" >&2
    fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM

step() { echo "== $*"; }
die() { echo "FAIL: $*" >&2; exit 1; }

# Nothing the binary or app does should touch the caller's home folder, and
# a GIDEON_LIBRARY from the environment must not steer the default-library
# check.
unset GIDEON_LIBRARY GIDEON_DATA_DIR
HOME_SCRATCH="$work/cli-home"
mkdir -p "$HOME_SCRATCH"

step "verify $(basename "$dmg")"
hdiutil verify "$dmg" >"$out/hdiutil-verify.log" 2>&1 || {
    cat "$out/hdiutil-verify.log" >&2
    die "hdiutil verify failed"
}

if [ -n "$expect_notarized" ]; then
    step "notarization of the .dmg (stapler, spctl)"
    xcrun stapler validate "$dmg" 2>&1 | tee "$out/stapler-validate.log"
    xcrun stapler validate "$dmg" >/dev/null 2>&1 || die "stapler validate: no valid ticket stapled to the .dmg"
    spctl -a -vv -t open --context context:primary-signature "$dmg" >"$out/spctl-dmg.log" 2>&1 || {
        cat "$out/spctl-dmg.log" >&2
        die "spctl rejects the .dmg"
    }
    cat "$out/spctl-dmg.log"
fi

step "mount read-only"
mkdir -p "$mnt"
hdiutil attach -nobrowse -readonly -noautoopen -noverify -mountpoint "$mnt" "$dmg" \
    >"$out/hdiutil-attach.log" 2>&1 || {
    cat "$out/hdiutil-attach.log" >&2
    die "hdiutil attach failed"
}
mounted=1

step "volume contents"
# shellcheck disable=SC2012 # a listing for humans, not parsed
ls -la "$mnt" | tee "$out/volume-contents.txt"
[ -d "$mnt/gideon.app" ] || die "no gideon.app on the volume"
[ -L "$mnt/Applications" ] || die "no Applications link on the volume"
[ "$(readlink "$mnt/Applications")" = /Applications ] ||
    die "Applications link points at $(readlink "$mnt/Applications"), not /Applications"

step "copy gideon.app out (as a drag-install would)"
mkdir -p "$work/install"
ditto "$mnt/gideon.app" "$work/install/gideon.app" || die "copying gideon.app off the volume failed"
hdiutil detach "$mnt" -quiet || die "hdiutil detach failed"
mounted=""
app="$work/install/gideon.app"
bin="$app/Contents/MacOS/gideon"

step "signature and Info.plist"
codesign --verify --deep --strict --verbose=2 "$app" 2>&1 | tee "$out/codesign.log"
codesign --verify --deep --strict "$app" 2>/dev/null || die "codesign --verify failed"
plutil -lint "$app/Contents/Info.plist" || die "Info.plist does not lint"
exe="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist")"
[ "$exe" = gideon ] && [ -x "$bin" ] || die "CFBundleExecutable '$exe' is not an executable in Contents/MacOS"
archs="$(lipo -archs "$bin")"
case " $archs " in *" arm64 "*) ;; *) die "binary is not arm64 (archs: $archs)" ;; esac
plist_version="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app/Contents/Info.plist")"
bin_version="$(HOME="$HOME_SCRATCH" "$bin" --version 2>&1)" || die "gideon --version failed: $bin_version"
echo "bundle version $plist_version; binary: $bin_version; archs: $archs"
if [ -n "$expect_version" ]; then
    [ "$plist_version" = "$expect_version" ] ||
        die "Info.plist version is $plist_version, expected $expect_version"
    [ "$bin_version" = "gideon $expect_version" ] ||
        die "binary reports '$bin_version', expected 'gideon $expect_version'"
fi

if [ -n "$expect_notarized" ]; then
    step "notarization of the app (hardened runtime, spctl)"
    codesign -dv "$app" >"$out/codesign-display.log" 2>&1
    cat "$out/codesign-display.log"
    grep -q 'flags=0x[0-9a-f]*([^)]*runtime' "$out/codesign-display.log" || die "the app is not signed with the hardened runtime"
    spctl -a -vv -t exec "$app" >"$out/spctl-app.log" 2>&1 || {
        cat "$out/spctl-app.log" >&2
        die "spctl rejects gideon.app"
    }
    cat "$out/spctl-app.log"
    grep -q 'source=Notarized Developer ID' "$out/spctl-app.log" ||
        die "spctl does not report gideon.app as 'source=Notarized Developer ID'"
fi

step "app content hash"
# Relative paths and contents of every file in the bundle, in a fixed order.
app_sha="$(cd "$app" && find . -type f | LC_ALL=C sort | while IFS= read -r f; do
    printf '%s  ' "$f"
    shasum -a 256 < "$f" | cut -d' ' -f1
done | shasum -a 256 | cut -d' ' -f1)"
[ -n "$app_sha" ] || die "could not hash gideon.app"
echo "$app_sha" > "$out/app.sha256"
echo "gideon.app content sha256: $app_sha"
if [ -n "$expect_app_sha" ]; then
    [ "$app_sha" = "$expect_app_sha" ] ||
        die "gideon.app differs from the expected one (sha256 $app_sha, expected $expect_app_sha)"
fi

if [ -n "$checks_only" ]; then
    echo "--checks-only: skipping the first frame, the e2e scripts and the app launch"
    exit 0
fi

step "headless first frame (bundled binary)"
python3 "$repo/ci/make_fixture.py" "$work/fixture/Manga" >/dev/null || die "make_fixture.py failed"
# --device pinned: the panel size, not whatever the default window is.
HOME="$HOME_SCRATCH" GIDEON_DATA_DIR="$work/shot-data" "$bin" browse \
    --library "$work/fixture/Manga" --device libra-colour \
    --screenshot "$out/first-frame.png" >"$out/first-frame.log" 2>&1 || {
    cat "$out/first-frame.log" >&2
    die "browse --screenshot failed"
}
dims="$(sips -g pixelWidth -g pixelHeight "$out/first-frame.png" | awk '/pixelWidth/{w=$2} /pixelHeight/{h=$2} END{print w "x" h}')"
echo "first frame: $dims"
[ "$dims" = 1264x1680 ] || die "first frame is $dims, expected 1264x1680"
python3 "$repo/ci/png_colors.py" "$out/first-frame.png" --min 16 || die "first frame is blank"

step "desktop e2e scripts (bundled binary)"
HOME="$HOME_SCRATCH" "$repo/ci/desktop-e2e/run.sh" "$bin" "$out/e2e" || die "desktop e2e scripts failed"

step "launch the app (open -g -n, scratch HOME, no arguments)"
home="$work/home"
mkdir -p "$home"
log="$home/Library/Logs/gideon/gideon.log"
# HOME redirects both the log (~/Library/Logs/gideon) and the default
# library (~/Documents/gideon/Manga); an empty GIDEON_LIBRARY counts as
# unset, so a value in the launchd environment can't leak in.
open -g -n "$app" --env HOME="$home" --env GIDEON_DATA_DIR="$home/data" --env GIDEON_LIBRARY= ||
    die "open failed"
i=0
until grep -q 'gideon .* starting (pid [0-9]*' "$log" 2>/dev/null; do
    i=$((i + 1))
    [ "$i" -le 60 ] || die "no 'starting' line in the scratch gideon.log after 30s"
    sleep 0.5
done
app_pid="$(sed -n 's/.* starting (pid \([0-9]*\),.*/\1/p' "$log" | tail -1)"
grep 'starting (pid' "$log"
[ -n "$app_pid" ] || die "couldn't read the app's pid from gideon.log"
i=0
until [ -d "$home/Documents/gideon/Manga" ]; do
    i=$((i + 1))
    [ "$i" -le 30 ] || die "default library $home/Documents/gideon/Manga was not created"
    sleep 0.5
done
echo "default library created: <scratch home>/Documents/gideon/Manga"
# Still running a moment later: it got past startup instead of crashing.
sleep 2
kill -0 "$app_pid" 2>/dev/null || die "the app (pid $app_pid) exited on its own after launch"

step "quit the app"
gone() { ! kill -0 "$app_pid" 2>/dev/null; }
wait_gone() {
    i=0
    while ! gone; do
        i=$((i + 1))
        [ "$i" -le "$1" ] || return 1
        sleep 0.5
    done
}
how=""
# AppleScript quit addresses every instance with this bundle id, so use it
# only when the instance we launched is the only gideon running.
if [ "$(pgrep -x gideon | wc -l | tr -d ' ')" = 1 ]; then
    osascript -e 'quit app id "io.github.evanspn.gideon"' >"$out/osascript.log" 2>&1 &
    osa=$!
    if wait_gone 20; then how="AppleScript quit"; fi
    kill "$osa" 2>/dev/null
    wait "$osa" 2>/dev/null
fi
if [ -z "$how" ]; then
    kill -TERM "$app_pid" 2>/dev/null
    wait_gone 20 && how="SIGTERM"
fi
[ -n "$how" ] || die "the app (pid $app_pid) did not exit after quit and SIGTERM"
echo "app exited ($how)"
app_pid=""
