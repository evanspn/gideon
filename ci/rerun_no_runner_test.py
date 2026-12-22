#!/usr/bin/env python3
"""Tests for rerun_no_runner.py. Offline; run directly.

The job and annotation shapes are copied from real runs: 51077828332 (no Mac
runner, three times over) and 51069793495 (a genuine smoke-test failure)."""
import unittest
from datetime import datetime, timedelta, timezone

from rerun_no_runner import MAX_ATTEMPTS, backoff, release_candidates, sweep

NOW = datetime(2026, 12, 22, 18, 0, tzinfo=timezone.utc)
CAPACITY = "Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times."

PASSED = {"id": 1, "name": "Build Kobo release assets", "conclusion": "success",
          "runner_name": "GitHub Actions 1000005632", "steps": [{}] * 20}
NO_MAC = {"id": 157842048406, "name": "Build and smoke-test the macOS .dmg",
          "conclusion": "cancelled", "runner_name": "", "steps": []}
SKIPPED = {"id": 157853951830, "name": "Publish GitHub Release",
           "conclusion": "skipped", "runner_name": None, "steps": []}
SMOKE_FAILED = {"id": 157687333557, "name": "macOS desktop build", "conclusion": "failure",
                "runner_name": "GitHub Actions 1000005601", "steps": [{}] * 16}
CANCELLED_IN_QUEUE = {"id": 7, "name": "macOS desktop build", "conclusion": "cancelled",
                      "runner_name": "", "steps": []}

ANNOTATIONS = {
    NO_MAC["id"]: ["The job was not acquired by Runner of type hosted even after multiple attempts", CAPACITY],
    # The capacity notice is on jobs that did run too: it proves nothing.
    SMOKE_FAILED["id"]: ["Process completed with exit code 1.", CAPACITY],
    CANCELLED_IN_QUEUE["id"]: ["The run was canceled by @someone.", CAPACITY],
}


def run(id, name="Release", **over):
    return {"id": id, "name": name, "event": "push", "head_branch": "main",
            "head_sha": "39942376c676", "status": "completed", "conclusion": "failure",
            "run_attempt": 1, "created_at": "2026-12-22T14:07:45Z",
            "updated_at": "2026-12-22T17:02:51Z", **over}


class FakeGitHub:
    def __init__(self, release=(), ci=(), jobs=None, current=True):
        self.lists = {"release.yml": list(release), "ci.yml": list(ci)}
        self.job_lists, self.current, self.rerun = jobs or {}, current, []

    def runs(self, workflow):
        return self.lists[workflow]

    def jobs(self, run):
        return self.job_lists[run["id"]]

    def annotations(self, job):
        return ANNOTATIONS.get(job["id"], [])

    def is_current(self, run):
        return self.current

    def rerun_failed(self, run):
        self.rerun.append(run["id"])


def swept(github, **kw):
    sweep(github, NOW, log=lambda _: None, **kw)
    return github.rerun


class WhatIsRetried(unittest.TestCase):
    def one(self, jobs, **over):
        return swept(FakeGitHub([run(1, **over)], jobs={1: jobs}))

    def test_a_run_that_never_got_a_runner(self):
        self.assertEqual(self.one([PASSED, NO_MAC, SKIPPED]), [1])

    def test_not_a_job_that_ran_and_failed(self):
        self.assertEqual(self.one([PASSED, SMOKE_FAILED]), [])

    def test_not_a_real_failure_beside_a_missing_runner(self):
        self.assertEqual(self.one([NO_MAC, SMOKE_FAILED]), [])
        self.assertEqual(self.one([SMOKE_FAILED, NO_MAC]), [])

    def test_not_a_job_a_person_cancelled_while_it_queued(self):
        self.assertEqual(self.one([PASSED, CANCELLED_IN_QUEUE]), [])

    def test_not_a_cancelled_run(self):
        self.assertEqual(self.one([NO_MAC], conclusion="cancelled"), [])

    def test_not_a_failure_with_no_failed_job(self):
        self.assertEqual(self.one([PASSED]), [])

    def test_not_for_ever(self):
        self.assertEqual(self.one([NO_MAC], run_attempt=MAX_ATTEMPTS), [])
        self.assertEqual(self.one([NO_MAC], created_at="2026-12-21T17:59:59Z"), [])

    def test_retries_space_out(self):
        minutes = [backoff(n) // timedelta(minutes=1) for n in (1, 2, 8, 19)]
        self.assertEqual(minutes, [15, 30, 120, 120])
        # Failed 57 minutes ago.
        self.assertEqual(self.one([NO_MAC], run_attempt=3), [1])
        self.assertEqual(self.one([NO_MAC], run_attempt=4), [])

    def test_a_dry_run_changes_nothing(self):
        github = FakeGitHub([run(1)], jobs={1: [NO_MAC]})
        self.assertEqual(swept(github, dry_run=True), [])


class WhichRuns(unittest.TestCase):
    def test_only_the_newest_release(self):
        github = FakeGitHub([run(2), run(1)], jobs={1: [NO_MAC], 2: [NO_MAC]})
        self.assertEqual(swept(github), [2])

    def test_no_old_release_once_a_newer_one_is_out(self):
        self.assertEqual(swept(FakeGitHub([run(2, conclusion="success"), run(1)],
                                          jobs={1: [NO_MAC], 2: [PASSED]})), [])

    def test_a_skipped_release_does_not_hide_the_stuck_one(self):
        runs = [run(2, conclusion="skipped"), run(1)]
        self.assertEqual([r["id"] for r in release_candidates(runs)], [1])

    def test_never_while_a_release_is_active(self):
        for status in ("queued", "pending", "waiting", "in_progress"):
            github = FakeGitHub([run(2, status=status, conclusion=None), run(1)],
                                jobs={1: [NO_MAC], 2: []})
            self.assertEqual(swept(github), [], status)

    def test_a_release_survives_a_docs_only_merge_after_it(self):
        github = FakeGitHub([run(1)], jobs={1: [NO_MAC]}, current=False)
        self.assertEqual(swept(github), [1])

    def test_every_stuck_ci_run(self):
        ci = [run(4, "CI"), run(3, "CI", conclusion="success"), run(2, "CI")]
        github = FakeGitHub(ci=ci, jobs={4: [NO_MAC], 2: [NO_MAC]})
        self.assertEqual(swept(github), [4, 2])

    def test_not_a_commit_its_branch_has_left_behind(self):
        github = FakeGitHub(ci=[run(1, "CI")], jobs={1: [NO_MAC]}, current=False)
        self.assertEqual(swept(github), [])


if __name__ == "__main__":
    unittest.main()
