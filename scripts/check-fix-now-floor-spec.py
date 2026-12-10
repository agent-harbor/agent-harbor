#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Docs check for the fix-now scope-and-budget amendment (proposed 2026-12-10).

``specs/Agentic-Issue-Tracking.md`` first made fix-now's switch and its loop
bound ordinary configuration keys, so a cloned repository's
``.agents/config.toml`` or the calling agent's environment could turn
spend-bearing launches on and raise the bound, and the bound limited depth
only. The amendment makes the ``[issues.fix-now]`` table user-scope only and
adds a total budget per root session. This check holds both documents that
carry the decision -- the specification and its milestone file -- to it:

* **required** statements must be present (the user-scope-only rule, the
  ignored layers, the daemon as the one that decides, the budget keys with
  their defaults, the milestone entries that test them);
* **forbidden** statements must be absent: the 2026-11-14 wording the finding
  was about (an unconditional ordinary merge, fix-now rows marked plain
  ``User scope``, the enabling ``--fix-now`` flag, and the milestone entry that
  asserted a repository value and ``AH_ISSUES_FIX_NOW`` override the user's).

A grep that silently reads nothing passes every "forbidden" check, so the
verdict rests on a **control**: phrases both the 2026-11-14 and the amended
text carry must be found first. A control miss is an error about this script
or its input (exit 2), never a clean result.

Usage::

    scripts/check-fix-now-floor-spec.py            # the working tree
    scripts/check-fix-now-floor-spec.py --rev REV  # the files as of REV

Exit codes: 0 every check passed; 1 a required statement is missing or a
forbidden one is present; 2 the control failed (a file could not be read, or
lacks the phrases every version of it carries).
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

SPEC = "specs/Agentic-Issue-Tracking.md"
MILESTONES = "milestones/2026-10-07-agentic-issue-tracking.milestones.org"


@dataclass(frozen=True)
class Check:
    """One statement the documents must (or must not) contain."""

    path: str
    pattern: str
    description: str

    def found(self, text: str) -> bool:
        # MULTILINE for the anchors, DOTALL off: a statement must not be
        # "found" by a match that runs from one paragraph into another.
        return re.search(self.pattern, text, re.MULTILINE) is not None


# Present in the 2026-11-14 text and in the amended text alike. If one of
# these is missing, the input is not the document this check is about.
CONTROLS = [
    Check(SPEC, r"^## Fix-now$", "the spec's Fix-now section"),
    Check(SPEC, r"^## The Loop Bound$", "the spec's loop-bound section"),
    Check(SPEC, r"^### Keys and their layers$", "the spec's keys table section"),
    Check(MILESTONES, r"^\*\* M7: Fix-now", "the milestone file's M7"),
    Check(MILESTONES, r"^\*\* M3: ", "the milestone file's M3"),
]

FIX_NOW_KEYS = ["enabled", "agent", "max-depth", "max-launches", "max-spend-usd"]

REQUIRED = [
    *[
        Check(
            SPEC,
            rf"^\| `issues\.fix-now\.{re.escape(key)}`\s*\|[^|\n]*\|\s*\*\*User scope only\*\*\s+\(8\)\s*\|",
            f"the keys table marks issues.fix-now.{key} user-scope only",
        )
        for key in FIX_NOW_KEYS
    ],
    Check(
        SPEC,
        r"^\| Repo-user, DB repo, repo, DB workspace, the workspace file at any revision, DB team, DB org\s*\|\s*\*\*Ignored, with a report line\.\*\*",
        "repository and task layers are ignored with a report line",
    ),
    Check(
        SPEC,
        r"^\| The environment, `--config`, the command line\s*\|\s*\*\*Ignored, with a report line\.\*\*",
        "the environment, --config and the command line are ignored with a report line",
    ),
    Check(
        SPEC,
        r"\*\*The daemon decides, not the filing command\.\*\*",
        "the daemon, not the in-session command, decides",
    ),
    Check(
        SPEC,
        r"^\| `issues\.fix-now\.max-launches`\s*\|\s*`Option<usize>`\s*\|\s*`8`\s*\|",
        "the launch budget's default (8) is stated",
    ),
    Check(
        SPEC,
        r"^\| `issues\.fix-now\.max-spend-usd`\s*\|\s*`Option<f64>`\s*\|\s*unset\s*\|",
        "the spend cap's default (unset) is stated",
    ),
    Check(
        SPEC,
        r"A fork and a fix session inherit the\s+root",
        "forks and fix sessions draw from their root's budget",
    ),
    Check(
        MILESTONES,
        r"test_name: test_fix_now_is_read_from_the_user_file_only_and_every_other_layer_is_ignored_with_a_report_line$",
        "M3 tests that only the user file is read",
    ),
    Check(
        MILESTONES,
        r"test_name: test_the_fix_now_budget_is_shared_by_the_whole_tree_below_one_root_session$",
        "M7 tests the per-root budget",
    ),
    Check(
        MILESTONES,
        r"test_name: test_fix_now_enabled_by_a_repository_or_by_the_agents_environment_launches_nothing$",
        "M7 tests that a repository or the agent's environment launches nothing",
    ),
]

FORBIDDEN = [
    Check(
        SPEC,
        r"so a higher layer\s+still wins\.",
        "the keys section's unconditional ordinary merge (no fix-now exception)",
    ),
    Check(
        SPEC,
        # Whitespace-tolerant: a table cell may be padded anywhere, and a
        # pattern that needs exactly one space passes a reverted row padded
        # differently (measured: the first version of this check did).
        r"^\| `issues\.(?:fix-now|max-fix-depth)[^|\n]*\|[^|\n]*\|\s*\*\*User scope\*\*\s+\(8\)",
        "a fix-now key marked plain User scope, which the ordinary merge outranks",
    ),
    Check(SPEC, r"\[--fix-now \| --no-fix-now\]", "the enabling --fix-now flag in the synopsis"),
    Check(
        SPEC,
        r"`AH_ISSUES_FIX_NOW`, `AH_ISSUES_DEFAULT_TRACKER`",
        "AH_ISSUES_FIX_NOW offered as an ENV spelling",
    ),
    Check(
        MILESTONES,
        r"test_fix_now_resolves_from_the_user_layer_and_a_repo_layer_still_wins",
        "the M3 entry asserting that a repository value overrides the user's",
    ),
    Check(
        MILESTONES,
        r"AH_ISSUES_FIX_NOW overrides both",
        "the M3 entry asserting that the environment overrides the user's value",
    ),
    Check(
        MILESTONES,
        r"with --fix-now against a configured false it is true",
        "the M3 entry asserting that --fix-now enables fix-now",
    ),
]


def read(path: str, rev: str | None, root: Path) -> str | None:
    """The file's text in the working tree, or at ``rev``; ``None`` if absent."""
    if rev is None:
        file = root / path
        return file.read_text(encoding="utf-8") if file.is_file() else None
    shown = subprocess.run(
        ["git", "-C", str(root), "show", f"{rev}:{path}"],
        capture_output=True,
        text=True,
        check=False,
    )
    return shown.stdout if shown.returncode == 0 else None


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--rev", help="check the files as of this git revision")
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="repository root (default: this script's repository)",
    )
    args = parser.parse_args(argv)

    texts: dict[str, str] = {}
    for path in (SPEC, MILESTONES):
        text = read(path, args.rev, args.root)
        if text is None:
            print(f"control: cannot read {path} at {args.rev or 'the working tree'}", file=sys.stderr)
            return 2
        texts[path] = text

    control_misses = [c for c in CONTROLS if not c.found(texts[c.path])]
    for c in control_misses:
        print(f"control: {c.path} lacks {c.description}", file=sys.stderr)
    if control_misses:
        return 2

    failures = [f"missing in {c.path}: {c.description}" for c in REQUIRED if not c.found(texts[c.path])]
    failures += [f"present in {c.path}: {c.description}" for c in FORBIDDEN if c.found(texts[c.path])]
    for failure in failures:
        print(failure, file=sys.stderr)
    checked = len(REQUIRED) + len(FORBIDDEN)
    where = args.rev or "the working tree"
    if failures:
        print(f"fix-now floor docs check: {len(failures)} of {checked} checks failed at {where}", file=sys.stderr)
        return 1
    print(f"fix-now floor docs check: {checked} checks passed at {where} ({len(CONTROLS)} controls found)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
