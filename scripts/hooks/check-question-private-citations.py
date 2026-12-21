#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# prek hook: a new or changed spec-review question file must not cite a private repository's path or commit id in
# the lines the change ADDS.
#
# The campaign's question files are public. A question's reasoning often rests on a private specification or record,
# and naming one by path or commit id in a public file cites private documents. The campaign's tools keep such
# reasoning in the project's private records; this hook is the check at commit and push time for anything written by
# hand or by another tool. Only ADDED lines are examined: the published files already carry older citations, and a
# change that does not add one must not be blocked by them.
#
# The rule itself (what counts as a private citation) lives in the campaign's `private_citations.py` and is reused
# here, so there is one definition. `PRE_COMMIT_FROM_REF` and `PRE_COMMIT_TO_REF` (set for a pushed range) select the
# diff to read; without them the staged change is read.

from __future__ import annotations

import importlib.util
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CITATIONS = ROOT / "milestones" / "2026-11-25-Spec-Review-Campaign.data" / "tools" / "private_citations.py"


def _load_rule():
    spec = importlib.util.spec_from_file_location("private_citations", CITATIONS)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load the citation rule from {CITATIONS}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def added_lines(path: str, repo: Path, from_ref: str | None = None, to_ref: str | None = None) -> list[str]:
    """The lines the change adds to `path`: a pushed range when both refs are given, else the staged change."""
    cmd = ["git", "-C", str(repo), "diff", "-U0", "--no-color"]
    cmd += [from_ref, to_ref] if from_ref and to_ref else ["--cached"]
    cmd += ["--", path]
    done = subprocess.run(cmd, capture_output=True, text=True, check=True)
    return [ln[1:] for ln in done.stdout.splitlines() if ln.startswith("+") and not ln.startswith("+++")]


def violations(paths: list[str], repo: Path = ROOT, from_ref: str | None = None, to_ref: str | None = None) -> list[str]:
    """`path: citation` for every private citation in the lines the change adds to the given files."""
    find = _load_rule().find
    found = []
    for path in paths:
        for citation in find("\n".join(added_lines(path, repo, from_ref, to_ref))):
            found.append(f"{path}: {citation}")
    return found


def main(argv: list[str] | None = None) -> int:
    paths = list(sys.argv[1:] if argv is None else argv)
    bad = violations(paths, ROOT, os.environ.get("PRE_COMMIT_FROM_REF"), os.environ.get("PRE_COMMIT_TO_REF"))
    if not bad:
        return 0
    print(
        "a spec-review question file must not cite a private repository's path or commit id (public files cite no "
        "private records): put the reasoning in the project's private records and keep only a pointer here.",
        file=sys.stderr,
    )
    for item in bad:
        print(f"  {item}", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
