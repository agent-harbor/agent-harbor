#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The repair side of `scripts/hooks/check-spec-review-working-records.py`.

The hook refuses a commit that adds or changes a file under the two directories where the spec-review campaign used
to keep its working records. Each case is a way the guard could pass while a record is written back: a path one
level deeper, a changed file, or the pattern in `.pre-commit-config.yaml` drifting from the hook's own. The hook
is also run as a real subprocess, since that is how the commit hook runs it.
"""

from __future__ import annotations

import importlib.util
import re
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MODULE_PATH = ROOT / "scripts" / "hooks" / "check-spec-review-working-records.py"
SPEC = importlib.util.spec_from_file_location("check_spec_review_working_records", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
hook = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(hook)

DATA = "milestones/2026-11-25-Spec-Review-Campaign.data"


class Violations(unittest.TestCase):
    def test_a_file_in_either_directory_is_refused(self):
        for path in (f"{DATA}/ledgers/finding-states/r1-01.org", f"{DATA}/questions/inbox/d001.md"):
            self.assertEqual(hook.violations([path]), [path], path)

    def test_a_deeper_path_is_refused_too(self):
        path = f"{DATA}/questions/inbox/sub/dir/x.md"
        self.assertEqual(hook.violations([path]), [path])

    def test_other_campaign_files_are_allowed(self):
        for path in (f"{DATA}/questions/Q-001.md", f"{DATA}/questions/index.tsv", f"{DATA}/tools/pipeline.py",
                     f"{DATA}/ledgers/policies.milestones.org", f"{DATA}/WORKING-RECORDS.md", "README.md"):
            self.assertEqual(hook.violations([path]), [], path)

    def test_a_similar_name_outside_the_campaign_is_allowed(self):
        self.assertEqual(hook.violations(["docs/questions/inbox/a.md", "specs/ledgers/finding-states/a.org"]), [])

    def test_only_the_offending_paths_are_returned_in_order(self):
        bad = [f"{DATA}/questions/inbox/b.md", f"{DATA}/ledgers/finding-states/a.org"]
        self.assertEqual(hook.violations(["README.md", *bad, "x.md"]), bad)


class Command(unittest.TestCase):
    def run_hook(self, *paths: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([sys.executable, str(MODULE_PATH), *paths], capture_output=True, text=True, cwd=ROOT)

    def test_the_hook_exits_zero_when_nothing_offends(self):
        done = self.run_hook(f"{DATA}/questions/Q-001.md")
        self.assertEqual((done.returncode, done.stderr), (0, ""))

    def test_the_hook_exits_one_and_names_the_path_and_the_reason(self):
        done = self.run_hook(f"{DATA}/ledgers/finding-states/r1-01.org")
        self.assertEqual(done.returncode, 1)
        self.assertIn("finding-states/r1-01.org", done.stderr)
        self.assertIn("private", done.stderr)

    def test_the_config_pattern_covers_what_the_hook_refuses(self):
        text = (ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8")
        block = text.split("id: spec-review-working-records", 1)[1].split("- id:", 1)[0]
        pattern = re.search(r"^\s*files:\s*(\S.*)$", block, re.M)
        self.assertIsNotNone(pattern, "the hook declares no `files:` pattern")
        regex = re.compile(pattern.group(1).strip().strip("'\""))
        for path in (f"{DATA}/ledgers/finding-states/r1-01.org", f"{DATA}/questions/inbox/d001.md"):
            self.assertTrue(regex.search(path), path)
            self.assertEqual(hook.violations([path]), [path])
        self.assertFalse(regex.search(f"{DATA}/questions/Q-001.md"))


if __name__ == "__main__":
    unittest.main()
