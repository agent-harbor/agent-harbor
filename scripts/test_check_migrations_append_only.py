#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for the migration gates (specs/Database-Promotion-Gates.md).

`scripts/hooks/check-migrations-append-only.py` is the commit hook, the range
check of the required promotion gate and the release-tag check of the push
hook. Every scenario builds a throwaway git repository laid out like this one
(both `ah-local-db` roots, the notification-routing root, the checksum
manifest) and runs a copy of the real script in it as a subprocess, so the git
plumbing is exercised and not only the classification helpers. The two hook
stages are additionally driven end to end through prek, with the hook
definitions taken from the real `.pre-commit-config.yaml`.

The SQL normalizer is run over the shared corpus in
`tests/fixtures/sql-normalization/`, which the Rust implementation
(`crates/ah-db-migrations/tests/sql_normalization_corpus.rs`) also has to
reproduce: the proof that the hook and the runtime agree on what a comment is.

Logs: every test writes its commands and their output to its own file under
`$AH_TEST_LOG_DIR` (default `.result/test-logs/migration-hooks/`); a failure
message names the file and its size.

Run with `just test-migration-range-check`, or
`python3 -m unittest scripts.test_check_migrations_append_only`.
"""

from __future__ import annotations

import hashlib
import importlib.util
import os
import re
import shutil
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
MANIFEST = ROOT / guard.MANIFEST_PATH
PRE_COMMIT_CONFIG = ROOT / ".pre-commit-config.yaml"
LOG_DIR = Path(os.environ.get("AH_TEST_LOG_DIR") or ROOT / ".result" / "test-logs") / "migration-hooks"

SQLITE_ROOT = "crates/ah-local-db/migrations"
POSTGRES_ROOT = f"{SQLITE_ROOT}/postgres"
ROUTING_ROOT = "crates/ah-notification-routing/migrations"
GENESIS_VERSION = 20260921000001
GENESIS_SQL = "-- genesis\nCREATE TABLE a (id TEXT PRIMARY KEY, note TEXT); -- the id\n"
HOOK_COPY = "scripts/hooks/check-migrations-append-only.py"
SKIP_ALL = "migrations-append-only,migrations-release-tags,migration-promotion-gate"

# Deterministic identities and no host configuration for the fixture repos.
GIT_IDENTITY = {
    "GIT_AUTHOR_NAME": "Test",
    "GIT_AUTHOR_EMAIL": "test@localhost",
    "GIT_COMMITTER_NAME": "Test",
    "GIT_COMMITTER_EMAIL": "test@localhost",
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_CONFIG_NOSYSTEM": "1",
}


def fixture_env(**extra: str) -> dict[str, str]:
    # `scrubbed_git_env()` is load-bearing: see scripts/hook_test_env.py.
    env = scrubbed_git_env()
    env.pop("SKIP", None)
    env.update(GIT_IDENTITY)
    env.update(extra)
    return env


def migration_path(root: str, version: int, description: str, kind: str) -> str:
    suffix = ".sql" if kind == "single" else f".{kind}.sql"
    return f"{root}/{version}_{description}{suffix}"


class Fixture:
    """A throwaway repository shaped like this one, with a copy of the hook.

    The base commit holds the genesis of both `ah-local-db` roots, one
    notification-routing migration and the manifest pinning them.
    """

    def __init__(self, path: Path, log: LogFile, script_text: str | None = None, branch: str = "agents"):
        self.path = path
        self.log = log
        path.mkdir(parents=True, exist_ok=True)
        self.git("init", "-q", "-b", branch)
        self.git("config", "commit.gpgsign", "false")
        self.git("config", "tag.gpgsign", "false")
        self.install_script(script_text)
        self.write_genesis(GENESIS_VERSION, GENESIS_SQL)
        self.write(migration_path(ROUTING_ROOT, 1, "notifications", "single"), "CREATE TABLE n (id TEXT);\n")
        # The interim release refs (release-refs.toml), which the push hook reads.
        self.write(guard.RELEASE_REFS_PATH, 'refs = ["agents", "dev", "stable"]\n')
        self.write("README.md", "hello\n")
        self.repin()
        self.commit("genesis")

    # -- plumbing -----------------------------------------------------------

    def git(self, *args: str, check: bool = True, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
        result = subprocess.run(
            ["git", *args],
            cwd=self.path,
            capture_output=True,
            text=True,
            env=env or fixture_env(),
            timeout=120,
        )
        self.log.command(["git", *args], result)
        if check and result.returncode != 0:
            raise AssertionError(f"git {' '.join(args)} failed; {self.log.hint()}")
        return result

    def rev(self, rev: str = "HEAD") -> str:
        return self.git("rev-parse", rev).stdout.strip()

    def install_script(self, script_text: str | None) -> None:
        """A copy of the hook in the fixture, which resolves ROOT from its own
        location; excluded from git so it never shows up in a tree."""
        hook = self.path / HOOK_COPY
        hook.parent.mkdir(parents=True, exist_ok=True)
        hook.write_text(script_text or MODULE_PATH.read_text(encoding="utf-8"), encoding="utf-8")
        exclude = self.path / ".git" / "info" / "exclude"
        exclude.parent.mkdir(parents=True, exist_ok=True)
        with exclude.open("a", encoding="utf-8") as handle:
            handle.write(f"/{HOOK_COPY}\n/.pre-commit-config.yaml\n")

    def run_hook(self, *args: str, **env: str) -> subprocess.CompletedProcess[str]:
        command = [sys.executable, str(self.path / HOOK_COPY), *args]
        result = subprocess.run(
            command, cwd=self.path, capture_output=True, text=True, env=fixture_env(**env), timeout=300
        )
        self.log.command(command, result, env)
        return result

    # -- content ------------------------------------------------------------

    def write(self, relative: str, contents: str) -> None:
        path = self.path / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(contents, encoding="utf-8")

    def read(self, relative: str) -> str:
        return (self.path / relative).read_text(encoding="utf-8")

    def remove(self, relative: str) -> None:
        (self.path / relative).unlink()

    def write_genesis(self, version: int, sql: str) -> None:
        for root in (SQLITE_ROOT, POSTGRES_ROOT):
            self.write(migration_path(root, version, "genesis", "up"), sql)
            self.write(migration_path(root, version, "genesis", "down"), "DROP TABLE a;\n")

    def add_migration(self, version: int, description: str, up: str, down: str = "SELECT 1;\n", roots: tuple[str, ...] = (SQLITE_ROOT, POSTGRES_ROOT)) -> None:
        """Both files of a migration in each root (both backends by default),
        pinned in the manifest."""
        for root in roots:
            self.write(migration_path(root, version, description, "up"), up)
            self.write(migration_path(root, version, description, "down"), down)
        self.repin()

    def rename_migration(self, old_version: int, old_description: str, new_version: int, new_description: str) -> None:
        for root in (SQLITE_ROOT, POSTGRES_ROOT):
            for kind in ("up", "down"):
                old = self.path / migration_path(root, old_version, old_description, kind)
                old.rename(self.path / migration_path(root, new_version, new_description, kind))
        self.repin()

    def repin(self) -> None:
        """Rewrite the manifest from the files on disk, the way a contributor
        recomputes it: migration files by normalized checksum, snapshots by
        raw bytes, in path order."""
        lines = ["# fixture manifest"]
        for directory in (SQLITE_ROOT, POSTGRES_ROOT, ROUTING_ROOT):
            base = self.path / directory
            if not base.is_dir():
                continue
            for file in sorted(base.iterdir()):
                if file.is_file() and file.name.endswith(".sql"):
                    lines.append(f"{guard.sql_checksum(file.read_text(encoding='utf-8'))}  {directory}/{file.name}")
        snapshots = self.path / guard.LINEAGE_SNAPSHOT_DIR
        if snapshots.is_dir():
            for file in sorted(snapshots.iterdir()):
                lines.append(f"{hashlib.sha384(file.read_bytes()).hexdigest()}  {guard.LINEAGE_SNAPSHOT_DIR}/{file.name}")
        self.write(guard.MANIFEST_PATH, "\n".join(lines) + "\n")

    def commit(self, message: str) -> str:
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", message)
        return self.rev()

    def merge(self, other: str, message: str) -> str:
        """Merge `other`, recomputing the manifest when both sides appended
        to it (they always conflict there, never in the migration files)."""
        self.git("merge", "--no-ff", "--no-commit", other, check=False)
        self.repin()
        return self.commit(message)

    def flatten(self, new_version: int, *, register: bool = True, snapshots: bool = True) -> None:
        """Replace both ah-local-db roots with one new genesis. Registered:
        the old genesis is listed in retired_geneses.toml with its normalized
        checksum and the lineage snapshots are kept."""
        old_versions = {}
        for root in (SQLITE_ROOT, POSTGRES_ROOT):
            base = self.path / root
            genesis = sorted(p for p in base.iterdir() if p.name.endswith("_genesis.up.sql"))[0]
            old_versions[root] = (guard.version_of(genesis.name), guard.sql_checksum(genesis.read_text(encoding="utf-8")))
            # Migration files only: production_geneses.toml lives in the SQLite
            # root, and a flatten never removes it.
            for file in base.iterdir():
                if file.is_file() and file.name.endswith(".sql"):
                    file.unlink()
        self.write_genesis(new_version, "CREATE TABLE a (id TEXT PRIMARY KEY, note TEXT, extra TEXT NOT NULL);\n")
        if register:
            entries = []
            for root, (version, checksum) in old_versions.items():
                entries.append(f'[[retired]]\nroot = "{root}"\nversion = {version}\nnormalized_checksums = ["{checksum}"]\n')
            self.write(guard.RETIRED_GENESES_PATH, "\n".join(entries))
        if snapshots:
            for backend in ("sqlite", "postgres"):
                version = old_versions[SQLITE_ROOT][0]
                self.write(guard.lineage_snapshot_path(version, backend), f"{backend} catalog of {version}\n")
        self.repin()


class LogFile:
    """One test's log: every command with its exit status and output."""

    def __init__(self, test_id: str):
        LOG_DIR.mkdir(parents=True, exist_ok=True)
        self.path = LOG_DIR / f"{re.sub(r'[^A-Za-z0-9_.-]', '_', test_id)}.log"
        self.path.write_text(f"# {test_id}\n", encoding="utf-8")

    def write(self, text: str) -> None:
        with self.path.open("a", encoding="utf-8") as handle:
            handle.write(text if text.endswith("\n") else text + "\n")

    def command(self, command: list[str], result: subprocess.CompletedProcess[str], env: dict[str, str] | None = None) -> None:
        prefix = " ".join(f"{k}={v}" for k, v in (env or {}).items())
        self.write(
            f"$ {prefix} {' '.join(command)}\n[exit {result.returncode}]\n"
            f"--- stdout\n{result.stdout}--- stderr\n{result.stderr}"
        )

    def hint(self) -> str:
        size = self.path.stat().st_size if self.path.exists() else 0
        return f"log: {self.path} ({size} bytes)"


class HookTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tempdir = tempfile.TemporaryDirectory(prefix="migration-hooks-")
        self.addCleanup(self._tempdir.cleanup)
        self.tmp = Path(self._tempdir.name)
        self.log = LogFile(self.id())

    def assertRefused(self, result: subprocess.CompletedProcess[str], *needles: str) -> None:
        self.assertEqual(result.returncode, 1, f"expected a refusal; {self.log.hint()}")
        for needle in needles:
            self.assertIn(needle, result.stderr, f"missing {needle!r}; {self.log.hint()}")

    def assertAccepted(self, result: subprocess.CompletedProcess[str]) -> None:
        self.assertEqual(result.returncode, 0, f"expected acceptance; {self.log.hint()}")

    def assertSilent(self, result: subprocess.CompletedProcess[str], *absent: str) -> None:
        for needle in absent:
            self.assertNotIn(needle, result.stderr, f"unexpected {needle!r}; {self.log.hint()}")


# ---------------------------------------------------------------------------
# The range check (`just test-migration-range-check`)
# ---------------------------------------------------------------------------


class RangeCheckTests(HookTestCase):
    """`--range <base>..<head> --target <ref>`: trees against the target's
    frozen tree. `dev` holds genesis plus `20260922000001_widgets`; `stable`
    holds genesis only."""

    WIDGETS = (20260922000001, "widgets")
    WIDGETS_SQL = "CREATE TABLE widgets (id TEXT); -- a widget\n"

    def setUp(self) -> None:
        super().setUp()
        self.repo = Fixture(self.tmp / "repo", self.log)
        self.repo.git("branch", "stable")
        self.repo.add_migration(*self.WIDGETS, self.WIDGETS_SQL, "DROP TABLE widgets;\n")
        self.repo.commit("widgets")
        self.repo.git("branch", "dev")
        self.repo.git("checkout", "-q", "-b", "feature", "dev")

    def range_check(self, target: str = "dev", head: str = "HEAD", *extra: str, **env: str) -> subprocess.CompletedProcess[str]:
        return self.repo.run_hook("--range", f"{target}..{head}", "--target", target, *extra, **env)

    def widgets_up(self, root: str = SQLITE_ROOT) -> str:
        return migration_path(root, *self.WIDGETS, "up")

    # -- refused -------------------------------------------------------------

    def test_range_refuses_renumbered_frozen_file(self) -> None:
        self.repo.rename_migration(*self.WIDGETS, 20260923000001, "widgets")
        self.repo.commit("renumber widgets")
        self.assertRefused(
            self.range_check(),
            f"renumbered {self.widgets_up()} -> {SQLITE_ROOT}/20260923000001_widgets.up.sql",
        )

    def test_range_refuses_edited_frozen_file(self) -> None:
        self.repo.write(self.widgets_up(), "CREATE TABLE widgets (id TEXT, size INT);\n")
        self.repo.commit("edit widgets")
        self.assertRefused(self.range_check(), f"modified {self.widgets_up()} (the change is not limited")

    def test_range_refuses_deleted_frozen_file(self) -> None:
        self.repo.remove(self.widgets_up(POSTGRES_ROOT))
        self.repo.remove(migration_path(POSTGRES_ROOT, *self.WIDGETS, "down"))
        self.repo.repin()
        self.repo.commit("delete widgets")
        self.assertRefused(self.range_check(), f"deleted  {self.widgets_up(POSTGRES_ROOT)}", "unpaired backend")

    def test_range_refuses_back_dated_addition(self) -> None:
        self.repo.add_migration(20260921500000, "early", "CREATE TABLE early (id TEXT);\n")
        self.repo.commit("back-dated")
        self.assertRefused(
            self.range_check(),
            f"back-dated {SQLITE_ROOT}/20260921500000_early.up.sql (version 20260921500000 is below 20260922000001",
        )

    def test_range_refuses_addition_at_the_frozen_maximum(self) -> None:
        # Rule 2 wants versions strictly above the freeze set's maximum; equal
        # is refused as "not above" (beside the duplicate-version problem).
        self.repo.add_migration(self.WIDGETS[0], "same_version", "CREATE TABLE same (id TEXT);\n")
        self.repo.commit("same version as the frozen maximum")
        self.assertRefused(
            self.range_check(),
            f"back-dated {SQLITE_ROOT}/{self.WIDGETS[0]}_same_version.up.sql (version {self.WIDGETS[0]} is not above",
        )

    def test_range_refuses_duplicate_version_and_store_collision(self) -> None:
        self.repo.add_migration(20260923000001, "one", "CREATE TABLE one (id TEXT);\n")
        self.repo.add_migration(20260923000001, "two", "CREATE TABLE two (id TEXT);\n")
        # The notification-routing root shares daemon.sqlite with the SQLite root.
        self.repo.write(migration_path(ROUTING_ROOT, 20260923000001, "routes", "single"), "CREATE TABLE r (id TEXT);\n")
        self.repo.repin()
        self.repo.commit("duplicates")
        self.assertRefused(
            self.range_check(),
            f"duplicate version 20260923000001 in {SQLITE_ROOT}: one, two",
            f"duplicate version 20260923000001 in {SQLITE_ROOT} and {ROUTING_ROOT}, which share a database",
        )

    def test_range_refuses_recomputed_manifest_line(self) -> None:
        # The edit AND the recomputed manifest line in one commit: still refused.
        self.repo.write(self.widgets_up(), "CREATE TABLE widgets (id TEXT, size INT);\n")
        self.repo.repin()
        self.repo.commit("edit widgets and repin")
        result = self.range_check()
        self.assertRefused(result, f"modified {self.widgets_up()}", f"manifest {self.widgets_up()} (its line in")
        # A manifest line rewritten without touching the file is refused too.
        self.repo.git("checkout", "-q", "dev", "--", SQLITE_ROOT)
        manifest = self.repo.read(guard.MANIFEST_PATH)
        self.repo.write(guard.MANIFEST_PATH, manifest.replace(guard.sql_checksum(self.WIDGETS_SQL), "0" * 96))
        self.repo.commit("only the manifest")
        result = self.range_check()
        self.assertRefused(result, f"manifest {self.widgets_up()} (its line in")
        self.assertSilent(result, f"modified {self.widgets_up()}")

    def test_range_refuses_unpinned_addition(self) -> None:
        self.repo.add_migration(20260923000001, "gadgets", "CREATE TABLE gadgets (id TEXT);\n")
        manifest = self.repo.read(guard.MANIFEST_PATH)
        self.repo.write(guard.MANIFEST_PATH, "".join(l for l in manifest.splitlines(True) if "gadgets.up" not in l))
        self.repo.commit("unpinned")
        self.assertRefused(self.range_check(), f"unpinned {SQLITE_ROOT}/20260923000001_gadgets.up.sql")

    def test_range_refuses_merge_whose_combined_order_breaks(self) -> None:
        # A feature checked against an older dev tip, merged after dev moved
        # past it: the merge result holds a migration below the target's max.
        self.repo.add_migration(20260923000001, "feature", "CREATE TABLE f (id TEXT);\n")
        self.repo.commit("feature")
        self.repo.git("checkout", "-q", "dev")
        self.repo.add_migration(20260924000001, "newer", "CREATE TABLE n2 (id TEXT);\n")
        self.repo.commit("dev moves on")
        self.repo.git("checkout", "-q", "-b", "merged", "dev")
        self.repo.merge("feature", "merge feature")
        self.assertRefused(
            self.range_check(),
            f"back-dated {SQLITE_ROOT}/20260923000001_feature.up.sql (version 20260923000001 is below 20260924000001",
        )

    def test_range_refuses_drop_column(self) -> None:
        self.repo.add_migration(20260923000001, "drop_note", "ALTER TABLE a DROP COLUMN note;\n")
        self.repo.commit("drop column")
        self.assertRefused(
            self.range_check(),
            f"not backward compatible {SQLITE_ROOT}/20260923000001_drop_note.up.sql: ALTER TABLE a: only ADD COLUMN",
        )

    def test_range_refuses_unregistered_flatten(self) -> None:
        self.repo.flatten(20261026000001, register=False)
        self.repo.commit("flatten without retired_geneses.toml")
        result = self.range_check()
        self.assertRefused(
            result,
            f"unregistered flatten of {SQLITE_ROOT}: {guard.RETIRED_GENESES_PATH} must list version {GENESIS_VERSION}",
            f"deleted  {migration_path(SQLITE_ROOT, GENESIS_VERSION, 'genesis', 'up')}",
        )
        # Missing snapshots alone also leave it unregistered.
        self.repo.git("checkout", "-q", "-B", "flatten2", "dev")
        self.repo.flatten(20261026000001, snapshots=False)
        self.repo.commit("flatten without snapshots")
        self.assertRefused(self.range_check(), "the lineage snapshot")

    PRODUCTION_GENESES = "crates/ah-local-db/migrations/production_geneses.toml"

    def write_production_genesis(self, version: int, root: str = POSTGRES_ROOT) -> None:
        self.repo.write(self.PRODUCTION_GENESES, f'[[production]]\nroot = "{root}"\nversion = {version}\n')

    def list_production_genesis_on_dev(self, version: int, root: str = POSTGRES_ROOT) -> None:
        """`dev` lists `root`'s genesis `version` as one that runs in
        production; the feature branch restarts from it."""
        self.repo.git("checkout", "-q", "dev")
        self.write_production_genesis(version, root)
        self.repo.commit(f"{root} genesis runs in production")
        self.repo.git("checkout", "-q", "-B", "feature", "dev")

    # The five expected failures below wait for DBISO-M10, which makes the
    # range check read production_geneses.toml (DBISO-REQ21;
    # Database-Promotion-Gates.md § The flatten, "Never in production").
    # That milestone removes the markers: a test that passes with its marker
    # still on fails the suite. The two controls after them pass before and
    # after it.

    # DBISO-M10: a production deployment runs the PostgreSQL genesis.
    @unittest.expectedFailure
    def test_range_refuses_flatten_of_a_genesis_production_runs(self) -> None:
        self.list_production_genesis_on_dev(GENESIS_VERSION)
        self.repo.flatten(20261026000001)
        self.repo.commit("registered flatten of a production genesis")
        self.assertRefused(self.range_check(), self.PRODUCTION_GENESES, str(GENESIS_VERSION))

    # DBISO-M10: once a production release ships, the SQLite root's genesis is
    # listed as well, because a released build's daemon.sqlite and state.db
    # are production databases.
    @unittest.expectedFailure
    def test_range_refuses_flatten_of_a_sqlite_genesis_a_production_release_shipped(self) -> None:
        self.list_production_genesis_on_dev(GENESIS_VERSION, root=SQLITE_ROOT)
        self.repo.flatten(20261026000001)
        self.repo.commit("registered flatten of a released SQLite genesis")
        self.assertRefused(self.range_check(), self.PRODUCTION_GENESES, str(GENESIS_VERSION))

    # DBISO-M10: the list is read at the target's tip, so a commit cannot make
    # room for its own flatten by dropping the entry.
    @unittest.expectedFailure
    def test_range_refuses_flatten_that_also_removes_the_production_entry(self) -> None:
        self.list_production_genesis_on_dev(GENESIS_VERSION)
        self.repo.remove(self.PRODUCTION_GENESES)
        self.repo.flatten(20261026000001)
        self.repo.commit("registered flatten that drops the production entry")
        self.assertRefused(self.range_check(), "unregistered flatten", self.PRODUCTION_GENESES, str(GENESIS_VERSION))

    # DBISO-M10: the list is read at the head too, so an entry that has not
    # reached the target yet protects its genesis.
    @unittest.expectedFailure
    def test_range_refuses_flatten_of_a_genesis_listed_only_at_the_head(self) -> None:
        self.write_production_genesis(GENESIS_VERSION)
        self.repo.commit("a production deployment runs this genesis")
        self.repo.flatten(20261026000001)
        self.repo.commit("registered flatten of a genesis listed at the head")
        self.assertRefused(self.range_check(), self.PRODUCTION_GENESES, str(GENESIS_VERSION))

    # DBISO-M10: an entry is never removed, with or without a flatten.
    @unittest.expectedFailure
    def test_range_refuses_removed_production_entry(self) -> None:
        self.list_production_genesis_on_dev(GENESIS_VERSION)
        self.repo.remove(self.PRODUCTION_GENESES)
        self.repo.commit("drop the production entry")
        self.assertRefused(self.range_check(), self.PRODUCTION_GENESES, str(GENESIS_VERSION))

    def test_range_accepts_new_production_entry(self) -> None:
        # Control: listing a genesis without a flatten is an ordinary change.
        self.write_production_genesis(GENESIS_VERSION)
        self.repo.commit("a production deployment runs this genesis")
        self.assertAccepted(self.range_check())

    def test_range_accepts_flatten_of_a_genesis_no_production_runs(self) -> None:
        # Control: the list names another genesis, so the flatten registers.
        self.list_production_genesis_on_dev(20200101000001)
        self.repo.flatten(20261026000001)
        self.assertTrue((self.repo.path / self.PRODUCTION_GENESES).is_file())
        self.repo.commit("registered flatten of a development genesis")
        self.assertAccepted(self.range_check())

    def test_range_refuses_stable_pull_request_with_migration_not_on_dev(self) -> None:
        self.repo.git("checkout", "-q", "-b", "hotfix", "stable")
        self.repo.add_migration(20260923000001, "hotfix", "CREATE TABLE h (id TEXT);\n")
        self.repo.commit("hotfix migration")
        self.assertRefused(
            self.range_check("stable", "HEAD", "--require-in", "dev"),
            f"not on dev: {SQLITE_ROOT}/20260923000001_hotfix.up.sql (land it on dev first)",
        )
        # Negative control: the promotion of dev into stable passes.
        self.assertAccepted(self.range_check("stable", "dev", "--require-in", "dev"))

    def test_range_check_ignores_skip(self) -> None:
        self.repo.write(self.widgets_up(), "CREATE TABLE widgets (id TEXT, size INT);\n")
        self.repo.commit("edit widgets")
        self.assertRefused(self.range_check(SKIP=SKIP_ALL), f"modified {self.widgets_up()}")

    def test_range_check_skip_case_catches_a_script_that_reads_skip(self) -> None:
        # Falsifying mutation: a range check that honours SKIP. The SKIP-set
        # case above must fail against it, or that test proves nothing.
        source = MODULE_PATH.read_text(encoding="utf-8")
        anchor = "def range_check(range_spec: str, target: str, require_in: str | None) -> int:\n"
        self.assertIn(anchor, source)
        mutated = source.replace(
            anchor, anchor + "    if 'migration-promotion-gate' in os.environ.get('SKIP', ''):\n        return 0\n"
        )
        self.repo.install_script(mutated)
        self.repo.write(self.widgets_up(), "CREATE TABLE widgets (id TEXT, size INT);\n")
        self.repo.commit("edit widgets")
        result = self.range_check(SKIP=SKIP_ALL)
        self.assertEqual(result.returncode, 0, f"the mutant must pass the SKIP case; {self.log.hint()}")

    def test_range_fails_closed_on_unresolvable_refs(self) -> None:
        result = self.repo.run_hook("--range", "dev..HEAD", "--target", "origin/nonexistent")
        self.assertEqual(result.returncode, 2, self.log.hint())
        self.assertIn("cannot resolve target", result.stderr)
        result = self.repo.run_hook("--range", "nope..HEAD", "--target", "dev")
        self.assertEqual(result.returncode, 2, self.log.hint())

    def test_range_treats_objects_of_other_roots_of_the_store_as_existing(self) -> None:
        # `n` is the notification-routing table, which lives in the same
        # SQLite database: re-creating it IF NOT EXISTS in an ah-local-db
        # migration does not make it new, so dropping it is refused.
        self.repo.add_migration(
            20260923000001,
            "takeover",
            "CREATE TABLE IF NOT EXISTS n (id TEXT);\nDROP TABLE n;\n",
            roots=(SQLITE_ROOT,),
        )
        self.repo.add_migration(20260923000001, "takeover", "SELECT 1;\n", roots=(POSTGRES_ROOT,))
        self.repo.commit("drop another root's table")
        self.assertRefused(
            self.range_check(),
            f"not backward compatible {SQLITE_ROOT}/20260923000001_takeover.up.sql: `DROP TABLE N ...`",
        )

    # -- accepted ------------------------------------------------------------

    def test_range_accepts_registered_flatten(self) -> None:
        self.repo.flatten(20261026000001)
        self.repo.add_migration(20261026000002, "after_flatten", "CREATE TABLE after (id TEXT);\n")
        self.repo.commit("registered flatten")
        result = self.range_check()
        self.assertAccepted(result)
        self.assertIn("passes the range check", result.stdout)

    def test_range_accepts_clean_merge_of_two_checked_parents(self) -> None:
        self.repo.add_migration(20260923000001, "left", "CREATE TABLE l (id TEXT);\n")
        self.repo.commit("left")
        self.assertAccepted(self.range_check())
        self.repo.git("checkout", "-q", "-b", "right", "dev")
        self.repo.add_migration(20260923000002, "right", "CREATE TABLE r2 (id TEXT);\n")
        self.repo.commit("right")
        self.assertAccepted(self.range_check())
        self.repo.merge("feature", "merge left into right")
        self.assertAccepted(self.range_check())

    def test_range_accepts_negative_controls(self) -> None:
        # A comment-only edit of a frozen file.
        self.repo.write(self.widgets_up(), "/* reworded */ CREATE TABLE widgets (id TEXT);\n")
        # A properly ordered addition within the allow-list.
        self.repo.add_migration(
            20260923000001,
            "additive",
            "CREATE TABLE b (id TEXT);\nALTER TABLE a ADD COLUMN c TEXT;\nALTER TABLE a ADD COLUMN d INT NOT NULL DEFAULT 0;\n"
            "CREATE INDEX idx_a_c ON a (c);\nCREATE UNIQUE INDEX idx_b ON b (id);\nCREATE VIEW v AS SELECT id FROM a;\n"
            "INSERT INTO a (id) VALUES ('seed; -- not a comment');\n"
            "CREATE TRIGGER t AFTER INSERT ON a BEGIN UPDATE b SET id = NEW.id WHERE id = 'x'; END;\n",
        )
        self.repo.commit("feature work")
        # A renumber of a file only the feature branch has.
        self.repo.rename_migration(20260923000001, "additive", 20260924000001, "additive")
        self.repo.commit("renumber my own migration")
        result = self.range_check()
        self.assertAccepted(result)


