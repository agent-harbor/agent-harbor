#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Assert that boundary-crossing dependencies resolve identically in both
Cargo workspaces.

WHY THIS EXISTS
---------------
This repo and the commercial ``platform/`` submodule are two SEPARATE Cargo
workspaces that nonetheless share code by cross-workspace ``path`` dependency,
in both directions:

  * ``crates/ah-rest-server`` depends on ``platform/crates/ah-auth`` and
    ``platform/crates/ah-platform-api``;
  * ``platform/crates/ah-platform-api`` depends back on ``crates/ah-local-db``.

Each workspace has its OWN ``Cargo.lock``. A shared crate declaring a range
requirement like ``sqlx = "0.8"`` therefore resolves independently on each side,
and the same source file can be compiled against two different dependency
versions depending on which workspace built it.

That is not hypothetical. Before this check existed, the platform workspace
resolved sqlx 0.8.6 (libsqlite3-sys 0.30.1) while this workspace resolved sqlx
0.8.0 (libsqlite3-sys 0.28.0). Platform CI tested ``ah-platform-api`` — and the
shared ``ah-local-db`` — against a sqlx that the shipped ``ah-rest-server``
binary never links. For crates whose entire purpose is forced-RLS Postgres
behaviour, a green suite on one side proved nothing about the other.

Nothing in Cargo detects this: both workspaces build and test happily. The
divergence is silent by construction, which is exactly why it needs an explicit
assertion.

WHAT IS CHECKED
---------------
Only ``_ALIGNED_CRATES`` below — crates whose types cross the path-dependency
boundary (so a version skew is an ABI/semantics hazard, not just duplication) or
which are native-link singletons. Deliberately NOT every shared crate: the two
graphs legitimately differ in plenty of leaf dependencies, and flagging those
would make the check noise that people learn to ignore.

Add a crate here when it starts appearing in the public API of a crate shared
across the boundary.

Usage:
    scripts/check-workspace-dep-alignment.py

Exits 0 when aligned or when the platform submodule is not checked out (an
open-source checkout has nothing to compare against), 1 on a mismatch.
"""

from __future__ import annotations

import sys
import tomllib
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parent.parent
_PARENT_LOCK = _REPO_ROOT / "Cargo.lock"
_PLATFORM_LOCK = _REPO_ROOT / "platform" / "Cargo.lock"

# Crates that MUST resolve to the same version in both workspaces.
#
# sqlx family: `PgPool`, `AnyPool`, `Executor`, the `Row`/`Type` traits and the
#   migration runner all cross between `ah-local-db` (ours) and
#   `ah-platform-api` (theirs). Two sqlx minors either fail to compile at the
#   boundary or, worse, compile while behaving differently.
# libsqlite3-sys: sets `links = "sqlite3"`, so Cargo allows exactly one
#   semver-major per graph. A skew here means the two workspaces cannot ever be
#   merged and pins the sqlx line transitively (see the `rusqlite`/`rookie` note
#   in the root Cargo.toml).
_ALIGNED_CRATES = (
    "sqlx",
    "sqlx-core",
    "sqlx-macros",
    "sqlx-postgres",
    "sqlx-sqlite",
    "libsqlite3-sys",
)


def _versions(lock_path: Path) -> dict[str, set[str]]:
    """Map crate name -> set of versions present in *lock_path*.

    A set rather than a scalar because a lockfile may legitimately carry several
    majors of the same crate; the check compares the whole set so a skew hidden
    behind a duplicate is still caught.
    """
    with lock_path.open("rb") as handle:
        lock = tomllib.load(handle)

    versions: dict[str, set[str]] = {}
    for package in lock.get("package", []):
        name = package.get("name")
        version = package.get("version")
        if name and version:
            versions.setdefault(name, set()).add(version)
    return versions


def main() -> int:
    if not _PLATFORM_LOCK.is_file():
        # Open-source checkout without the private submodule: nothing to align.
        print(
            "platform/Cargo.lock not present (submodule not checked out) — "
            "skipping workspace dependency alignment check."
        )
        return 0

    parent = _versions(_PARENT_LOCK)
    platform = _versions(_PLATFORM_LOCK)

    mismatches: list[tuple[str, set[str], set[str]]] = []
    for crate in _ALIGNED_CRATES:
        ours = parent.get(crate, set())
        theirs = platform.get(crate, set())
        # A crate absent from one side is not a mismatch: the workspaces do not
        # have to use the same crates, only to agree when they both do.
        if ours and theirs and ours != theirs:
            mismatches.append((crate, ours, theirs))

    if not mismatches:
        print(
            f"workspace dependency alignment OK "
            f"({len(_ALIGNED_CRATES)} crates checked against platform/Cargo.lock)"
        )
        return 0

    print(
        "error: dependency versions diverge between the two Cargo workspaces.",
        file=sys.stderr,
    )
    print(file=sys.stderr)
    for crate, ours, theirs in mismatches:
        print(
            f"  {crate}:\n"
            f"      Cargo.lock          {', '.join(sorted(ours))}\n"
            f"      platform/Cargo.lock {', '.join(sorted(theirs))}",
            file=sys.stderr,
        )
    print(file=sys.stderr)
    print(
        "These crates cross the path-dependency boundary between the two\n"
        "workspaces, so a skew means the shared source is compiled against\n"
        "different dependencies depending on which side built it — and both\n"
        "sides still pass their own tests. See the `[patch.crates-io]` notes in\n"
        "Cargo.toml and platform/Cargo.toml for the constraint chain, then\n"
        "realign with:\n"
        "\n"
        "    cargo update --manifest-path platform/Cargo.toml -p <crate> --precise <version>\n",
        file=sys.stderr,
    )
    return 1


if __name__ == "__main__":
    sys.exit(main())
