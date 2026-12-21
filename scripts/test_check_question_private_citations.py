#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The repair side of `scripts/hooks/check-question-private-citations.py`.

Every case runs against a throwaway git repository (see `scripts/hook_test_env.py` for the `GIT_*` scrub the
subprocesses need) and never touches the real one. They cover what makes the hook either useless or a nuisance: a
citation in an ADDED line must be refused, whether the file is new or changed, while older lines that already cite a
private repository must not trip it, and the `files:` pattern in `.pre-commit-config.yaml` must match the files the
hook is meant for.
"""

from __future__ import annotations

import importlib.util
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.append(str(ROOT))

from scripts.hook_test_env import scrubbed_git_env  # noqa: E402

MODULE_PATH = ROOT / "scripts" / "hooks" / "check-question-private-citations.py"
SPEC = importlib.util.spec_from_file_location("check_question_private_citations", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
hook = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(hook)

QDIR = "milestones/2026-11-25-Spec-Review-Campaign.data/questions"
CLEAN = "# Q-1 A question\n\nWhich colour?\n"
LEGACY = "# Q-1 A question\n\nOlder text cites example-pm 0123abc spec/Old.md and stays.\n"


def git(repo: Path, *args: str) -> str:
    done = subprocess.run(["git", "-C", str(repo), *args], capture_output=True, text=True, env=scrubbed_git_env(), check=True)
    return done.stdout


class Repo(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.repo = Path(self.tmp.name)
        git(self.repo, "init", "-q")
        git(self.repo, "config", "user.email", "t@example.com")
        git(self.repo, "config", "user.name", "t")
        (self.repo / QDIR).mkdir(parents=True)

    def commit(self, name: str, text: str) -> str:
        path = self.repo / QDIR / name
        path.write_text(text, encoding="utf-8")
        git(self.repo, "add", str(path))
        git(self.repo, "-c", "commit.gpgsign=false", "commit", "-q", "-m", name)
        return f"{QDIR}/{name}"

    def stage(self, name: str, text: str) -> str:
        path = self.repo / QDIR / name
        path.write_text(text, encoding="utf-8")
        git(self.repo, "add", str(path))
        return f"{QDIR}/{name}"


class Staged(Repo):
    def test_a_new_file_with_a_private_citation_is_refused(self):
        path = self.stage("Q-1.md", CLEAN + "Settled by example-pm 696866b7d spec/Rule.md.\n")
        self.assertEqual(len(hook.violations([path], self.repo)), 1)

    def test_a_new_file_without_one_passes(self):
        self.assertEqual(hook.violations([self.stage("Q-1.md", CLEAN)], self.repo), [])

    def test_a_citation_in_an_added_line_of_a_changed_file_is_refused(self):
        self.commit("Q-1.md", CLEAN)
        path = self.stage("Q-1.md", CLEAN + "See example-pm issues/2026-11-29-x.md.\n")
        self.assertEqual(len(hook.violations([path], self.repo)), 1)

    def test_older_citations_that_are_not_added_do_not_trip_it(self):
        # The published files already cite private repositories in older text; only what a change ADDS counts.
        self.commit("Q-1.md", LEGACY)
        path = self.stage("Q-1.md", LEGACY + "A new, harmless line.\n")
        self.assertEqual(hook.violations([path], self.repo), [])

    def test_a_bare_mention_of_a_private_repository_is_allowed(self):
        self.commit("Q-1.md", CLEAN)
        path = self.stage("Q-1.md", CLEAN + "The example-pm repository owns this.\n")
        self.assertEqual(hook.violations([path], self.repo), [])


class Range(Repo):
    def test_a_pushed_range_is_checked_by_its_own_diff(self):
        self.commit("Q-1.md", CLEAN)
        base = git(self.repo, "rev-parse", "HEAD").strip()
        path = self.commit("Q-1.md", CLEAN + "Settled by example-pm 696866b7d spec/Rule.md.\n")
        head = git(self.repo, "rev-parse", "HEAD").strip()
        self.assertEqual(len(hook.violations([path], self.repo, base, head)), 1)
        self.assertEqual(hook.violations([path], self.repo, head, head), [])


class Command(unittest.TestCase):
    def test_the_config_pattern_covers_the_question_files_and_only_them(self):
        text = (ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8")
        block = text.split("id: question-files-cite-no-private-repository", 1)[1].split("- id:", 1)[0]
        pattern = re.search(r"^\s*files:\s*(\S.*)$", block, re.M)
        self.assertIsNotNone(pattern, "the hook declares no `files:` pattern")
        regex = re.compile(pattern.group(1).strip().strip("'\""))
        self.assertTrue(regex.search(f"{QDIR}/Q-1348.md"))
        self.assertFalse(regex.search(f"{QDIR}/index.tsv"))
        self.assertFalse(regex.search(f"{QDIR}/answers-for-sessions.md"))
        self.assertFalse(regex.search("docs/Q-1.md"))


if __name__ == "__main__":
    unittest.main()