class AllowListTests(HookTestCase):
    """The statement allow-list over normalized SQL (rule 3)."""

    def verdicts(self, sql: str, existing: set[str] = frozenset({"a", "sessions"})) -> list[str | None]:
        checker = guard.AllowList(set(existing))
        return [checker.check(s) for s in guard.split_statements(guard.normalize_sql(sql))]

    def test_allowed_statements(self) -> None:
        sql = (
            "CREATE TABLE IF NOT EXISTS t (id TEXT);"
            "ALTER TABLE a ADD COLUMN x TEXT;"
            'ALTER TABLE "a" ADD COLUMN y INTEGER NOT NULL DEFAULT 1;'
            "ALTER TABLE public.a ADD COLUMN IF NOT EXISTS z TEXT, ADD COLUMN w TEXT REFERENCES t(id);"
            "CREATE INDEX IF NOT EXISTS i ON a (x);"
            "CREATE UNIQUE INDEX u ON t (id);"
            "CREATE VIEW v AS SELECT 1;"
            "CREATE TRIGGER tr AFTER INSERT ON a BEGIN INSERT INTO t VALUES (CASE WHEN NEW.x IS NULL THEN 'a' ELSE 'b' END); END;"
            "INSERT INTO a (id) VALUES ('x');"
            "INSERT OR IGNORE INTO a (id) VALUES ('y');"
            "INSERT INTO a (id) VALUES ('z') ON CONFLICT DO NOTHING;"
            "UPDATE t SET id = 'q';"
            "ALTER TABLE t RENAME TO t_old;"
            "DROP TABLE t_old;"
            "CREATE FUNCTION f() RETURNS trigger AS $$ BEGIN NEW.x := 'y'; RETURN NEW; END; $$ LANGUAGE plpgsql;"
            "CREATE TRIGGER tg BEFORE INSERT ON a FOR EACH ROW EXECUTE FUNCTION f();"
        )
        self.assertEqual(self.verdicts(sql), [None] * 16)

    def test_refused_statements(self) -> None:
        cases = {
            "ALTER TABLE a DROP COLUMN note;": "only ADD COLUMN",
            "ALTER TABLE a RENAME COLUMN note TO n;": "only ADD COLUMN",
            "ALTER TABLE a ADD COLUMN x TEXT NOT NULL;": "nullable or have a default",
            "ALTER TABLE a ADD COLUMN x TEXT UNIQUE;": "PRIMARY KEY or UNIQUE",
            "ALTER TABLE a ADD CONSTRAINT c CHECK (id <> '');": "only ADD COLUMN",
            "CREATE UNIQUE INDEX u ON a (note);": "CREATE UNIQUE INDEX on the existing table a",
            "DROP TABLE a;": "outside the allow-list",
            "DROP INDEX i;": "outside the allow-list",
            "UPDATE a SET note = 'x';": "outside the allow-list",
            "DELETE FROM sessions;": "outside the allow-list",
            "INSERT OR REPLACE INTO a (id) VALUES ('x');": "rewrites rows",
            "INSERT INTO a (id) VALUES ('x') ON CONFLICT (id) DO UPDATE SET note = 'y';": "rewrites rows",
            "CREATE TRIGGER t BEFORE INSERT ON a BEGIN SELECT RAISE(ABORT, 'no'); END;": "contains RAISE",
            "CREATE TABLE a (id TEXT);": "already exists",
            "CREATE OR REPLACE VIEW sessions AS SELECT 1;": "replaces an existing view",
            "DO $$ BEGIN PERFORM 1; END $$;": "outside the allow-list",
            "PRAGMA foreign_keys = OFF;": "outside the allow-list",
        }
        for sql, needle in cases.items():
            with self.subTest(sql=sql):
                (verdict,) = self.verdicts(sql)
                self.assertIsNotNone(verdict)
                self.assertIn(needle, verdict)

    def test_pg_trigger_with_raising_function_is_refused(self) -> None:
        sql = (
            "CREATE FUNCTION g() RETURNS trigger AS $body$ BEGIN RAISE EXCEPTION 'no'; END; $body$ LANGUAGE plpgsql;"
            "CREATE TRIGGER tg BEFORE INSERT ON a FOR EACH ROW EXECUTE FUNCTION g();"
        )
        verdicts = self.verdicts(sql)
        self.assertIsNone(verdicts[0])
        self.assertIn("contains RAISE", verdicts[1])

    def test_statement_splitting_respects_literals_and_trigger_bodies(self) -> None:
        sql = "INSERT INTO a VALUES ('x;y'); CREATE TRIGGER t AFTER INSERT ON a BEGIN SELECT 1; SELECT 2; END; SELECT $$a;b$$"
        self.assertEqual(
            guard.split_statements(sql),
            ["INSERT INTO a VALUES ('x;y')", "CREATE TRIGGER t AFTER INSERT ON a BEGIN SELECT 1; SELECT 2; END", "SELECT $$a;b$$"],
        )


