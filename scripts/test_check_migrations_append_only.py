#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for the append-only migrations guard.

The hook reads `git diff --name-status` for the staged index and the old and
new blobs of every modified migration, so every case stages real changes in a
throwaway repository laid out like this one and runs the hook's own subprocess
path against it; the classification helper and the SQL normalizer are covered
directly as well. The normalizer is additionally run over the shared corpus in
`tests/fixtures/sql-normalization/`, which the Rust implementation
(`crates/ah-local-db/tests/migration_policy.rs`) also has to reproduce — that
is the proof that the hook and the runtime agree on what a comment is.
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

CORPUS = ROOT / "tests" / "fixtures" / "sql-normalization"
MANIFEST = ROOT / "crates" / "ah-local-db" / "tests" / "fixtures" / "migration_checksums.sha384"

SQLITE_ROOT = "crates/ah-local-db/migrations"
POSTGRES_ROOT = f"{SQLITE_ROOT}/postgres"
GENESIS = f"{SQLITE_ROOT}/20260921000001_genesis.up.sql"
GENESIS_SQL = "-- genesis\nCREATE TABLE a (id TEXT); -- the id\n"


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
        _write(self.repo, GENESIS, GENESIS_SQL)
        _write(self.repo, f"{SQLITE_ROOT}/20260921000001_genesis.down.sql", "DROP TABLE a;\n")
        _write(self.repo, f"{POSTGRES_ROOT}/20260921000001_genesis.up.sql", GENESIS_SQL)
        _write(self.repo, f"{POSTGRES_ROOT}/20260921000001_genesis.down.sql", "DROP TABLE a;\n")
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

    def test_adding_a_back_dated_or_duplicate_version_is_refused(self) -> None:
        # Below genesis in the SQLite directory, equal to genesis in the
        # PostgreSQL directory: both are not forward-only.
        _write(self.repo, f"{SQLITE_ROOT}/20260101000001_early.up.sql", "SELECT 1;\n")
        _write(self.repo, f"{POSTGRES_ROOT}/20260921000001_dup.up.sql", "SELECT 1;\n")
        _git(self.repo, "add", "-A")
        result = _run_hook(self.repo)
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"added    {SQLITE_ROOT}/20260101000001_early.up.sql", result.stderr)
        self.assertIn("version 20260101000001 is not above the highest existing version 20260921000001", result.stderr)
        self.assertIn(f"added    {POSTGRES_ROOT}/20260921000001_dup.up.sql", result.stderr)
        self.assertIn("forward-only", result.stderr)

    def test_adding_a_file_without_a_version_prefix_is_refused(self) -> None:
        _write(self.repo, f"{SQLITE_ROOT}/helpers.sql", "SELECT 1;\n")
        _git(self.repo, "add", "-A")
        result = _run_hook(self.repo)
        self.assertEqual(result.returncode, 1)
        self.assertIn("file name must be `<version>_<description>`", result.stderr)

    def test_comment_only_edit_of_an_existing_migration_is_allowed(self) -> None:
        reworded = (
            "/* genesis, reworded and reformatted;\n"
            "   the statements are untouched */\n"
            "CREATE   TABLE a\n"
            "  (id TEXT);   -- the identifier\n"
        )
        self.assertNotEqual(reworded, GENESIS_SQL)
        _write(self.repo, GENESIS, reworded)
        _write(self.repo, f"{POSTGRES_ROOT}/20260921000001_genesis.up.sql", reworded)
        _git(self.repo, "add", "-A")
        result = _run_hook(self.repo)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")

    def test_meat_edit_of_an_existing_migration_is_refused_with_the_policy(self) -> None:
        _write(self.repo, GENESIS, "-- genesis\nCREATE TABLE a (id TEXT, extra TEXT); -- the id\n")
        _git(self.repo, "add", "-A")
        result = _run_hook(self.repo)
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"modified {GENESIS} (the change is not limited to comments or whitespace)", result.stderr)
        self.assertIn("immutable once committed", result.stderr)
        self.assertIn("forward-only", result.stderr)
        self.assertIn("comment and whitespace edits may", result.stderr)

    def test_comment_marker_inside_a_string_literal_is_meat(self) -> None:
        # Mutation control (c): `--` inside a literal is data. Changing the
        # literal must be refused even though the diff looks like a comment
        # edit, and adding a real comment next to it must still pass.
        base = "INSERT INTO t (v) VALUES ('-- keep'); -- note\n"
        path = f"{SQLITE_ROOT}/20260922000001_seed.up.sql"
        _write(self.repo, path, base)
        _write(self.repo, f"{SQLITE_ROOT}/20260922000001_seed.down.sql", "DELETE FROM t;\n")
        _git(self.repo, "add", "-A")
        _git(self.repo, "commit", "-q", "-m", "seed")

        _write(self.repo, path, "INSERT INTO t (v) VALUES ('-- changed'); -- note\n")
        _git(self.repo, "add", "-A")
        result = _run_hook(self.repo)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(f"modified {path}", result.stderr)

        _write(self.repo, path, "INSERT INTO t (v) VALUES ('-- keep'); -- a different note\n")
        _git(self.repo, "add", "-A")
        result = _run_hook(self.repo)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_deleting_or_renaming_an_existing_migration_is_refused(self) -> None:
        _git(self.repo, "mv", GENESIS, f"{SQLITE_ROOT}/20260921000001_renamed.up.sql")
        result = _run_hook(self.repo)
        self.assertEqual(result.returncode, 1)
        # Rename detection is disabled, so the rename surfaces as the
        # deletion of the original file, which is what the policy forbids.
        self.assertIn(f"deleted  {GENESIS}", result.stderr)
        # The renamed copy is an addition whose version is not above genesis.
        self.assertIn(f"added    {SQLITE_ROOT}/20260921000001_renamed.up.sql", result.stderr)

        _git(self.repo, "reset", "-q", "--hard")
        _git(self.repo, "rm", "-q", GENESIS)
        result = _run_hook(self.repo)
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"deleted  {GENESIS}", result.stderr)

    def test_changes_outside_migration_roots_are_ignored(self) -> None:
        _write(self.repo, "README.md", "changed\n")
        _write(self.repo, "crates/other/migrations/0001.sql", "SELECT 1;\n")
        _git(self.repo, "add", "-A")
        result = _run_hook(self.repo)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_diff_range_mode_checks_commits_instead_of_the_index(self) -> None:
        _write(self.repo, GENESIS, "-- genesis\nCREATE TABLE a (id TEXT, extra TEXT); -- the id\n")
        _git(self.repo, "add", "-A")
        _git(self.repo, "commit", "-q", "-m", "edit genesis (bad)")
        result = _run_hook(self.repo, "--diff-range", "HEAD~1..HEAD")
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"modified {GENESIS}", result.stderr)
        result = _run_hook(self.repo, "--diff-range", "HEAD~1...HEAD")
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"modified {GENESIS}", result.stderr)
        # The index itself is clean, so the default mode passes.
        self.assertEqual(_run_hook(self.repo).returncode, 0)

        # A comment-only commit passes in range mode too, and a back-dated
        # addition in a commit is caught against the range's base tree.
        _write(self.repo, GENESIS, "-- genesis, reworded\nCREATE TABLE a (id TEXT, extra TEXT);\n")
        _write(self.repo, f"{SQLITE_ROOT}/20260101000001_early.up.sql", "SELECT 1;\n")
        _git(self.repo, "add", "-A")
        _git(self.repo, "commit", "-q", "-m", "reword + back-dated")
        result = _run_hook(self.repo, "--diff-range", "HEAD~1..HEAD")
        self.assertEqual(result.returncode, 1)
        self.assertNotIn(f"modified {GENESIS}", result.stderr)
        self.assertIn(f"added    {SQLITE_ROOT}/20260101000001_early.up.sql", result.stderr)

    def test_checksum_mode_prints_the_normalized_sha384(self) -> None:
        raw = "-- header\nCREATE TABLE a (id TEXT);\n"
        reworded = "/* different header */ CREATE TABLE a (id TEXT);"
        _write(self.repo, "one.sql", raw)
        _write(self.repo, "two.sql", reworded)
        result = _run_hook(self.repo, "--checksum", "one.sql", "two.sql")
        self.assertEqual(result.returncode, 0, result.stderr)
        lines = result.stdout.splitlines()
        self.assertEqual(len(lines), 2)
        for line in lines:
            checksum, _, _ = line.partition("  ")
            self.assertEqual(len(checksum), 96)
            self.assertEqual(checksum, guard.sql_checksum(raw))
        self.assertTrue(lines[0].endswith("  one.sql"))
        self.assertTrue(lines[1].endswith("  two.sql"))

    def test_classification_helper(self) -> None:
        records = "\0".join(
            [
                "A", f"{SQLITE_ROOT}/20260922000001_new.up.sql",
                "A", f"{SQLITE_ROOT}/20260101000001_old.up.sql",
                "A", f"{SQLITE_ROOT}/notes.txt",
                "M", GENESIS,
                "M", f"{POSTGRES_ROOT}/20260921000001_genesis.up.sql",
                "D", f"{POSTGRES_ROOT}/20260921000001_genesis.down.sql",
                "M", "README.md",
                "R100", GENESIS, f"{SQLITE_ROOT}/x.up.sql",
                "C100", GENESIS, f"{SQLITE_ROOT}/20260923000001_copy.up.sql",
                "",
            ]
        )
        contents = {
            GENESIS: (b"-- a\nSELECT 1;\n", b"SELECT 1; -- b\n"),
            f"{POSTGRES_ROOT}/20260921000001_genesis.up.sql": (b"SELECT 1;\n", b"SELECT 2;\n"),
        }
        problems = guard.violations(
            records,
            lambda path: contents[path],
            lambda directory: [20260921000001],
        )
        self.assertEqual(
            problems,
            [
                f"added    {SQLITE_ROOT}/20260101000001_old.up.sql (version 20260101000001 is not "
                "above the highest existing version 20260921000001; migrations are forward-only)",
                f"modified {POSTGRES_ROOT}/20260921000001_genesis.up.sql (the change is not limited "
                "to comments or whitespace)",
                f"deleted  {POSTGRES_ROOT}/20260921000001_genesis.down.sql",
                f"renamed  {GENESIS} -> {SQLITE_ROOT}/x.up.sql",
            ],
        )

    def test_invalid_utf8_modification_is_refused(self) -> None:
        problems = guard.violations(
            "\0".join(["M", GENESIS, ""]),
            lambda path: (b"SELECT 1;\n", b"SELECT 1; -- \xff\n"),
            lambda directory: [],
        )
        self.assertEqual(problems, [f"modified {GENESIS} (not valid UTF-8; cannot verify it is comment-only)"])


