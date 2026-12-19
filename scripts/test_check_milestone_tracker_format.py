#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Exercise the milestone tracker guard against a real Git index and tree."""

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from scripts.hook_test_env import scrubbed_git_env

ROOT = Path(__file__).resolve().parents[1]
GUARD = ROOT / "scripts/hooks/check_milestone_tracker_format.py"


class MilestoneTrackerFormatTest(unittest.TestCase):
    def setUp(self) -> None:
        fixture = tempfile.TemporaryDirectory()
        self.addCleanup(fixture.cleanup)
        self.repo = Path(fixture.name)
        test_name = self.id().rsplit(".", 1)[-1]
        fd, log_path = tempfile.mkstemp(prefix=f"{test_name}-", suffix=".log")
        os.close(fd)
        self.log = Path(log_path)
        self.git("init", "--quiet", "--template=")

    def run_logged(
        self, *args: str, **extra_env: str
    ) -> subprocess.CompletedProcess[str]:
        result = subprocess.run(
            args,
            cwd=self.repo,
            env={**scrubbed_git_env(), **extra_env},
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        with self.log.open("a", encoding="utf-8") as log:
            log.write(f"{args!r}: exit {result.returncode}\n")
            log.write(result.stdout)
            log.write(result.stderr)
        return result

    def log_details(self) -> str:
        return f"{self.log} ({self.log.stat().st_size} bytes)"

    def git(self, *args: str) -> str:
        result = self.run_logged("git", *args)
        self.assertEqual(result.returncode, 0, self.log_details())
        return result.stdout.strip()

    def create(self, path: str) -> None:
        file = self.repo / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text("test fixture\n", encoding="utf-8")

    def assert_rejected(self, path: str, **extra_env: str) -> None:
        result = self.run_logged(sys.executable, str(GUARD), **extra_env)
        self.assertEqual(result.returncode, 1, self.log_details())
        self.assertIn(path, result.stderr, self.log_details())
        self.assertIn(".milestones.org or .plan.org", result.stderr, self.log_details())

    def test_root_tracker_is_rejected(self) -> None:
        path = "milestones/legacy.status.md"
        self.create(path)
        self.git("add", "--", path)
        self.assert_rejected(path)

    def test_nested_tracker_is_rejected(self) -> None:
        path = "milestones/nested/deeper/legacy tracker.status.md"
        self.create(path)
        self.git("add", "--", path)
        self.assert_rejected(path)

    def test_org_and_archived_markdown_are_accepted(self) -> None:
        for path in (
            "milestones/current.milestones.org",
            "milestones/nested/current.plan.org",
            "docs/archive/milestone-status/history.status.md",
        ):
            self.create(path)
        self.git("add", "--all")
        self.create("milestones/untracked.status.md")

        result = self.run_logged(sys.executable, str(GUARD))
        self.assertEqual(result.returncode, 0, self.log_details())

    def test_push_checks_the_target_tree(self) -> None:
        path = "milestones/committed.status.md"
        self.create(path)
        self.git("add", "--", path)
        self.git(
            "-c", "user.name=Test",
            "-c", "user.email=test@example.invalid",
            "-c", "commit.gpgsign=false",
            "commit", "-qm", "Fixture",
        )
        rev = self.git("rev-parse", "HEAD")
        self.git("rm", "--", path)

        self.assert_rejected(path, PRE_COMMIT_TO_REF=rev)


    def test_outer_prek_refs_do_not_reach_the_fixture(self) -> None:
        # prek exports the range it checks to every hook it runs, so under
        # `prek run --to-ref` or a push this suite starts with the OUTER
        # repository's commits in PRE_COMMIT_*. The guard reads
        # PRE_COMMIT_TO_REF; handed through, it would list a commit the
        # fixture does not contain and die with git's exit 128. The fixture's
        # own index must decide, as it does under a plain `git commit`.
        path = "milestones/legacy.status.md"
        self.create(path)
        self.git("add", "--", path)
        outer_run = {
            "PRE_COMMIT_FROM_REF": "1" * 40,
            "PRE_COMMIT_TO_REF": "2" * 40,
            "PRE_COMMIT_REMOTE_NAME": "origin",
            "PRE_COMMIT_REMOTE_BRANCH": "refs/heads/agents",
        }
        with mock.patch.dict(os.environ, outer_run):
            self.assert_rejected(path)
            self.assertFalse(
                [key for key in scrubbed_git_env() if key.startswith("PRE_COMMIT_")]
            )

if __name__ == "__main__":
    unittest.main()