# ---------------------------------------------------------------------------
# The commit hook
# ---------------------------------------------------------------------------


class CommitHookTests(HookTestCase):
    """The `pre-commit` hook: static checks of the staged tree against the
    locally known freeze set (`origin/dev` as last fetched)."""

    def setUp(self) -> None:
        super().setUp()
        self.repo = Fixture(self.tmp / "repo", self.log)
        self.repo.add_migration(20260922000001, "widgets", "CREATE TABLE widgets (id TEXT);\n")
        self.repo.commit("widgets")
        # The locally known freeze set: origin/dev as last fetched.
        self.repo.git("update-ref", "refs/remotes/origin/dev", "HEAD")
        # A migration only on agents, outside the freeze set.
        self.repo.add_migration(20260923000001, "agents_only", "CREATE TABLE ao (id TEXT);\n")
        self.repo.commit("agents only")
        self.frozen = migration_path(SQLITE_ROOT, 20260922000001, "widgets", "up")
        self.unfrozen = (20260923000001, "agents_only")

    def staged(self) -> subprocess.CompletedProcess[str]:
        self.repo.git("add", "-A")
        return self.repo.run_hook()

    def test_commit_accepts_a_normal_addition(self) -> None:
        self.repo.add_migration(20260924000001, "more", "CREATE TABLE more (id TEXT);\n")
        result = self.staged()
        self.assertAccepted(result)
        self.assertEqual(result.stderr, "", self.log.hint())

    def test_commit_refuses_meat_edit_of_frozen_file_and_allows_comment_edit(self) -> None:
        self.repo.write(self.frozen, "CREATE TABLE widgets (id TEXT, size INT);\n")
        self.assertRefused(self.staged(), f"modified {self.frozen}", "freeze set")
        self.repo.write(self.frozen, "-- reworded\nCREATE   TABLE widgets\n (id TEXT);\n")
        self.assertAccepted(self.staged())

    def test_commit_refuses_deletion_and_renumber_of_frozen_file(self) -> None:
        self.repo.rename_migration(20260922000001, "widgets", 20260924000001, "widgets")
        self.assertRefused(self.staged(), f"renumbered {self.frozen} -> {SQLITE_ROOT}/20260924000001_widgets.up.sql")

    def test_commit_allows_rewriting_migrations_outside_the_freeze_set(self) -> None:
        self.repo.rename_migration(*self.unfrozen, 20260925000001, "renamed")
        self.repo.write(migration_path(SQLITE_ROOT, 20260925000001, "renamed", "up"), "CREATE TABLE ao2 (id TEXT);\n")
        self.repo.write(migration_path(POSTGRES_ROOT, 20260925000001, "renamed", "up"), "CREATE TABLE ao2 (id TEXT);\n")
        self.repo.repin()
        self.assertAccepted(self.staged())

    def test_commit_warns_but_accepts_addition_not_above_the_freeze_set(self) -> None:
        self.repo.add_migration(20260921500000, "early", "CREATE TABLE early (id TEXT);\n")
        result = self.staged()
        self.assertAccepted(result)
        self.assertIn(
            f"warning: {SQLITE_ROOT}/20260921500000_early.up.sql: version 20260921500000 is not above 20260922000001",
            result.stderr,
            self.log.hint(),
        )
        # Committed, it is no longer an addition of the commit: no warning.
        self.repo.commit("early")
        self.repo.write("README.md", "next\n")
        self.assertEqual(self.staged().stderr, "", self.log.hint())

    def test_commit_refuses_static_problems(self) -> None:
        self.repo.write(f"{SQLITE_ROOT}/helpers.sql", "SELECT 1;\n")
        self.repo.write(migration_path(SQLITE_ROOT, 20260924000001, "half", "up"), "SELECT 1;\n")
        self.repo.write(migration_path(POSTGRES_ROOT, 20260924000001, "half", "up"), "SELECT 1;\n")
        self.repo.write(migration_path(SQLITE_ROOT, 20260924000002, "sqlite_only", "up"), "SELECT 1;\n")
        self.repo.write(migration_path(SQLITE_ROOT, 20260924000002, "sqlite_only", "down"), "SELECT 1;\n")
        self.repo.write(migration_path(SQLITE_ROOT, 20260923000001, "dup", "up"), "SELECT 1;\n")
        self.assertRefused(
            self.staged(),
            f"misnamed {SQLITE_ROOT}/helpers.sql (file name must be `<version>_<description>`)",
            f"unpaired {SQLITE_ROOT}/20260924000001_half: no `.down.sql` file",
            f"unpaired backend: {SQLITE_ROOT}/20260924000002_sqlite_only has no postgres twin",
            f"duplicate version 20260923000001 in {SQLITE_ROOT}: agents_only, dup",
        )

    def test_commit_without_a_known_freeze_set_runs_static_checks_only(self) -> None:
        self.repo.git("update-ref", "-d", "refs/remotes/origin/dev")
        self.repo.write(self.frozen, "CREATE TABLE widgets (id TEXT, size INT);\n")
        self.repo.repin()
        self.assertAccepted(self.staged())

    def test_commit_accepts_a_registered_flatten_and_refuses_an_unregistered_one(self) -> None:
        self.repo.flatten(20261026000001, register=False)
        self.assertRefused(self.staged(), f"unregistered flatten of {SQLITE_ROOT}")
        self.repo.git("reset", "-q", "--hard")
        self.repo.git("clean", "-fdq")
        self.repo.flatten(20261026000002)
        self.assertAccepted(self.staged())

    def test_commit_hook_runs_through_prek_on_a_normal_commit(self) -> None:
        """The real `migrations-append-only` definition, installed with prek,
        on a normal commit flow: an addition commits, a frozen edit is
        refused, and SKIP is honoured, as for every local hook."""
        prek = install_prek_hooks(self, self.repo, "pre-commit", ["migrations-append-only"])
        self.repo.add_migration(20260924000001, "more", "CREATE TABLE more (id TEXT);\n")
        self.repo.git("add", "-A")
        result = self.repo.git("commit", "-q", "-m", "normal", check=False, env=prek)
        self.assertEqual(result.returncode, 0, self.log.hint())
        self.repo.write(self.frozen, "CREATE TABLE widgets (id TEXT, size INT);\n")
        self.repo.git("add", "-A")
        result = self.repo.git("commit", "-q", "-m", "frozen edit", check=False, env=prek)
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertIn(f"modified {self.frozen}", result.stdout + result.stderr, self.log.hint())
        result = self.repo.git("commit", "-q", "-m", "skipped", check=False, env={**prek, "SKIP": "migrations-append-only"})
        self.assertEqual(result.returncode, 0, self.log.hint())


