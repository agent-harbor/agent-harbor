#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for the append-only migrations guard.

The hook reads `git diff --name-status` for the staged index, so every case
stages real changes in a throwaway repository laid out like this one and runs
the hook's own subprocess path against it; the classification helper is
covered directly as well.
"""

from __future__ import annotations

import importlib.util
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.append(str(ROOT))

from scripts.hook_test_env import scrubbed_git_env  # noqa: E402

MODULE_PATH = ROOT / "scripts" / "hooks" / "check-migrations-append-only.py"
SPEC = importlib.util.spec_from_file_location("check_migrations_append_only", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
guard = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(guard)

SQLITE_ROOT = "crates/ah-local-db/migrations"
GENESIS = f"{SQLITE_ROOT}/20260921000001_genesis.up.sql"


def _git(cwd: Path, *args: str) -> subprocess.CompletedProcess[str]:
    # `env=scrubbed_git_env()` is load-bearing: see scripts/hook_test_env.py.
    return subprocess.run(
        ["git", *args],
        cwd=cwd,
        check=True,
        capture_output=True,
        text=True,
        env=scrubbed_git_env(),
    )


def _write(root: Path, relative: str, contents: str) -> None:
    path = root / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(contents, encoding="utf-8")


def _run_hook(repo: Path, *extra: str) -> subprocess.CompletedProcess[str]:
    # The hook resolves ROOT from its own location, so run a copy of it from
    # inside the fixture repository.
    hook_copy = repo / "scripts" / "hooks" / "check-migrations-append-only.py"
    hook_copy.parent.mkdir(parents=True, exist_ok=True)
    hook_copy.write_text(MODULE_PATH.read_text(encoding="utf-8"), encoding="utf-8")
    return subprocess.run(
        [sys.executable, str(hook_copy), *extra],
        cwd=repo,
        capture_output=True,
        text=True,
        env=scrubbed_git_env(),
    )


class AppendOnlyMigrationsGuardTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tempdir = tempfile.TemporaryDirectory()
        self.repo = Path(self._tempdir.name)
        _git(self.repo, "init", "-q", "-b", "main")
        _git(self.repo, "config", "user.name", "Test")
        _git(self.repo, "config", "user.email", "test@example.invalid")
        _git(self.repo, "config", "commit.gpgsign", "false")
        _write(self.repo, GENESIS, "CREATE TABLE a (id TEXT);\n")
        _write(self.repo, f"{SQLITE_ROOT}/postgres/20260921000001_genesis.up.sql", "CREATE TABLE a (id TEXT);\n")
        _write(self.repo, "README.md", "hello\n")
        _git(self.repo, "add", "-A")
        _git(self.repo, "commit", "-q", "-m", "genesis")

    def tearDown(self) -> None:
        self._tempdir.cleanup()

    def test_adding_a_new_migration_is_allowed(self) -> None:
        _write(self.repo, f"{SQLITE_ROOT}/20260922000001_add_thing.up.sql", "CREATE TABLE b (id TEXT);\n")
        _write(self.repo, f"{SQLITE_ROOT}/20260922000001_add_thing.down.sql", "DROP TABLE b;\n")
        _write(self.repo, "README.md", "changed\n")
        _git(self.repo, "add", "-A")
        result = _run_hook(self.repo)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")

    def test_modifying_an_existing_migration_is_refused_with_the_policy(self) -> None:
        _write(self.repo, GENESIS, "CREATE TABLE a (id TEXT, extra TEXT);\n")
        _git(self.repo, "add", "-A")
        result = _run_hook(self.repo)
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"modified {GENESIS}", result.stderr)
        self.assertIn("immutable once committed", result.stderr)
        self.assertIn("forward-only", result.stderr)

    def test_deleting_or_renaming_an_existing_migration_is_refused(self) -> None:
        _git(self.repo, "mv", GENESIS, f"{SQLITE_ROOT}/20260921000001_renamed.up.sql")
        result = _run_hook(self.repo)
        self.assertEqual(result.returncode, 1)
        # Rename detection is disabled, so the rename surfaces as the
        # deletion of the original file, which is what the policy forbids.
        self.assertIn(f"deleted  {GENESIS}", result.stderr)

    def test_changes_outside_migration_roots_are_ignored(self) -> None:
        _write(self.repo, "README.md", "changed\n")
        _write(self.repo, "crates/other/migrations/0001.sql", "SELECT 1;\n")
        _git(self.repo, "add", "-A")
        result = _run_hook(self.repo)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_diff_range_mode_checks_commits_instead_of_the_index(self) -> None:
        _write(self.repo, GENESIS, "CREATE TABLE a (id TEXT, extra TEXT);\n")
        _git(self.repo, "add", "-A")
        _git(self.repo, "commit", "-q", "-m", "edit genesis (bad)")
        result = _run_hook(self.repo, "--diff-range", "HEAD~1..HEAD")
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"modified {GENESIS}", result.stderr)
        # The index itself is clean, so the default mode passes.
        self.assertEqual(_run_hook(self.repo).returncode, 0)

    def test_classification_helper(self) -> None:
        records = "\0".join(
            [
                "A", f"{SQLITE_ROOT}/20260922000001_new.up.sql",
                "M", GENESIS,
                "D", f"{SQLITE_ROOT}/postgres/20260921000001_genesis.up.sql",
                "M", "README.md",
                "R100", GENESIS, f"{SQLITE_ROOT}/x.up.sql",
                "",
            ]
        )
        problems = guard.violations(records)
        self.assertEqual(
            problems,
            [
                f"modified {GENESIS}",
                f"deleted  {SQLITE_ROOT}/postgres/20260921000001_genesis.up.sql",
                f"renamed  {GENESIS} -> {SQLITE_ROOT}/x.up.sql",
            ],
        )


if __name__ == "__main__":
    unittest.main()
