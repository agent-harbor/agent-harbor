#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for make_round4.repin. No mocks: a pure function over literals."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import make_round4 as m  # noqa: E402


class Repin(unittest.TestCase):
    def test_commit_and_date_move_and_the_input_is_untouched(self):
        c = {"name": "x", "resolved_at": [{"repo": "/m/a.git", "ref": "agents", "commit": "old", "date": "d0"}]}
        out = m.repin(c, {"/m/a.git": ("new", "d1")})
        self.assertEqual(out["resolved_at"][0]["commit"], "new")
        self.assertEqual(out["resolved_at"][0]["date"], "d1")
        self.assertEqual(c["resolved_at"][0]["commit"], "old")


if __name__ == "__main__":
    unittest.main()