def install_pre_commit_hook(hooks_dir: Path, script: str) -> None:
    """A plain git `pre-commit` hook (no prek), so a test controls exactly
    which directory the gate runs in and what environment it inherits."""
    hooks_dir.mkdir(parents=True, exist_ok=True)
    hook = hooks_dir / "pre-commit"
    hook.write_text(f"#!/bin/sh\n{script}\n", encoding="utf-8")
    hook.chmod(0o755)


class InheritedRepositoryEnvironmentTests(HookTestCase):
    """The commit gate reads ROOT's own index, whatever repository the
    environment it inherited names (`git_env` in the hook).

    Git exports `GIT_INDEX_FILE` (and, from a checkout whose `.git` is a file,
    `GIT_DIR`) to a `pre-commit` hook. prek in workspace mode runs a nested
    project's hooks with `cwd` in that project and the parent's environment
    inherited, which is how platform's copy of this gate (a wrapper that
    re-roots this module) came to read the PARENT's index on 2026-12-15:
    every agent-harbor commit failed with `.git/index: index file open
    failed: Not a directory`, or, under `--only`, with every platform
    migration reported deleted. The other half of the contract is that an
    index ROOT's own commit hands the hook is still the one checked: for
    `git commit --only` it is a temporary index holding exactly what is
    committed, and the real index does not; so is an index the committer
    placed outside the git directory (`GIT_INDEX_FILE=<file> git commit`).

    No mocks: real repositories, real git, and for the end-to-end cases a
    real `git commit` running a real `pre-commit` hook.
    """

    def setUp(self) -> None:
        super().setUp()
        self.repo = Fixture(self.tmp / "repo", self.log)
        self.repo.add_migration(20260922000001, "widgets", "CREATE TABLE widgets (id TEXT);\n")
        self.repo.commit("widgets")
        self.repo.git("update-ref", "refs/remotes/origin/dev", "HEAD")
        self.frozen = migration_path(SQLITE_ROOT, 20260922000001, "widgets", "up")

    def other_repository(self) -> Path:
        """A repository with a committed index that holds none of the
        fixture's migrations: read in place of ROOT's index, it makes every
        frozen file look deleted."""
        other = self.tmp / "other"
        other.mkdir()
        for args in (("init", "-q"), ("commit", "-q", "--allow-empty", "-m", "other")):
            result = subprocess.run(["git", *args], cwd=other, capture_output=True, text=True, env=fixture_env(), timeout=120)
            self.log.command(["git", *args], result)
            self.assertEqual(result.returncode, 0, self.log.hint())
        (other / "unrelated.txt").write_text("x\n", encoding="utf-8")
        result = subprocess.run(["git", "add", "unrelated.txt"], cwd=other, capture_output=True, text=True, env=fixture_env(), timeout=120)
        self.log.command(["git", "add", "unrelated.txt"], result)
        self.assertEqual(result.returncode, 0, self.log.hint())
        return other

    def separate_git_dir(self) -> Path:
        """Move the fixture's git directory out of the work tree, leaving a
        `.git` FILE, as in a submodule or a linked worktree."""
        git_dir = self.tmp / "repo-git-dir"
        self.repo.git("init", "-q", "--separate-git-dir", str(git_dir))
        self.assertTrue((self.repo.path / ".git").is_file(), self.log.hint())
        return git_dir

    def test_an_inherited_index_of_another_repository_is_ignored(self) -> None:
        other = self.other_repository()
        # ROOT's index is clean: read from it, nothing is refused.
        self.assertAccepted(self.repo.run_hook(GIT_INDEX_FILE=str(other / ".git" / "index")))
        # With GIT_DIR too (a parent that is a linked worktree or a submodule
        # exports both), the gate still checks ROOT's repository: a frozen
        # deletion staged in ROOT is refused, which it would not be if the
        # foreign repository (no `origin/dev`, so no freeze set) were read.
        self.repo.git("rm", "-q", "--cached", self.frozen)
        self.assertRefused(
            self.repo.run_hook(GIT_DIR=str(other / ".git"), GIT_INDEX_FILE=str(other / ".git" / "index")),
            f"deleted  {self.frozen}",
        )

    def test_a_relative_inherited_index_meant_for_another_top_level_is_ignored(self) -> None:
        # The parent's plain commit exports `.git/index`, relative to ITS top
        # level; in a checkout whose `.git` is a file it names nothing.
        self.separate_git_dir()
        self.assertAccepted(self.repo.run_hook(GIT_INDEX_FILE=".git/index"))
        # A parent committing from its own relative index outside its git
        # directory (`GIT_INDEX_FILE=custom-index git commit`): the path
        # names no file in ROOT, and git writes the index before any hook
        # runs, so it cannot be ROOT's. Read, it would be an empty index.
        self.assertFalse((self.repo.path / "custom-index").exists(), self.log.hint())
        self.assertAccepted(self.repo.run_hook(GIT_INDEX_FILE="custom-index"))

    def test_roots_own_temporary_index_is_honoured(self) -> None:
        """The `--only` case without git: a deletion staged ONLY in a
        temporary index inside ROOT's git directory (where `git commit
        --only` puts `next-index-<pid>.lock`) is refused, while the real
        index is clean."""
        for git_dir in (self.repo.path / ".git", None):
            with self.subTest(git_dir="in the work tree" if git_dir else "separate"):
                if git_dir is None:
                    git_dir = self.separate_git_dir()
                temporary = git_dir / "next-index-4242.lock"
                shutil.copyfile(git_dir / "index", temporary)
                self.repo.git("rm", "-q", "--cached", self.frozen, env=fixture_env(GIT_INDEX_FILE=str(temporary)))
                self.assertAccepted(self.repo.run_hook())
                self.assertRefused(self.repo.run_hook(GIT_INDEX_FILE=str(temporary)), f"deleted  {self.frozen}")
                temporary.unlink()

    def test_a_commit_only_in_root_checks_the_index_git_hands_the_hook(self) -> None:
        """End to end: `git commit --only -- <frozen file>` after deleting it
        from the work tree. The hook sees git's temporary index, which holds
        the deletion; the real index on disk still holds the file."""
        install_pre_commit_hook(
            self.repo.path / ".git" / "hooks", f'exec "{sys.executable}" {HOOK_COPY}'
        )
        self.repo.remove(self.frozen)
        result = self.repo.git("commit", "-q", "-m", "drop frozen", "--only", "--", self.frozen, check=False)
        self.assertNotEqual(result.returncode, 0, f"the deletion was committed; {self.log.hint()}")
        self.assertIn(f"deleted  {self.frozen}", result.stderr, self.log.hint())

    def test_a_commit_from_an_index_placed_outside_the_git_directory_is_checked(self) -> None:
        """End to end: `GIT_INDEX_FILE=<file> git commit`, with the file
        outside every git directory. Git commits from that index (and, for
        `-a`, from `<file>.lock` beside it), so it is the one the gate must
        read; the real index on disk is clean and would pass the deletion."""
        install_pre_commit_hook(
            self.repo.path / ".git" / "hooks", f'exec "{sys.executable}" {HOOK_COPY}'
        )
        custom = self.tmp / "custom-index"
        shutil.copyfile(self.repo.path / ".git" / "index", custom)
        staged = fixture_env(GIT_INDEX_FILE=str(custom))
        self.repo.git("rm", "-q", "--cached", self.frozen, env=staged)
        result = self.repo.git("commit", "-q", "-m", "drop frozen", check=False, env=staged)
        self.assertNotEqual(result.returncode, 0, f"the deletion was committed; {self.log.hint()}")
        self.assertIn(f"deleted  {self.frozen}", result.stderr, self.log.hint())
        # `-a` from a fresh copy: git hands the hook `<custom>.lock`.
        shutil.copyfile(self.repo.path / ".git" / "index", custom)
        self.repo.remove(self.frozen)
        result = self.repo.git("commit", "-q", "-a", "-m", "drop frozen", check=False, env=staged)
        self.assertNotEqual(result.returncode, 0, f"the -a deletion was committed; {self.log.hint()}")
        self.assertIn(f"deleted  {self.frozen}", result.stderr, self.log.hint())
        self.assertEqual(self.repo.rev("HEAD"), self.repo.rev("refs/remotes/origin/dev"), self.log.hint())

    def test_a_foreign_index_outside_every_git_directory_is_refused_not_passed(self) -> None:
        """The cost of honouring such an index when it is NOT ROOT's (a
        parent committing from one, read by a nested gate): none of ROOT's
        migrations are in it, so the gate refuses loudly. It must never be
        silently swapped for the real index."""
        other = self.other_repository()
        outside = self.tmp / "outside-index"
        shutil.copyfile(other / ".git" / "index", outside)
        self.assertRefused(self.repo.run_hook(GIT_INDEX_FILE=str(outside)), f"deleted  {self.frozen}")

    def test_a_nested_checkouts_gate_reads_its_own_index_during_a_parent_commit(self) -> None:
        """End to end, the platform layout: the fixture is a nested checkout
        (a `.git` file into the parent's `.git/modules/`), and the parent's
        `pre-commit` hook runs the nested checkout's gate from inside it with
        the parent's environment, as prek's workspace mode does. A plain
        commit (relative `.git/index`) and a `--only` commit (absolute
        `next-index-<pid>.lock` in the parent) must both pass."""
        parent = self.tmp / "parent"
        parent.mkdir()
        result = subprocess.run(["git", "init", "-q"], cwd=parent, capture_output=True, text=True, env=fixture_env(), timeout=120)
        self.log.command(["git", "init", "-q"], result)
        self.assertEqual(result.returncode, 0, self.log.hint())
        nested = parent / "nested"
        self.repo.path.rename(nested)
        self.repo.path = nested
        (parent / ".git" / "modules").mkdir()
        self.repo.git("init", "-q", "--separate-git-dir", str(parent / ".git" / "modules" / "nested"))
        install_pre_commit_hook(parent / ".git" / "hooks", f'cd nested && exec "{sys.executable}" {HOOK_COPY}')

        def parent_git(*args: str) -> subprocess.CompletedProcess[str]:
            result = subprocess.run(["git", *args], cwd=parent, capture_output=True, text=True, env=fixture_env(), timeout=120)
            self.log.command(["git", *args], result)
            return result

        (parent / "README.md").write_text("parent\n", encoding="utf-8")
        self.assertEqual(parent_git("add", "README.md", "nested").returncode, 0, self.log.hint())
        result = parent_git("commit", "-q", "-m", "plain")
        self.assertEqual(result.returncode, 0, f"plain parent commit refused; {self.log.hint()}")
        (parent / "README.md").write_text("parent, again\n", encoding="utf-8")
        result = parent_git("commit", "-q", "-m", "only", "--only", "--", "README.md")
        self.assertEqual(result.returncode, 0, f"--only parent commit refused; {self.log.hint()}")
        # A commit made inside the nested checkout itself: git exports its
        # own GIT_DIR and temporary index, and that index is the one checked.
        install_pre_commit_hook(parent / ".git" / "modules" / "nested" / "hooks", f'exec "{sys.executable}" {HOOK_COPY}')
        self.repo.remove(self.frozen)
        result = self.repo.git("commit", "-q", "-m", "drop frozen", "--only", "--", self.frozen, check=False)
        self.assertNotEqual(result.returncode, 0, f"the nested deletion was committed; {self.log.hint()}")
        self.assertIn(f"deleted  {self.frozen}", result.stderr, self.log.hint())


