#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# prek hook: every npm lockfile that `repro.nim` installs from must be
# committed, non-empty, and a real pin.
#
# Why this exists
# ---------------
# `.gitignore` carries a bare `package-lock.json`, which ignores the name at
# every depth. A lockfile a `repro.nim` task depends on therefore has to be
# un-ignored by an explicit negation, and nothing reminds anyone of that. When
# the negation is missing, `git add` reports success and stages nothing, so
# the defect is invisible locally -- the author's own checkout still has the
# file on disk and the task keeps working for them alone. Everyone else gets:
#
#     cp: scripts/agent-tools/package-lock.json: No such file or directory
#
# That is how `repro run setup-agent-tools` shipped unusable: the task was
# written against a lockfile that was never committed.
#
# Three distinct ways to get this wrong, so three separate assertions:
#
#   1. The file is absent, or ignored and untracked -- the original defect.
#   2. The file is tracked but its indexed blob is EMPTY. `git add -N` (the
#      intent-to-add that `bin/home-switch`-style tooling and some editors
#      issue) stages the path with the empty blob e69de29. A reviewer sees the
#      path appear in `git status`, and every file-reading check still passes,
#      but what lands is zero bytes. This nearly shipped once already.
#   3. The file is tracked and non-empty but is not a pin: unparseable, or
#      carrying entries with no `integrity`. A lockfile without integrity
#      hashes resolves to whatever the registry serves today, which is the one
#      property the lockfile exists to remove.
#
# The paths are discovered from `repro.nim` rather than listed here, so a new
# task that installs from a new lockfile is covered the day it is written and
# cannot forget to register itself.

from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
REPRO_NIM = ROOT / "repro.nim"

# At least one path segment before the filename: a bare `package-lock.json` in
# `repro.nim` is the copy DESTINATION under `.repro/`, which is generated and
# must not be required to exist in a fresh checkout.
LOCKFILE_RE = re.compile(r"(?<![\w./-])((?:[\w.-]+/)+package-lock\.json)\b")


def referenced_lockfiles(source: str) -> list[str]:
    """Lockfile paths `repro.nim` installs from, de-duplicated, in order."""

    seen: dict[str, None] = {}
    for match in LOCKFILE_RE.finditer(source):
        seen.setdefault(match.group(1), None)
    return list(seen)


def _git(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ("git", *args),
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )


def _indexed_blob_size(path: str) -> int | None:
    """Size of `path`'s blob in the index, or None when it is not tracked."""

    staged = _git("ls-files", "-s", "--", path)
    if staged.returncode != 0 or not staged.stdout.strip():
        return None
    # `<mode> <sha> <stage>\t<path>`
    sha = staged.stdout.split()[1]
    size = _git("cat-file", "-s", sha)
    if size.returncode != 0:
        return None
    return int(size.stdout.strip())


def check(path: str) -> str | None:
    """Return a complaint about `path`, or None when it is a committed pin."""

    size = _indexed_blob_size(path)
    if size is None:
        ignored = _git("check-ignore", "-q", "--", path).returncode == 0
        if ignored:
            return (
                f"{path}: installed from by repro.nim, but untracked and "
                f"ignored by .gitignore. Add `!{path}` to .gitignore, then "
                f"`git add {path}`."
            )
        return f"{path}: installed from by repro.nim, but not tracked by git."
    if size == 0:
        return (
            f"{path}: tracked but its indexed blob is empty (0 bytes). This is "
            f"`git add -N` intent-to-add, not content; re-add the real file."
        )

    on_disk = ROOT / path
    if not on_disk.exists():
        return f"{path}: tracked but missing from the working tree."
    try:
        data = json.loads(on_disk.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        return f"{path}: tracked but not parseable as JSON ({exc})."

    packages = data.get("packages")
    if not isinstance(packages, dict) or len(packages) <= 1:
        return (
            f"{path}: parses, but carries no dependency entries. An empty "
            f"lockfile pins nothing."
        )

    unpinned = sorted(
        name
        for name, meta in packages.items()
        if name
        and isinstance(meta, dict)
        and not (meta.get("integrity") or meta.get("inBundle") or meta.get("link"))
    )
    if unpinned:
        shown = ", ".join(unpinned[:5])
        more = f" (+{len(unpinned) - 5} more)" if len(unpinned) > 5 else ""
        return (
            f"{path}: {len(unpinned)} entries carry neither `integrity` nor "
            f"`inBundle`, so they resolve to whatever the registry serves "
            f"today: {shown}{more}."
        )
    return None


def main(argv: list[str]) -> int:
    del argv  # pass_filenames: false -- the paths come from repro.nim.
    if not REPRO_NIM.exists():
        print(f"{REPRO_NIM} not found", file=sys.stderr)
        return 1

    paths = referenced_lockfiles(REPRO_NIM.read_text(encoding="utf-8"))
    if not paths:
        # Not a pass by default: repro.nim installing from no lockfile at all
        # would more likely mean the regex stopped matching than that the
        # tasks were removed.
        print(
            "no lockfile paths found in repro.nim -- if the npm tasks were "
            "removed, remove this hook too; otherwise LOCKFILE_RE no longer "
            "matches how they are written.",
            file=sys.stderr,
        )
        return 1

    failures = [message for message in (check(path) for path in paths) if message]
    for message in failures:
        print(f"repro.nim lockfile: {message}", file=sys.stderr)
    if failures:
        print(
            "\nRefusing the commit. See scripts/hooks/check-repro-lockfiles.py "
            "for why.",
            file=sys.stderr,
        )
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
