#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for changed_since_review.py. No mocks: a real bare repository and a real report.json."""
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import changed_since_review as cs  # noqa: E402
import round2_candidates as rc  # noqa: E402

ENV = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t",
       "GIT_COMMITTER_EMAIL": "t@t", "PATH": os.environ["PATH"]}


def git(d, *a):
    subprocess.run(["git", "-C", str(d), *a], check=True, capture_output=True, env=ENV)


class Changed(unittest.TestCase):
    def test_a_cluster_whose_file_changed_after_packing_is_listed(self):
        with tempfile.TemporaryDirectory() as t:
            r = Path(t) / "repo"
            r.mkdir()
            git(r, "init", "-q", "-b", "main")
            (r / "A.md").write_text("one")
            (r / "B.md").write_text("two")
            git(r, "add", "-A")
            git(r, "commit", "-qm", "1")
            blobs = {p: v[:12] for p, v in rc.blobs_at(r, "main", ["A.md", "B.md"]).items()}
            for name in ("clean", "dirty"):
                d = Path(t) / "root" / "bundles" / name
                d.mkdir(parents=True)
                (d / "report.json").write_text(json.dumps({"snapshots": {"x": {
                    "checkout": str(r), "ref": "main",
                    "blobs": blobs if name == "clean" else {**blobs, "A.md": "000000000000"}}}}))
            self.assertEqual(cs.changed_clusters(Path(t) / "root", refresh=False),
                             {"dirty": {str(r): {"A.md": "changed"}}})


if __name__ == "__main__":
    unittest.main()