def hook_definition(hook_id: str) -> dict:
    import yaml

    config = yaml.safe_load(PRE_COMMIT_CONFIG.read_text(encoding="utf-8"))
    for repo in config["repos"]:
        for hook in repo.get("hooks", []):
            if hook["id"] == hook_id:
                return hook
    raise AssertionError(f"{PRE_COMMIT_CONFIG} has no hook {hook_id}")


def install_prek_hooks(case: HookTestCase, repo: Fixture, hook_type: str, hook_ids: list[str]) -> dict[str, str]:
    """Install prek in the fixture with the real definitions of `hook_ids`
    and return the environment its git commands run with."""
    import yaml

    prek = shutil.which("prek")
    case.assertIsNotNone(prek, "prek must be on PATH (it is in the dev shell)")
    # A no-op beside the hooks under test: prek refuses to run when SKIP
    # leaves no hook at all, which the real configuration never does.
    noop = {"id": "noop", "name": "noop", "entry": "true", "language": "system", "always_run": True, "pass_filenames": False}
    config = {"repos": [{"repo": "local", "hooks": [hook_definition(h) for h in hook_ids] + [noop]}]}
    repo.write(".pre-commit-config.yaml", yaml.safe_dump(config, sort_keys=False))
    env = fixture_env(PREK_HOME=str(case.tmp / "prek-home"))
    result = subprocess.run(
        [prek, "install", "--hook-type", hook_type], cwd=repo.path, capture_output=True, text=True, env=env, timeout=120
    )
    repo.log.command([prek, "install", "--hook-type", hook_type], result)
    case.assertEqual(result.returncode, 0, repo.log.hint())
    return env


