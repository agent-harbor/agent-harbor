#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Gate: database migration files are append-only.
#
# Why this exists
# ---------------
# The migration runner records the SHA-384 of every migration file when it
# applies it and refuses to open a database whose file no longer hashes the
# same ("was previously applied but has been modified"). Between 2026-02 and
# 2026-09 issued migrations were edited in place five separate times (comment
# rewrites, relocated backfills, a back-dated version), and each edit needed a
# bespoke checksum-rewrite shim so already-migrated databases could still be
# opened. The chain was finally flattened into one genesis migration and every
# shim deleted (see docs/Database-Migrations.md). This hook is one half of the
# guarantee that it never has to happen again; the other half is
# `crates/ah-local-db/tests/migration_policy.rs`, which pins the bytes of every
# migration file and rejects back-dated versions.
#
# What it checks
# --------------
# For every staged change under a migration root, only additions are allowed.
# A modification, deletion, rename or type change of an existing file is a
# policy violation and the commit is refused with the fix spelled out: revert
# the file and add a NEW migration whose version is above every existing one.
#
# `--diff-range A..B` checks a pushed range instead of the index (for CI).

from __future__ import annotations

import argparse
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# Repository-relative directories governed by the policy. Keep in sync with
# `PINNED_MIGRATION_ROOTS` in crates/ah-local-db/tests/migration_policy.rs.
MIGRATION_ROOTS: tuple[str, ...] = (
    "crates/ah-local-db/migrations/",
    "crates/ah-notification-routing/migrations/",
)

POLICY = (
    "Database migrations are immutable once committed (docs/Database-Migrations.md):\n"
    "  * never edit, rename or delete an existing migration file -- the runner\n"
    "    validates its recorded SHA-384 on every open, so every already-migrated\n"
    "    database would refuse to start;\n"
    "  * ship schema changes as a NEW migration whose version is greater than\n"
    "    every existing one (forward-only, no back-dating);\n"
    "  * then append its checksum to\n"
    "    crates/ah-local-db/tests/fixtures/migration_checksums.sha384 and update\n"
    "    MIGRATION_CHECKSUM_MANIFEST_SHA384 in crates/ah-local-db/tests/migration_policy.rs.\n"
    "Restore the original bytes of the files listed above and try again. A deliberate,\n"
    "reviewed exception (a schema reset such as the 2026-09 genesis flattening) is\n"
    "committed with `SKIP=migrations-append-only` and must be called out in the commit\n"
    "message; the pin test in migration_policy.rs still has to be updated with it."
)


def is_migration_path(path: str) -> bool:
    return any(path.startswith(root) for root in MIGRATION_ROOTS)


def violations(name_status: str) -> list[str]:
    """Return one human-readable line per disallowed change.

    `name_status` is `git diff --name-status -z` output: NUL-separated records
    of `<status>\\0<path>` (or `<status>\\0<old>\\0<new>` for renames/copies).
    Additions (`A`) and copies (`C`, the source is untouched) are allowed
    everywhere; anything else touching a migration root is refused.
    """
    fields = [field for field in name_status.split("\0")]
    problems: list[str] = []
    index = 0
    while index < len(fields):
        status = fields[index]
        if status == "":
            index += 1
            continue
        kind = status[0]
        if kind in ("R", "C"):
            old, new = fields[index + 1], fields[index + 2]
            index += 3
            if kind == "R" and (is_migration_path(old) or is_migration_path(new)):
                problems.append(f"renamed  {old} -> {new}")
            continue
        path = fields[index + 1]
        index += 2
        if not is_migration_path(path):
            continue
        if kind == "A":
            continue
        label = {"M": "modified", "D": "deleted", "T": "type-changed"}.get(kind, f"changed ({status})")
        problems.append(f"{label:<9}{path}")
    return problems


def staged_name_status(diff_range: str | None) -> str:
    command = ["git", "diff", "--name-status", "-z", "--no-renames"]
    if diff_range:
        command.append(diff_range)
    else:
        command.append("--cached")
    command.extend(["--", *MIGRATION_ROOTS])
    return subprocess.run(
        command,
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    ).stdout


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--diff-range",
        help="check this commit range (e.g. origin/main..HEAD) instead of the staged index",
    )
    parser.add_argument("paths", nargs="*", help="ignored; the hook inspects git itself")
    arguments = parser.parse_args()
    problems = violations(staged_name_status(arguments.diff_range))
    if not problems:
        return 0
    print("migrations-append-only: refusing changes to existing migration files:", file=sys.stderr)
    for problem in problems:
        print(f"  {problem}", file=sys.stderr)
    print(POLICY, file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
