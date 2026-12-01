#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for round2_candidates.py.

No mocks. The comparison is a pure function over two path-to-blob maps, tested directly. The git
part is tested against a real throwaway repository created with the git binary in a temporary
directory (a work repository plus a bare mirror cloned from it), so the tests exercise the real
`ls-tree` output format.
"""
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import round2_candidates as rc  # noqa: E402


def git(cwd, *args):
    subprocess.run(["git", "-C", str(cwd), *args], check=True, capture_output=True, text=True,
                   env={"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t",
                        "GIT_COMMITTER_EMAIL": "t@t", "PATH": "/usr/bin:/bin:/usr/local/bin:"
                        + str(Path(subprocess.run(["which", "git"], capture_output=True, text=True)
                                   .stdout.strip()).parent), "HOME": str(cwd)})


class Compare(unittest.TestCase):
    def test_changed_added_and_missing_files_are_reported(self):
        old = {"a.md": "aaaaaaaaaaaa", "b.md": "bbbbbbbbbbbb", "c.md": "cccccccccccc"}
        new = {"a.md": "aaaaaaaaaaaa" + "0" * 28, "b.md": "dddddddddddd" + "0" * 28}  # c.md gone
        self.assertEqual(rc.changed(old, new), {"b.md": "changed", "c.md": "missing"})

    def test_only_the_first_twelve_hex_digits_are_compared(self):
        self.assertEqual(rc.changed({"a.md": "abcdef012345"}, {"a.md": "abcdef012345" + "f" * 28}), {})


class Git(unittest.TestCase):
    def test_blobs_of_a_mirror_ref_and_changed_files_end_to_end(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            work = tmp / "work"
            work.mkdir()
            git(work, "init", "-q", "-b", "main")
            (work / "spec").mkdir()
            (work / "spec" / "A.md").write_text("one\n")
            (work / "spec" / "B.md").write_text("two\n")
            git(work, "add", "-A")
            git(work, "commit", "-q", "-m", "first")
            old = rc.blobs_at(work, "HEAD", ["spec/A.md", "spec/B.md"])
            (work / "spec" / "B.md").write_text("two changed\n")
            git(work, "commit", "-qam", "second")
            mirror = tmp / "m.git"
            rc.ensure_mirror(str(work), mirror)
            self.assertTrue(mirror.is_dir())
            new = rc.blobs_at(mirror, "main", ["spec/A.md", "spec/B.md", "spec/C.md"])
            self.assertEqual(rc.changed({k: v[:12] for k, v in old.items()}, new),
                             {"spec/B.md": "changed"})
            self.assertNotIn("spec/C.md", new)  # a path absent at the ref is simply not listed


class Candidates(unittest.TestCase):
    def test_a_cluster_is_a_candidate_when_any_snapshot_file_changed(self):
        report = {"snapshots": {"x": {"checkout": "~/c", "ref": "origin/latest",
                                      "blobs": {"a.md": "aaaaaaaaaaaa", "b.md": "bbbbbbbbbbbb"}}}}
        new = {("~/c", "origin/latest"): {"a.md": "aaaaaaaaaaaa" + "0" * 28,
                                          "b.md": "cccccccccccc" + "0" * 28}}
        out = rc.cluster_changes(report, lambda co, ref, paths: new[(co, ref)])
        self.assertEqual(out, {"~/c": {"b.md": "changed"}})
        json.dumps(out)  # serialisable


if __name__ == "__main__":
    unittest.main()