# ---------------------------------------------------------------------------
# The release-tag check and the push hook
# ---------------------------------------------------------------------------


class ReleaseTagTests(HookTestCase):
    """`--release-tags` and the `pre-push` hook `migrations-release-tags`.

    History on `agents`:

        old genesis 20260101000001 ── tag v0.0.1 (a retired lineage)
          └─ registered flatten to genesis 20260921000001
               └─ + 20260922000001_widgets ── tag v0.1.0
                    └─ + 20260923000001_gadgets ── tag v0.2.0
                         └─ + 20260924000001_untagged (the tip)
    """

    WIDGETS = migration_path(SQLITE_ROOT, 20260922000001, "widgets", "up")
    GADGETS = migration_path(POSTGRES_ROOT, 20260923000001, "gadgets", "up")

    def build(self, path: Path) -> Fixture:
        repo = Fixture(path, self.log)
        # Make the first commit a different (old) lineage: genesis 20260101000001.
        for root in (SQLITE_ROOT, POSTGRES_ROOT):
            for kind in ("up", "down"):
                (repo.path / migration_path(root, GENESIS_VERSION, "genesis", kind)).rename(
                    repo.path / migration_path(root, 20260101000001, "genesis", kind)
                )
        repo.repin()
        repo.commit("old lineage")
        repo.git("tag", "v0.0.1")
        repo.flatten(GENESIS_VERSION)
        repo.write_genesis(GENESIS_VERSION, GENESIS_SQL)
        repo.repin()
        repo.commit("flatten to 20260921000001")
        repo.add_migration(20260922000001, "widgets", "CREATE TABLE widgets (id TEXT);\n")
        repo.commit("widgets")
        repo.git("tag", "-a", "-m", "release", "v0.1.0")
        repo.add_migration(20260923000001, "gadgets", "CREATE TABLE gadgets (id TEXT);\n")
        repo.commit("gadgets")
        repo.git("tag", "v0.2.0")
        repo.add_migration(20260924000001, "untagged", "CREATE TABLE untagged (id TEXT);\n")
        repo.commit("untagged")
        return repo

    def check(self, repo: Fixture) -> tuple[subprocess.CompletedProcess[str], int]:
        result = repo.run_hook("--release-tags", "HEAD")
        self.assertEqual(result.returncode, 0, f"the release-tag check never fails; {self.log.hint()}")
        match = re.search(r"checked (\d+) release tag\(s\)", result.stderr)
        self.assertIsNotNone(match, self.log.hint())
        return result, int(match.group(1))

    def release_tag_check_warns_on_rewrite_without_flatten(self) -> None:
        repo = self.build(self.tmp / "repo")
        tip = repo.rev()
        result, qualifying = self.check(repo)
        # Vacuity guard: the two tags of the current lineage qualify; the
        # retired lineage's v0.0.1 does not.
        self.assertEqual(qualifying, 2, self.log.hint())
        self.assertIn("0 finding(s)", result.stderr)

        def scenario(name: str, change, *expected: str, quiet: bool = False) -> None:
            with self.subTest(name):
                repo.git("checkout", "-q", "-B", name, tip)
                change()
                repo.repin()
                repo.commit(name)
                result, _ = self.check(repo)
                for needle in expected:
                    self.assertIn(needle, result.stderr, self.log.hint())
                if quiet:
                    self.assertIn("0 finding(s)", result.stderr, self.log.hint())
                    self.assertNotIn("WARNING", result.stderr, self.log.hint())
                self.assertNotIn("v0.0.1", result.stderr, self.log.hint())

        scenario(
            "edit",
            lambda: repo.write(self.WIDGETS, "CREATE TABLE widgets (id TEXT, size INT);\n"),
            f"v0.1.0: modified {self.WIDGETS}",
            f"v0.2.0: modified {self.WIDGETS}",
            "WARNING",
        )
        scenario(
            "renumber",
            lambda: repo.rename_migration(20260923000001, "gadgets", 20260925000001, "gadgets"),
            f"v0.2.0: renumbered {self.GADGETS} -> {POSTGRES_ROOT}/20260925000001_gadgets.up.sql",
        )
        scenario(
            "delete",
            lambda: (repo.remove(self.WIDGETS), repo.remove(self.WIDGETS.replace(".up.", ".down."))),
            f"v0.1.0: deleted  {self.WIDGETS}",
        )
        scenario(
            "back-dated",
            lambda: repo.add_migration(20260922500000, "between", "CREATE TABLE between (id TEXT);\n"),
            f"v0.2.0: back-dated {SQLITE_ROOT}/20260922500000_between.up.sql (version 20260922500000 is below 20260923000001",
        )
        # The same rewrite inside a registered flatten reports nothing.
        scenario("flatten", lambda: repo.flatten(20261026000001), quiet=True)
        # A renumber of the untagged migration, and a comment-only edit of a
        # tagged one (the negative control), report nothing.
        scenario("untagged", lambda: repo.rename_migration(20260924000001, "untagged", 20260926000001, "untagged"), quiet=True)
        scenario("comment", lambda: repo.write(self.WIDGETS, "-- reworded\nCREATE TABLE widgets (id TEXT);\n"), quiet=True)

    def push_hook_warns_against_remote_release_tags(self) -> None:
        """A force push that rewrites a migration contained only in a tag of
        the remote: local `origin/agents` is stale, there are no local tags,
        and the tag is reachable only from the remote's value of the ref
        (which git hands the hook), not from the pushed commit."""
        for mode in ("prek", "git"):
            with self.subTest(mode):
                base = self.tmp / mode
                seed = self.build(base / "seed")
                remote = base / "remote.git"
                seed.git("clone", "-q", "--bare", str(seed.path), str(remote))
                local = base / "local"
                seed.git("clone", "-q", "--no-local", "-b", "agents", str(remote), str(local))
                clone = Fixture.__new__(Fixture)
                clone.path, clone.log = local, self.log
                clone.git("config", "commit.gpgsign", "false")
                clone.install_script(None)
                # The local view goes stale and loses every tag.
                for tag in clone.git("tag", "-l").stdout.split():
                    clone.git("tag", "-d", tag)
                clone.git("update-ref", "refs/remotes/origin/agents", "HEAD~3")
                # The local release: a new migration, pushed, then tagged on
                # the remote by someone else.
                clone.add_migration(20260925000001, "released", "CREATE TABLE released (id TEXT);\n")
                released = clone.commit("released")
                clone.git("push", "-q", "--no-verify", "origin", "agents")
                subprocess.run(["git", "tag", "v0.3.0", released], cwd=remote, check=True, env=fixture_env())
                clone.git("update-ref", "refs/remotes/origin/agents", "HEAD~4")
                # The rewrite: amend the released migration's meat.
                path = migration_path(SQLITE_ROOT, 20260925000001, "released", "up")
                clone.write(path, "CREATE TABLE released (id TEXT, size INT);\n")
                clone.repin()
                clone.git("add", "-A")
                clone.git("commit", "-q", "--amend", "-m", "released, rewritten")
                rewritten = clone.rev()
                if mode == "prek":
                    env = install_prek_hooks(self, clone, "pre-push", ["migrations-release-tags"])
                else:
                    hook = local / ".git" / "hooks" / "pre-push"
                    hook.write_text(f'#!/bin/sh\nexec "{sys.executable}" {HOOK_COPY} --pre-push "$@"\n', encoding="utf-8")
                    hook.chmod(0o755)
                    env = fixture_env()
                result = clone.git("push", "--force", "origin", "agents", check=False, env=env)
                output = result.stdout + result.stderr
                self.assertEqual(result.returncode, 0, f"the push must proceed; {self.log.hint()}")
                self.assertIn(f"v0.3.0: modified {path}", output, self.log.hint())
                self.assertIn("WARNING", output, self.log.hint())
                pushed = subprocess.run(
                    ["git", "rev-parse", "refs/heads/agents"], cwd=remote, capture_output=True, text=True, env=fixture_env()
                ).stdout.strip()
                self.assertEqual(pushed, rewritten, self.log.hint())
                # The user's own tags are untouched (the remote-tracking refs: see
                # test_push_hook_fetch_leaves_local_tags_and_remote_tracking_refs_alone).
                self.assertEqual(clone.git("tag", "-l").stdout.strip(), "", self.log.hint())

    def push_hook(self, repo: Fixture, remote: str, local_sha: str, remote_sha: str) -> subprocess.CompletedProcess[str]:
        """The hook as git runs it: the remote name and URL as arguments, one
        update line on stdin."""
        command = [sys.executable, str(repo.path / HOOK_COPY), "--pre-push", remote, remote]
        stdin = f"refs/heads/agents {local_sha} refs/heads/agents {remote_sha}\n"
        result = subprocess.run(
            command, cwd=repo.path, input=stdin, capture_output=True, text=True, env=fixture_env(), timeout=300
        )
        repo.log.command(command, result)
        return result

    def test_push_hook_fetch_leaves_local_tags_and_remote_tracking_refs_alone(self) -> None:
        """The hook fetches the remote's tags and branch into
        refs/ah-migration-hooks/ only: a stale `origin/agents` stays stale (git
        would otherwise update it opportunistically from the configured fetch
        refspec) and no tag appears in refs/tags."""
        seed = self.build(self.tmp / "seed")
        remote = self.tmp / "remote.git"
        seed.git("clone", "-q", "--bare", str(seed.path), str(remote))
        clone = Fixture.__new__(Fixture)
        clone.path, clone.log = self.tmp / "local", self.log
        seed.git("clone", "-q", "--no-local", "-b", "agents", str(remote), str(clone.path))
        clone.install_script(None)
        for tag in clone.git("tag", "-l").stdout.split():
            clone.git("tag", "-d", tag)
        stale = clone.rev("HEAD~1")
        clone.git("update-ref", "refs/remotes/origin/agents", stale)
        remote_tip = clone.rev("HEAD")
        result = self.push_hook(clone, "origin", remote_tip, remote_tip)
        self.assertEqual(result.returncode, 0, self.log.hint())
        # Vacuity guard: the fetched tags were really compared.
        self.assertIn("checked 2 release tag(s)", result.stderr, self.log.hint())
        self.assertEqual(clone.rev("refs/remotes/origin/agents"), stale, self.log.hint())
        self.assertEqual(clone.git("tag", "-l").stdout.strip(), "", self.log.hint())
        self.assertEqual(clone.rev("refs/ah-migration-hooks/origin/heads/agents"), remote_tip, self.log.hint())

    def test_push_hook_degrades_to_local_tags_when_the_remote_is_unreachable(self) -> None:
        """Offline (the fetch fails): the hook says so, checks the local tags
        instead, still warns about a rewrite, and exits 0."""
        repo = self.build(self.tmp / "repo")
        repo.write(self.WIDGETS, "CREATE TABLE widgets (id TEXT, size INT);\n")
        repo.repin()
        sha = repo.commit("edit a released migration")
        unreachable = str(self.tmp / "no-such-remote.git")
        result = self.push_hook(repo, unreachable, sha, "0" * 40)
        self.assertEqual(result.returncode, 0, self.log.hint())
        self.assertIn("checking the local tags instead", result.stderr, self.log.hint())
        self.assertIn(f"v0.1.0: modified {self.WIDGETS}", result.stderr, self.log.hint())

    def test_push_to_a_non_release_ref_is_not_checked(self) -> None:
        repo = self.build(self.tmp / "repo")
        repo.write(self.WIDGETS, "CREATE TABLE widgets (id TEXT, size INT);\n")
        repo.commit("edit")
        repo.write(guard.RELEASE_REFS_PATH, 'refs = ["agents", "dev", "stable"]\n')
        sha = repo.rev()
        stdin = f"refs/heads/feature {sha} refs/heads/feature {'0' * 40}\n"
        result = subprocess.run(
            [sys.executable, str(repo.path / HOOK_COPY), "--pre-push"],
            cwd=repo.path, input=stdin, capture_output=True, text=True, env=fixture_env(), timeout=120,
        )
        repo.log.command(["--pre-push (feature)"], result)
        self.assertEqual((result.returncode, result.stderr), (0, ""), self.log.hint())

    def test_push_updates_from_stdin_and_from_prek_variables(self) -> None:
        sha, old = "a" * 40, "b" * 40
        self.assertEqual(
            guard.push_updates(f"refs/heads/x {sha} refs/heads/agents {old}\nrefs/heads/y {sha} refs/heads/dev {'0' * 40}\n", {}),
            [guard.PushUpdate(sha, "refs/heads/agents", old), guard.PushUpdate(sha, "refs/heads/dev", None)],
        )
        env = {"PRE_COMMIT_TO_REF": sha, "PRE_COMMIT_FROM_REF": old, "PRE_COMMIT_REMOTE_BRANCH": "refs/heads/agents"}
        self.assertEqual(guard.push_updates("", env), [guard.PushUpdate(sha, "refs/heads/agents", old)])
        self.assertEqual(guard.push_updates("", {}), [])


