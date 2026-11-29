#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for make_round2_table.retarget. No mocks: a pure function over plain dicts."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import make_round2_table as m  # noqa: E402


class Retarget(unittest.TestCase):
    def test_checkouts_become_mirrors_and_commits_are_repinned(self):
        c = {"name": "x", "source_checkout": "~/m/s", "files": {"~/m/s": [["a.md", 1]]},
             "resolved_at": [{"repo": "~/m/s", "ref": "origin/latest", "commit": "old", "date": "d0"}]}
        out = m.retarget(c, {"~/m/s": ("/mir/s.git", "latest")}, {"/mir/s.git": ("new", "d1")})
        self.assertEqual(out["files"], {"/mir/s.git": [["a.md", 1]]})
        self.assertEqual(out["resolved_at"], [{"repo": "/mir/s.git", "ref": "latest",
                                               "commit": "new", "date": "d1"}])
        self.assertEqual(c["source_checkout"], "~/m/s")  # the input is untouched


if __name__ == "__main__":
    unittest.main()