class SqlNormalizationTests(unittest.TestCase):
    def test_corpus_matches_expected_outputs(self) -> None:
        cases = sorted(CORPUS.glob("*.sql"))
        self.assertGreaterEqual(len(cases), 15, "the corpus went missing")
        for case in cases:
            expected_path = case.with_suffix(".expected")
            with self.subTest(case=case.name):
                expected = expected_path.read_bytes().decode("utf-8")
                self.assertTrue(expected.endswith("\n"), f"{expected_path} must end in one newline")
                expected = expected[:-1]
                actual = guard.normalize_sql(case.read_bytes().decode("utf-8"))
                self.assertEqual(actual, expected)
                # Normalizing is idempotent, so the expected form is a fixed point.
                self.assertEqual(guard.normalize_sql(expected), expected)

    def test_corpus_covers_the_tricky_constructs(self) -> None:
        names = {case.stem for case in CORPUS.glob("*.sql")}
        for required in (
            "line-comment-in-string",
            "block-comment-in-string",
            "dollar-quoted-body",
            "quoted-identifier",
            "escape-string",
            "crlf.crlf",
            "tabs-and-trailing-whitespace",
            "multiline-block-comment",
            "escaped-quote",
            "nested-block-comment",
        ):
            self.assertIn(required, names)

    def test_manifest_pins_the_normalized_checksum_of_every_migration_file(self) -> None:
        # The Rust pin test verifies these values with the Rust normalizer;
        # verifying them here with the Python one proves both agree on the
        # real migration files, not only on the corpus.
        checked = 0
        for line in MANIFEST.read_text(encoding="utf-8").splitlines():
            if not line or line.startswith("#"):
                continue
            checksum, _, path = line.partition("  ")
            if not path.endswith(".sql"):
                continue
            self.assertTrue(guard.is_migration_path(path), path)
            actual = guard.sql_checksum((ROOT / path).read_bytes().decode("utf-8"))
            self.assertEqual(actual, checksum, f"{path} is pinned with a different normalized checksum")
            checked += 1
        self.assertGreaterEqual(checked, 5)

    def test_normalization_rules(self) -> None:
        cases = {
            "": "",
            "   \n\t ": "",
            "-- only": "",
            "/* only */": "",
            "  SELECT\t1 ;\r\n\r\n-- c\nSELECT   2;\n": "SELECT 1 ; SELECT 2;",
            "a/*x*/b": "a b",
            "a--x\nb": "a b",
            "a /* never closed\nb": "a",
            "a /* x /* y */ z */ b": "a z */ b",
            "SELECT '-- not a comment'": "SELECT '-- not a comment'",
            "SELECT 'it''s  -- still\tone' -- gone": "SELECT 'it''s  -- still\tone'",
            'SELECT "a -- b""c"': 'SELECT "a -- b""c"',
            "SELECT `a -- b`": "SELECT `a -- b`",
            "SELECT [a -- b]": "SELECT [a -- b]",
            "AS $$\n  -- inside\n$$;": "AS $$\n  -- inside\n$$;",
            "AS $fn$ a $$ -- b $fn$ -- c": "AS $fn$ a $$ -- b $fn$",
            "SELECT a$b$ -- c": "SELECT a$b$",
            "SELECT E'a\\'b -- c' -- d": "SELECT E'a\\'b -- c'",
            "SELECT e'x\\\\' -- d": "SELECT e'x\\\\'",
            "CASE'a\\' -- x": "CASE'a\\'",
            "SELECT 'open -- x\n": "SELECT 'open -- x\n",
            "SELECT 'ünïcödé' -- ü\n": "SELECT 'ünïcödé'",
        }
        for source, expected in cases.items():
            with self.subTest(source=source):
                self.assertEqual(guard.normalize_sql(source), expected)
        self.assertNotEqual(guard.normalize_sql("CREATE TABLE a (id TEXT)"), guard.normalize_sql("create table a (id TEXT)"))
        self.assertNotEqual(guard.normalize_sql("CREATE TABLE a (id TEXT)"), guard.normalize_sql("CREATE TABLE a(id TEXT)"))

    def test_checksum_ignores_comments_but_not_meat(self) -> None:
        a = "CREATE TABLE a (id TEXT); -- v1\n"
        b = "/* v2 */\nCREATE TABLE a (id TEXT);\n"
        c = "CREATE TABLE a (id TEXT, x INT); -- v1\n"
        self.assertEqual(guard.sql_checksum(a), guard.sql_checksum(b))
        self.assertNotEqual(guard.sql_checksum(a), guard.sql_checksum(c))
        self.assertEqual(len(guard.sql_checksum(a)), 96)


if __name__ == "__main__":
    unittest.main()
