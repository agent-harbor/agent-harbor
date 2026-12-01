#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for the pure parts of deferred_driver.py (batch choice); the launch and collect steps run the
real fleet tools and are exercised by the campaign itself, not mocked here."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import deferred_driver as d  # noqa: E402


class Slugs(unittest.TestCase):
    def test_next_number_is_the_largest_used_not_the_row_count(self):
        rows = [["d001", "h", "p", "b", "x"], ["d083", "h", "p", "b", "x"], ["d084b", "h", "p", "b", "x"]]
        self.assertEqual(d.next_number(rows), 84)
        self.assertEqual(d.next_number([["r15d007", "h", "p", "b", "x"], ["r15d012b", "h", "p", "b", "x"]]), 12)
        self.assertEqual(d.next_number([]), 0)


class Choice(unittest.TestCase):
    def test_started_batches_are_not_pending(self):
        b = [["p", "batch-001"], ["p", "batch-002"]]
        self.assertEqual(d.pending(b, [["d001", "h", "p", "batch-001", "running"]]), [["p", "batch-002"]])

    def test_project_limit_and_least_loaded_host(self):
        run = [["d1", "h1", "p", "batch-001", "running"], ["d2", "h1", "q", "batch-001", "running"]]
        self.assertEqual(d.choose(["p", "batch-002"], run, ["h1", "h2"], 2), "h2")
        run.append(["d3", "h2", "p", "batch-002", "running"])
        self.assertIsNone(d.choose(["p", "batch-003"], run, ["h1", "h2"], 2))
        self.assertIsNone(d.choose(["r", "batch-001"], run, [], 2))


if __name__ == "__main__":
    unittest.main()
