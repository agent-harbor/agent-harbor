#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Exact embedding across incremental builds (DBISO-M7, DBISO-AREQ11).

specs/Database-Promotion-Gates.md § Rules, rule 4: a build embeds exactly the
migration files of its tree, including files added since the previous
incremental build. sqlx-macros-core 0.8.0's `migrate!` `include_str!`s only
the files that exist when it expands, and Cargo used to have no reason to
re-expand it when a file was *added*, so an incremental build kept the old
set. `crates/ah-local-db/build.rs` now watches both migration roots and
compiles in their set digests.

This test proves it end to end with real incremental builds:

1. copy the working tree (tracked and untracked, non-ignored files of the
   repository and of the `platform` submodule) to a scratch directory, and
   build `ah-local-db`'s `embedded_migration_sets` example with a scratch
   `CARGO_TARGET_DIR`, so neither the real tree nor the shared target is
   touched;
2. run the binary: for each root it reports the head version and digest the
   build script compiled in, and the same computed from what
   `sqlx::migrate!` embedded. Both must equal the digest of the files on
   disk, computed here independently with the Python port of the normalizer
   (`scripts/hooks/check-migrations-append-only.py`);
3. without touching any Rust source, repeatedly change the migration files,
   rebuild incrementally and re-check: a file added to the SQLite root (head
   and digest change), a comment-only edit of it (digest unchanged: the
   checksums are normalized), an edit of its SQL (digest changes, head
   unchanged), its deletion (back to the original set), and a file added to
   the PostgreSQL root (only that root changes).

`--falsify` applies the falsifying mutation first: the build script watches
only itself instead of the migration roots (the pre-fix behaviour). The run
must then fail at step 3's first rebuild, which proves the test detects a
stale embedding. A falsified run exits 0 only when it fails as predicted.

Output: one line on success; on failure the path and size of the log, which
holds every command, its output and each observation.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from types import ModuleType

REPO_ROOT = Path(__file__).resolve().parents[1]
CRATE = "crates/ah-local-db"
SQLITE_ROOT = "migrations"
POSTGRES_ROOT = "migrations/postgres"
EXAMPLE = "embedded_migration_sets"
# Free space the scratch build must leave on the scratch filesystem.
MIN_FREE_BYTES = 20 * 1024**3
PROBE_DESCRIPTION = "incremental_embedding_probe"


class Failure(Exception):
    """An expectation of the test did not hold."""


class Log:
    """The test's own log file: every command, output and observation."""

    def __init__(self, directory: Path) -> None:
        directory.mkdir(parents=True, exist_ok=True)
        stamp = time.strftime("%Y%m%dT%H%M%S")
        self.path = directory / f"incremental-migration-embedding-{stamp}-{os.getpid()}.log"
        self._file = self.path.open("w", encoding="utf-8")

    def write(self, text: str) -> None:
        self._file.write(text if text.endswith("\n") else text + "\n")
        self._file.flush()

    def close(self) -> None:
        self._file.close()


