#!/usr/bin/env python3
"""Tests for release_platforms.py. Offline; run directly."""
import unittest

from release_platforms import needs_release, reaches


def platforms(*paths):
    return (needs_release(paths, "kobo"), needs_release(paths, "macos"))


class ReleasePlatforms(unittest.TestCase):
    def test_shared_crates_release_both(self):
        self.assertEqual(platforms("crates/gideon-sync/src/account.rs"), (True, True))
        self.assertEqual(platforms("Cargo.lock"), (True, True))
        self.assertEqual(platforms(".github/workflows/release.yml"), (True, True))

    def test_desktop_only_code_releases_only_the_mac(self):
        self.assertEqual(platforms("crates/gideon-app/src/ui/desk/library.rs"), (False, True))
        self.assertEqual(platforms("crates/gideon-app/src/desktop.rs",
                                   "scripts/package-macos.sh"), (False, True))

    def test_kobo_only_code_releases_only_the_kobo(self):
        self.assertEqual(platforms("crates/gideon-device/src/kobo.rs"), (True, False))
        self.assertEqual(platforms("installer/gideon-launch.sh"), (True, False))

    def test_a_merge_touching_both_releases_both(self):
        self.assertEqual(platforms("installer/install.sh",
                                   "crates/gideon-app/src/ui/desk.rs"), (True, True))

    def test_non_shipping_files_release_nothing(self):
        self.assertEqual(platforms("web/app.js", "docs/SYNC.md", "README.md",
                                   "supabase/migrations/0011_x.sql",
                                   ".github/workflows/ci.yml"), (False, False))
        self.assertEqual(platforms(), (False, False))

    def test_unknown_files_release_both(self):
        # A new top-level file nobody classified: shipping errs on the safe side.
        self.assertEqual(platforms("assets/new-font.ttf"), (True, True))

    def test_crate_files_outside_the_desktop_list_are_shared(self):
        # Only the listed desktop files are Mac-only; the rest of gideon-app
        # is in the Kobo binary too.
        self.assertTrue(reaches("crates/gideon-app/src/ui/mod.rs", "kobo"))
        self.assertTrue(reaches("crates/gideon-app/src/ui/mod.rs", "macos"))


if __name__ == "__main__":
    unittest.main()
