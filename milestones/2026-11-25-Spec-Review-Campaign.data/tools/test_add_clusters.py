#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for add_clusters.py (pure functions; the git and file steps are exercised by the campaign)."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import add_clusters as ac  # noqa: E402

T = {"name": "t", "persona": "p", "files": {"/m.git": [["a.md", 1]]}, "primer": {"x": 1}, "seams": ["s"],
     "flags": ["f"], "resolved_at": [{"repo": "/m.git", "ref": "latest", "commit": "old", "date": "d0"}]}


class Build(unittest.TestCase):
    def test_new_cluster_has_its_files_pin_and_no_primer_or_seams(self):
        c = ac.build_cluster(T, {"name": "n", "persona": "X architect", "paths": ["spec/A.md", "m/B.org"]}, ("new", "d1"))
        self.assertEqual(c["files"], {"/m.git": [["spec/A.md", 0], ["m/B.org", 0]]})
        self.assertEqual((c["primer"], c["seams"], c["flags"]), ({}, [], []))
        self.assertEqual(c["resolved_at"][0]["commit"], "new")
        self.assertEqual(T["files"], {"/m.git": [["a.md", 1]]})  # the template is untouched

    def test_prompt_persona_and_neighbours_are_replaced(self):
        text = "Review as this kind of expert: OS thing.\nMaterial. Neighbouring clusters, by name only, so that: a, b.\nrest"
        out = ac.adapt_prompt(text, "mobile architect", ["x", "y"])
        self.assertIn("expert: mobile architect.\n", out)
        self.assertIn("so that: x, y.\n", out)
        self.assertTrue(out.endswith("rest"))


if __name__ == "__main__":
    unittest.main()
