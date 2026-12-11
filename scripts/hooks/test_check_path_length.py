#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for scripts/hooks/check_path_length.py. No mocks: the last test runs
the hook against this repository's real index."""

from __future__ import annotations

import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts" / "hooks"))

import check_path_length as hook  # noqa: E402


class TooLongTest(unittest.TestCase):
    def test_limit_fits_todays_runner_prefix(self) -> None:
        prefix = "C:\\actions-runner\\_work\\agent-harbor\\agent-harbor\\"
        self.assertLess(len(prefix) + hook.MAX_PATH_LENGTH, 260)

    def test_path_at_the_limit_passes(self) -> None:
        self.assertEqual(hook.too_long(["a" * hook.MAX_PATH_LENGTH]), [])

    def test_path_over_the_limit_is_reported(self) -> None:
        long_path = "issues/" + "x" * hook.MAX_PATH_LENGTH
        self.assertEqual(hook.too_long(["short", long_path]), [long_path])

    def test_the_issue_that_broke_checkout_is_refused(self) -> None:
        # The 214-character name release dry run 47466000352 failed on.
        name = (
            "issues/2026-11-30-acs-areq1-says-a-version-with-no-row-is-switched-"
            "by-rule-4-and-every-row-carries-its-rule-evidence-while-no-row-"
            "records-an-intervention-and-measurement-says-an-uncovered-version-"
            "is-substituted.org"
        )
        self.assertEqual(len(name), 214)
        self.assertEqual(hook.too_long([name]), [name])

    def test_this_repository_passes(self) -> None:
        result = subprocess.run(
            [sys.executable, str(ROOT / "scripts/hooks/check_path_length.py")],
            cwd=ROOT,
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
