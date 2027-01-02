#!/usr/bin/env python3
"""Which platforms a release has to ship, from the files changed since each
platform's last release.

Usage: release_platforms.py PLATFORM < changed-files
  PLATFORM is "kobo" or "macos". Prints "true" when any changed file reaches
  that platform's shipped build, "false" otherwise.

The release workflow runs this once per platform, each against the diff
since that platform's own last release (the newest release carrying its
asset), so a platform that missed a release catches up on the next one.

A file reaches a platform unless it is known not to:
  * shared code (crates, Cargo.toml/lock, the release workflow itself)
    reaches both;
  * desktop-only files reach only the Mac, Kobo-only files only the Kobo;
  * files that ship in neither build (web, docs, other workflows, tooling)
    reach nothing;
  * anything not listed reaches both. Releasing a platform needlessly costs a
    build; missing one ships a stale binary, so an unknown file errs on
    shipping.

Keep the desktop-only list in step with ci.yml's product filters and
post-merge.yml's paths-ignore.
"""
import sys
from fnmatch import fnmatchcase

# Desktop-only code and the Mac packaging. cfg'd out of the armv7 binary or
# only used by the desktop build.
MAC_ONLY = [
    "crates/gideon-app/src/desktop.rs",
    "crates/gideon-app/src/desktop_script.rs",
    "crates/gideon-app/src/desktop_menu.rs",
    "crates/gideon-app/src/desktop/*",
    "crates/gideon-app/src/ui/desk.rs",
    "crates/gideon-app/src/ui/desk/*",
    "crates/gideon-app/src/ui/tests/desk_*.rs",
    "crates/gideon-device/src/desktop.rs",
    "ci/desktop-e2e/*",
    "ci/desktop-smoke.sh",
    "ci/png_colors.py",
    "scripts/package-macos.sh",
    "scripts/make-dmg.sh",
    "scripts/make-icon.py",
    "scripts/notarize-macos.sh",
    "scripts/install-macos.sh",
    "scripts/desktop.sh",
]

# Kobo-only code, the installer that ships in the bundle, and the Kobo
# release's own build and tests.
KOBO_ONLY = [
    "crates/gideon-device/src/kobo.rs",
    "crates/gideon-device/src/kobo_input.rs",
    "installer/*",
    "Cross.toml",
    "ci/qemu_integration.sh",
    "ci/installer_test.sh",
    "ci/nickelmenu_test.sh",
    "ci/launch_nm_test.sh",
    "scripts/wn2stardict.py",
]

# Ships in neither build.
NEITHER = [
    "web/*",
    "api/*",
    "vercel.json",
    "docs/*",
    "*.md",
    "LICENSE",
    "supabase/*",
    "mcp/*",
    ".mcp.json",
    ".claude/*",
    ".gitignore",
    ".vercelignore",
    ".github/CODEOWNERS",
    ".github/dependabot.yml",
    ".github/workflows/ci.yml",
    ".github/workflows/post-merge.yml",
    ".github/workflows/deploy-web.yml",
    ".github/workflows/retry-no-runner.yml",
    "ci/rerun_no_runner*.py",
    "ci/release_platforms*.py",
    "ci/make_fixture.py",
]


def _matches(path, patterns):
    # fnmatch's "*" crosses "/", so "web/*" covers the whole tree.
    return any(fnmatchcase(path, p) for p in patterns)


def reaches(path, platform):
    """Does a change to `path` reach `platform`'s shipped build?"""
    if _matches(path, MAC_ONLY):
        return platform == "macos"
    if _matches(path, KOBO_ONLY):
        return platform == "kobo"
    if _matches(path, NEITHER):
        return False
    return True


def needs_release(paths, platform):
    return any(reaches(p, platform) for p in paths)


def main(argv):
    if len(argv) != 2 or argv[1] not in ("kobo", "macos"):
        print(__doc__, file=sys.stderr)
        return 2
    paths = [line.strip() for line in sys.stdin if line.strip()]
    print("true" if needs_release(paths, argv[1]) else "false")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
