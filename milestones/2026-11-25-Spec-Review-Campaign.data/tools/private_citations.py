#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Find citations of a PRIVATE repository's paths or commits in text that is going into a public file.

Public documentation must never cite private specifications or records (the repository-visibility rule, main manager
2026-12-21). The campaign's question files are public, so what a manager writes into one must not say
``reprobuild-pm 696866b7d spec/Design-Principles.md`` or ``agent-harbor-pm issues/2026-11-29-...``. This module finds
those citations:

* a private repository name (any ``*-pm`` repository, and ``platform`` or ``infra``) followed by a commit id or by a path
  (a word and a slash, or a known folder: issues, specs, spec, milestones);
* ``<repository>@<commit>`` or ``<repository>:<path>`` forms of the same.

A bare mention of a repository ("the reprobuild-pm repository") is allowed; only a path or a commit id is refused.

    private_citations.py check FILE...      # exit 4 when any file cites one, 0 when none does
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

_REPO = r"(?:[a-z0-9]+(?:-[a-z0-9]+)*-pm|platform|infra)"
_COMMIT = r"[0-9a-f]{7,40}"
_PATH = r"(?:(?:issues|specs?|milestones|docs|contracts|infrastructure)/[^\s;,)\]]+|[\w.-]+/[\w./-]+)"
CITATION = re.compile(rf"\b{_REPO}\b(?:\s*[@:/]\s*|\s+)(?:{_COMMIT}\b|{_PATH})", re.I)


def find(text: str) -> list[str]:
    """The private-repository citations in `text`, each as written."""
    return [m.group(0).strip() for m in CITATION.finditer(text)]


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    if len(args) < 2 or args[0] != "check":
        print(__doc__.strip().splitlines()[-1], file=sys.stderr)
        return 2
    bad = False
    for name in args[1:]:
        found = find(Path(name).read_text(encoding="utf-8", errors="replace"))
        if found:
            bad = True
            print(f"PRIVATE CITATION {name}: {'; '.join(found[:3])}")
    return 4 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