# ---------------------------------------------------------------------------
# Retired geneses, checksums and the SQL normalizer
# ---------------------------------------------------------------------------


class RetiredGenesesTests(HookTestCase):
    CHECKSUM = "a" * 96

    def test_valid_file(self) -> None:
        text = (
            f'[[retired]]\nroot = "{SQLITE_ROOT}"\nversion = {GENESIS_VERSION}\n'
            f'normalized_checksums = ["{self.CHECKSUM}"]\nraw_checksums = ["{"b" * 96}"]\n'
        )
        (entry,) = guard.parse_retired_geneses(text.encode())
        self.assertEqual((entry.root, entry.version, entry.normalized_checksums), (SQLITE_ROOT, GENESIS_VERSION, (self.CHECKSUM,)))
        self.assertEqual(guard.parse_retired_geneses(None), [])

    def test_malformed_files_are_refused(self) -> None:
        for text in (
            "not toml = ",
            "x = 1\n",
            f'[[retired]]\nroot = "{ROUTING_ROOT}"\nversion = 1\nnormalized_checksums = ["{self.CHECKSUM}"]\n',
            f'[[retired]]\nroot = "{SQLITE_ROOT}"\nversion = "1"\nnormalized_checksums = ["{self.CHECKSUM}"]\n',
            f'[[retired]]\nroot = "{SQLITE_ROOT}"\nversion = 1\nnormalized_checksums = []\n',
            f'[[retired]]\nroot = "{SQLITE_ROOT}"\nversion = 1\nnormalized_checksums = ["ABC"]\n',
            f'[[retired]]\nroot = "{SQLITE_ROOT}"\nversion = 1\nnormalized_checksums = ["{self.CHECKSUM}"]\nextra = 1\n',
        ):
            with self.subTest(text=text), self.assertRaises(ValueError):
                guard.parse_retired_geneses(text.encode())


class ChecksumModeTests(HookTestCase):
    def test_checksum_mode_prints_the_normalized_sha384(self) -> None:
        repo = Fixture(self.tmp / "repo", self.log)
        raw = "-- header\nCREATE TABLE a (id TEXT);\n"
        repo.write("one.sql", raw)
        repo.write("two.sql", "/* different header */ CREATE TABLE a (id TEXT);")
        result = repo.run_hook("--checksum", "one.sql", "two.sql")
        self.assertEqual(result.returncode, 0, self.log.hint())
        lines = result.stdout.splitlines()
        self.assertEqual(len(lines), 2)
        for line in lines:
            checksum, _, _ = line.partition("  ")
            self.assertEqual(checksum, guard.sql_checksum(raw))
        self.assertTrue(lines[0].endswith("  one.sql"))


class SqlNormalizationTests(HookTestCase):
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


# The milestone's Verification names these two tests exactly
# (milestones/2026-10-24-Local-State-Isolation.milestones.org, DBISO-M5).
# unittest only collects methods prefixed `test`, so they are added here.
EXACTLY_NAMED = (
    (ReleaseTagTests, "release_tag_check_warns_on_rewrite_without_flatten"),
    (ReleaseTagTests, "push_hook_warns_against_remote_release_tags"),
)


def load_tests(loader: unittest.TestLoader, tests: unittest.TestSuite, pattern: str | None) -> unittest.TestSuite:
    for case, name in EXACTLY_NAMED:
        tests.addTest(case(name))
    return tests


if __name__ == "__main__":
    unittest.main()
