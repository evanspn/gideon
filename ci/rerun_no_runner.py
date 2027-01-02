#!/usr/bin/env python3
"""Re-run Release and CI runs that failed only because no runner turned up.

GitHub gives up on a job it can't find a hosted runner for after about 15
minutes: the job is "cancelled" without ever starting, and the run fails.
Nothing is wrong with the code, so the run just needs another go later.
.github/workflows/retry-no-runner.yml calls this on a schedule.

A run is re-run only if EVERY job that didn't pass was never started and
carries GitHub's "not acquired by Runner" annotation. One job that ran and
failed, or that a person cancelled, and the run is left alone.

    ci/rerun_no_runner.py [--dry-run]

Needs `gh` (GH_TOKEN) and GITHUB_REPOSITORY.
"""
import json
import os
import subprocess
import sys
from datetime import datetime, timedelta, timezone
from urllib.parse import quote

NO_RUNNER = "not acquired by Runner"
MAX_AGE = timedelta(hours=24)
# GitHub allows 50 re-runs of a run; stop well short, so a person still can.
MAX_ATTEMPTS = 20


def parse_time(text):
    return datetime.fromisoformat(text.replace("Z", "+00:00"))


def backoff(attempt):
    """How long to leave a run alone after its `attempt`th try failed."""
    return timedelta(minutes=min(15 * attempt, 120))


def not_yet(run, now):
    """Why `run` can't be retried now, from the run alone; None if it can."""
    if run["status"] != "completed":
        return "still running"
    # A run somebody cancelled concludes "cancelled", not "failure".
    if run["conclusion"] != "failure":
        return f"concluded {run['conclusion']}"
    if now - parse_time(run["created_at"]) > MAX_AGE:
        return "too old"
    if run["run_attempt"] >= MAX_ATTEMPTS:
        return f"gave up after {run['run_attempt']} attempts"
    if now - parse_time(run["updated_at"]) < backoff(run["run_attempt"]):
        return f"attempt {run['run_attempt']} failed too recently"
    return None


def real_failure(jobs, annotations):
    """The first job that failed for any reason but a missing runner, or None.

    `annotations(job)` returns the job's annotation messages."""
    unfinished = [j for j in jobs if j["conclusion"] not in ("success", "skipped")]
    if not unfinished:
        return "no failed job found"
    for job in unfinished:
        if job.get("runner_name") or job.get("steps"):
            return f"{job['name']}: ran and ended in {job['conclusion']}"
        if not any(NO_RUNNER in message for message in annotations(job)):
            return f"{job['name']}: {job['conclusion']}, but not for want of a runner"
    return None


class GitHub:
    def __init__(self, repo):
        self.repo = repo

    def _api(self, path, *args):
        done = subprocess.run(
            ["gh", "api", f"repos/{self.repo}/{path}", *args],
            check=True, capture_output=True, text=True,
        )
        return json.loads(done.stdout) if done.stdout.strip() else None

    def runs(self, workflow):
        """The workflow's latest runs, newest first."""
        return self._api(f"actions/workflows/{workflow}/runs?per_page=50")["workflow_runs"]

    def jobs(self, run):
        return self._api(f"actions/runs/{run['id']}/jobs?per_page=100")["jobs"]

    def annotations(self, job):
        return [a["message"] for a in self._api(f"check-runs/{job['id']}/annotations")]

    def is_current(self, run):
        """Is the run's commit still what its branch or open PR points at?"""
        branch = run["head_branch"]
        if run["event"] == "pull_request":
            owner = (run.get("head_repository") or {}).get("owner", {}).get("login")
            if not owner:
                return False  # the fork is gone
            pulls = self._api(f"pulls?state=open&head={quote(f'{owner}:{branch}')}")
            return any(p["head"]["sha"] == run["head_sha"] for p in pulls)
        # Unlike branches/<name>, this answers [] for a deleted branch.
        refs = self._api(f"git/matching-refs/heads/{quote(branch)}")
        return any(r["ref"] == f"refs/heads/{branch}" and r["object"]["sha"] == run["head_sha"]
                   for r in refs)

    def rerun_failed(self, run):
        self._api(f"actions/runs/{run['id']}/rerun-failed-jobs", "-X", "POST")


def release_candidates(runs):
    """The newest Release run, unless one is active.

    Release runs share a concurrency group, and queueing a second one cancels
    whichever was waiting. Older runs are never retried: a later run has
    released their changes, perhaps under the very version they picked."""
    if any(r["status"] != "completed" for r in runs):
        return []
    return [r for r in runs if r["conclusion"] != "skipped"][:1]


def sweep(github, now, dry_run=False, log=print):
    """Look at every candidate once. Returns the ids of the runs re-run."""
    rerun = []

    def consider(run, must_be_current):
        reason = not_yet(run, now)
        if reason is None and must_be_current and not github.is_current(run):
            reason = "its branch has moved on"
        if reason is None:
            reason = real_failure(github.jobs(run), github.annotations)
        label = f"{run['name']} {run['id']} ({run['head_branch']} {run['head_sha'][:7]})"
        if reason:
            log(f"leave  {label}: {reason}")
            return
        log(f"{'would re-run' if dry_run else 're-run'} {label}: no runner")
        if not dry_run:
            github.rerun_failed(run)
        rerun.append(run["id"])

    # The release first: it is the one people are waiting for. Main may have
    # moved on without a new Release run (a docs-only merge starts none).
    for run in release_candidates(github.runs("release.yml")):
        consider(run, must_be_current=False)
    for run in github.runs("ci.yml"):
        # Passed and stale runs are most of the list; don't log each.
        fresh = now - parse_time(run["created_at"]) <= MAX_AGE
        if run["conclusion"] == "failure" and fresh:
            consider(run, must_be_current=True)
    return rerun


def main():
    try:
        sweep(GitHub(os.environ["GITHUB_REPOSITORY"]), datetime.now(timezone.utc),
              dry_run="--dry-run" in sys.argv[1:])
    except subprocess.CalledProcessError as e:
        sys.exit(f"{' '.join(e.cmd)}: {e.stderr.strip()}")


if __name__ == "__main__":
    main()