def load_normalizer(tree: Path) -> ModuleType:
    """The hook module of the copied tree, whose `sql_checksum` is the
    Python port of the runner's normalized checksum."""
    path = tree / "scripts/hooks/check-migrations-append-only.py"
    spec = importlib.util.spec_from_file_location("check_migrations_append_only", path)
    if spec is None or spec.loader is None:
        raise Failure(f"cannot load the normalizer from {path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def expected_set(normalizer: ModuleType, crate_dir: Path, root: str) -> dict:
    """The set of `root` as the spec defines it, computed from the files on
    disk: SHA-384 of `<normalized checksum>  <path>\\n` lines in path order,
    for every regular file directly in the root named `<int>_<...>.sql`."""
    entries = []
    for child in (crate_dir / root).iterdir():
        if not child.is_file():
            continue
        version, sep, rest = child.name.partition("_")
        if not sep or not rest.endswith(".sql"):
            continue
        sql = child.read_bytes().decode("utf-8")
        entries.append((f"{root}/{child.name}", int(version), normalizer.sql_checksum(sql)))
    entries.sort(key=lambda entry: entry[0].encode("utf-8"))
    text = "".join(f"{checksum}  {path}\n" for path, _, checksum in entries)
    return {
        "head_version": max((version for _, version, _ in entries), default=None),
        "file_count": len(entries),
        "digest": hashlib.sha384(text.encode("utf-8")).hexdigest(),
    }


def tracked_files(source: Path) -> list[str]:
    """Tracked and untracked, non-ignored files of the repository and of its
    `platform` submodule, relative to `source`."""

    def ls_files(directory: Path) -> list[str]:
        output = subprocess.run(
            ["git", "-C", str(directory), "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
            check=True,
            capture_output=True,
        ).stdout
        return [name for name in output.decode("utf-8").split("\0") if name]

    files = ls_files(source)
    platform = source / "platform"
    if (platform / ".git").exists():
        files.extend(f"platform/{name}" for name in ls_files(platform))
    return files


def copy_tree(source: Path, destination: Path, log: Log) -> None:
    copied = 0
    for name in tracked_files(source):
        origin = source / name
        if origin.is_dir() and not origin.is_symlink():
            # The `platform` gitlink: its files are listed separately.
            continue
        if not origin.exists() and not origin.is_symlink():
            # Tracked but deleted in the working tree.
            continue
        target = destination / name
        target.parent.mkdir(parents=True, exist_ok=True)
        if origin.is_symlink():
            os.symlink(os.readlink(origin), target)
        else:
            shutil.copy2(origin, target)
        copied += 1
    log.write(f"copied {copied} files from {source} to {destination}")


def rust_sources(tree: Path) -> dict[str, int]:
    """Modification times of every Rust source of the crates under test, to
    prove the test never touches one."""
    stamps = {}
    for crate in (CRATE, "crates/ah-db-migrations"):
        for path in (tree / crate).rglob("*.rs"):
            stamps[str(path.relative_to(tree))] = path.stat().st_mtime_ns
    return stamps


def falsify(tree: Path, log: Log) -> None:
    """The falsifying mutation: the build script watches only itself, as if
    the migration roots were untracked (the behaviour before the fix)."""
    path = tree / "crates/ah-db-migrations/src/build_script.rs"
    text = path.read_text(encoding="utf-8")
    needle = 'writeln!(directives, "cargo:rerun-if-changed={}", root.root)'
    if needle not in text:
        raise Failure(f"the falsifying mutation no longer applies to {path}")
    path.write_text(
        text.replace(needle, 'writeln!(directives, "cargo:rerun-if-changed=build.rs")'),
        encoding="utf-8",
    )
    log.write("falsify: the build script now watches build.rs only")


class Harness:
    def __init__(self, tree: Path, target: Path, jobs: int, log: Log) -> None:
        self.tree = tree
        self.crate_dir = tree / CRATE
        self.log = log
        self.normalizer = load_normalizer(tree)
        self.env = dict(os.environ, CARGO_TARGET_DIR=str(target), CARGO_TERM_COLOR="never")
        self.jobs = jobs
        self.binary = target / "debug" / "examples" / EXAMPLE
        self.builds = 0

    def build_and_report(self, label: str) -> dict:
        self.builds += 1
        command = [
            "cargo", "build", "--locked", "-j", str(self.jobs),
            "-p", "ah-local-db", "--example", EXAMPLE,
        ]
        self.log.write(f"\n=== build {self.builds}: {label}\n$ {' '.join(command)}")
        started = time.monotonic()
        result = subprocess.run(
            command, cwd=self.tree, env=self.env, capture_output=True, text=True
        )
        self.log.write(result.stdout + result.stderr)
        self.log.write(f"build took {time.monotonic() - started:.1f}s, exit {result.returncode}")
        if result.returncode != 0:
            raise Failure(f"build {self.builds} ({label}) failed")
        report = subprocess.run(
            [str(self.binary)], cwd=self.tree, env=self.env, capture_output=True, text=True
        )
        self.log.write(f"$ {self.binary}\n{report.stdout}{report.stderr}")
        if report.returncode != 0:
            raise Failure(f"{EXAMPLE} exited {report.returncode}")
        roots = json.loads(report.stdout)["migration_roots"]
        return {entry["root"]: entry for entry in roots}

    def check(self, label: str) -> dict:
        """Build, and require each root's compiled and embedded set to be the
        set on disk. Returns the reported sets by root."""
        reported = self.build_and_report(label)
        for root in (SQLITE_ROOT, POSTGRES_ROOT):
            expected = expected_set(self.normalizer, self.crate_dir, root)
            entry = reported.get(root)
            self.log.write(f"{root}: expected {expected}, reported {entry}")
            if entry is None:
                raise Failure(f"{label}: the binary does not report {root}")
            for prefix in ("", "migrator_"):
                actual = {key: entry[prefix + key] for key in expected}
                if actual != expected:
                    source = "the build script" if not prefix else "sqlx::migrate!"
                    raise Failure(
                        f"{label}: {source} embedded a stale set for {root}: "
                        f"{actual} instead of {expected}"
                    )
        return reported


def run(args: argparse.Namespace, log: Log, scratch: Path) -> None:
    tree = scratch / "tree"
    copy_tree(args.source, tree, log)
    if args.falsify:
        falsify(tree, log)
    harness = Harness(tree, scratch / "target", args.jobs, log)
    sqlite_dir = harness.crate_dir / SQLITE_ROOT
    postgres_dir = harness.crate_dir / POSTGRES_ROOT
    sources_before = rust_sources(tree)

    def expect(condition: bool, message: str) -> None:
        log.write(f"expect: {message}: {'ok' if condition else 'FAILED'}")
        if not condition:
            raise Failure(message)

    baseline = harness.check("baseline")
    base_sqlite = baseline[SQLITE_ROOT]
    base_postgres = baseline[POSTGRES_ROOT]
    expect(base_sqlite["file_count"] >= 2, "the SQLite root embeds at least the genesis pair")

    probe_version = base_sqlite["head_version"] + 1
    probe = sqlite_dir / f"{probe_version}_{PROBE_DESCRIPTION}.up.sql"
    probe.write_text("CREATE TABLE incremental_embedding_probe (id TEXT);\n", encoding="utf-8")
    added = harness.check("added a SQLite migration")[SQLITE_ROOT]
    expect(added["head_version"] == probe_version, "an added file moves the head")
    expect(added["digest"] != base_sqlite["digest"], "an added file changes the digest")

    probe.write_text(
        "-- explanatory comment\nCREATE TABLE incremental_embedding_probe (id TEXT);\n",
        encoding="utf-8",
    )
    commented = harness.check("comment-only edit")[SQLITE_ROOT]
    expect(commented["digest"] == added["digest"], "a comment-only edit keeps the digest")

    probe.write_text("CREATE TABLE incremental_embedding_probe (id INTEGER);\n", encoding="utf-8")
    edited = harness.check("edited the SQL")[SQLITE_ROOT]
    expect(edited["digest"] != added["digest"], "an edit of the SQL changes the digest")
    expect(edited["head_version"] == probe_version, "an edit keeps the head")

    probe.unlink()
    deleted = harness.check("deleted the added migration")
    expect(deleted[SQLITE_ROOT]["digest"] == base_sqlite["digest"], "deletion restores the digest")
    expect(
        deleted[SQLITE_ROOT]["head_version"] == base_sqlite["head_version"],
        "deletion restores the head",
    )

    pg_version = base_postgres["head_version"] + 1
    pg_probe = postgres_dir / f"{pg_version}_{PROBE_DESCRIPTION}.up.sql"
    pg_probe.write_text("CREATE TABLE incremental_embedding_probe (id TEXT);\n", encoding="utf-8")
    pg_added = harness.check("added a PostgreSQL migration")
    expect(pg_added[POSTGRES_ROOT]["head_version"] == pg_version, "the PostgreSQL head moves")
    expect(
        pg_added[POSTGRES_ROOT]["digest"] != base_postgres["digest"],
        "the PostgreSQL digest changes",
    )
    expect(
        pg_added[SQLITE_ROOT]["digest"] == base_sqlite["digest"],
        "the SQLite set does not include the PostgreSQL root",
    )

    expect(rust_sources(tree) == sources_before, "no Rust source was touched")
    log.write(f"\nPASS after {harness.builds} builds")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--source", type=Path, default=REPO_ROOT, help="checkout to copy (default: this one)")
    parser.add_argument("--jobs", type=int, default=max(1, min(8, (os.cpu_count() or 2) // 2)))
    parser.add_argument("--falsify", action="store_true", help="apply the falsifying mutation; the run must fail")
    parser.add_argument("--keep", action="store_true", help="keep the scratch tree and target")
    args = parser.parse_args()
    args.source = args.source.resolve()

    log_dir = Path(os.environ.get("AH_TEST_LOG_DIR", REPO_ROOT / "target" / "test-logs"))
    log = Log(log_dir)
    scratch_parent = Path(tempfile.gettempdir())
    free = shutil.disk_usage(scratch_parent).free
    if free < MIN_FREE_BYTES:
        print(f"refusing to start: {free / 1024**3:.1f} GiB free under {scratch_parent}, need 20", file=sys.stderr)
        return 2
    scratch = Path(tempfile.mkdtemp(prefix="ah-incremental-embedding-", dir=scratch_parent))
    log.write(f"scratch: {scratch}\nsource: {args.source}\nfalsify: {args.falsify}")
    failure: str | None = None
    try:
        run(args, log, scratch)
    except (Failure, subprocess.SubprocessError, OSError, ValueError, KeyError) as error:
        failure = f"{type(error).__name__}: {error}"
        log.write(f"\nFAIL: {failure}")
    finally:
        if args.keep:
            log.write(f"kept {scratch}")
        else:
            shutil.rmtree(scratch, ignore_errors=True)
        log.close()

    size = log.path.stat().st_size
    if args.falsify:
        if failure is None or "embedded a stale set" not in failure:
            print(
                f"FALSIFY FAILED: expected a stale embedding, got {failure or 'a pass'}; "
                f"log {log.path} ({size} bytes)",
                file=sys.stderr,
            )
            return 1
        print(f"falsified as expected ({failure}); log {log.path} ({size} bytes)")
        return 0
    if failure is not None:
        print(f"FAIL: {failure}\nlog: {log.path} ({size} bytes)", file=sys.stderr)
        return 1
    print("incremental migration embedding: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
