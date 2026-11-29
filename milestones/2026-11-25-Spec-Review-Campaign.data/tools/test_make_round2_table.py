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


class Prefix(unittest.TestCase):
    def test_a_checkout_that_is_a_prefix_of_another_does_not_corrupt_it(self):
        c = {"files": {"~/a": [["x", 1]], "~/a/sub": [["y", 1]]},
             "resolved_at": [{"repo": "~/a", "ref": "o/dev", "commit": "c", "date": "d"},
                             {"repo": "~/a/sub", "ref": "o/dev", "commit": "c", "date": "d"}]}
        out = m.retarget(c, {"~/a": ("/m/a.git", "dev"), "~/a/sub": ("/m/sub.git", "dev")},
                         {"/m/a.git": ("1", "d1"), "/m/sub.git": ("2", "d2")})
        self.assertEqual(sorted(out["files"]), ["/m/a.git", "/m/sub.git"])


class Preferred(unittest.TestCase):
    def test_unstable_branch_wins_when_it_is_not_behind_the_mainline(self):
        import subprocess
        import tempfile
        env = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t",
               "GIT_COMMITTER_EMAIL": "t@t", "PATH": __import__("os").environ["PATH"]}

        def git(d, *a):
            subprocess.run(["git", "-C", str(d), *a], check=True, capture_output=True, env=env)

        with tempfile.TemporaryDirectory() as tmp:
            r = Path(tmp)
            git(r, "init", "-q", "-b", "dev")
            (r / "a").write_text("1")
            git(r, "add", "-A")
            git(r, "commit", "-qm", "one")
            self.assertEqual(m.preferred_branch(r, "dev"), "dev")  # no agents branch
            git(r, "checkout", "-qb", "agents")
            (r / "a").write_text("2")
            git(r, "commit", "-qam", "two")
            self.assertEqual(m.preferred_branch(r, "dev"), "agents")
            git(r, "checkout", "-q", "dev")
            (r / "b").write_text("3")
            git(r, "add", "-A")
            git(r, "commit", "-qm", "dev moved on")
            self.assertEqual(m.preferred_branch(r, "dev"), "dev")  # agents is behind: keep the mainline


if __name__ == "__main__":
    unittest.main()
