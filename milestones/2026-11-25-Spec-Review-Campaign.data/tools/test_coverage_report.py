#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for coverage_report.py. No mocks: a real throwaway git repository and literal tables."""
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import coverage_report as cr  # noqa: E402

ENV = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t",
       "GIT_COMMITTER_EMAIL": "t@t", "PATH": os.environ["PATH"]}


class Coverage(unittest.TestCase):
    def test_only_documents_are_listed(self):
        with tempfile.TemporaryDirectory() as t:
            r = Path(t)
            subprocess.run(["git", "-C", t, "init", "-q", "-b", "main"], check=True, env=ENV)
            (r / "specs").mkdir()
            (r / "specs" / "A.md").write_text("x" * 40)
            (r / "specs" / "B.org").write_text("y")
            (r / "code.py").write_text("z")
            subprocess.run(["git", "-C", t, "add", "-A"], check=True, env=ENV)
            subprocess.run(["git", "-C", t, "commit", "-qm", "c"], check=True, env=ENV)
            self.assertEqual(cr.tree_docs(r, "main"), {"specs/A.md": 0, "specs/B.org": 0})

    def test_covered_paths_separate_reviewed_from_unreviewed_clusters(self):
        table = {"clusters": [
            {"status": "ready", "files": {"~/r": [["a.md", 1]]}, "primer": {"~/r": [["p.md", 1]]}},
            {"status": "skip", "files": {"~/r": [["b.md", 1], ["a.md", 1]]}}]}
        live, other = cr.covered_paths(table)
        self.assertEqual(live["~/r"], {"a.md", "p.md"})
        self.assertEqual(other["~/r"], {"b.md"})

    def test_uncovered_rows_carry_category_and_note(self):
        rows = cr.uncovered({"specs/A.md": 400, "README.md": 40, "specs/B.md": 80}, {"specs/A.md"}, {"specs/B.md"})
        self.assertEqual([(r["path"], r["category"], r["note"]) for r in rows],
                         [("README.md", "boilerplate", ""), ("specs/B.md", "spec-like", "only-in-unreviewed-cluster")])


if __name__ == "__main__":
    unittest.main()
