#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# prek hook: every citation of a TPWI ledger PART must resolve.
#
# # Why this exists, and why it is a hook rather than a test
#
# M14 residual 10 split `platform/specs/Third-Party-Web-Integration.milestones.org`
# into an index plus six parts. Platform's own
# `tpwi_m28_ledger_parts.rs` gates the citations under `platform/crates/`, driven
# from the sources it walks. It cannot gate the PARENT's citations: that walk is
# 5 329 files / 155 MB against platform's 349 files / 12.1 MB -- thirteen times
# the cost -- and the list-driven alternative is the transcribed-list
# anti-pattern the same unit's method forbids.
#
# A hook over the files prek SELECTS has neither cost: the walk is the changed
# set, which is usually one file and never the tree. The trade is that it gates
# a citation when its file is touched rather than continuously, which is the
# right shape for a reference that only breaks when someone edits it or the
# ledger moves -- and the ledger moving touches the parts, which this hook also
# selects.
#
# # What counts as a citation, and what is deliberately not one
#
# The needle is a PART filename. The spec (`Third-Party-Web-Integration.md`) is
# a different document that the split did not touch, and the ~40 parent
# references to it are not citations of the ledger; matching on `.milestones.`
# excludes them BY SHAPE rather than by a filter list a later edit can slip
# past.
#
# The INDEX is accepted as a citation target: it is the pre-split filename,
# deliberately retained so that a reference to "the ledger" as a document keeps
# resolving, and `js-libs/embed-protocol/src/generated/redteam-catalog.ts` names
# it on purpose (it is generated from platform, and its three artifacts are
# asserted byte-identical across two repos and two languages, so re-pointing it
# would be churn on a file nobody edits by hand).
#
# A citation may carry two optional refinements, and each is checked when
# present:
#   `<part>` §M<id> "<phrase>"
# -- the milestone must be a heading in that part, and the phrase must occur
# inside THAT MILESTONE'S OWN EXTENT rather than anywhere in the part, because a
# phrase found in a neighbouring milestone is a citation that resolves to the
# wrong place while looking correct.

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SPECS = ROOT / "platform" / "specs"
STEM = "Third-Party-Web-Integration"

# A PART or the INDEX, and nothing else. `.milestones.` is what excludes the
# spec document; the alternation's second arm is the index's bare form.
CITATION = re.compile(
    rf"{re.escape(STEM)}\.(?:part\d+-[A-Za-z0-9-]+\.)?milestones\.org"
)
# The refinements, searched in the tail of the citing line.
SECTION = re.compile(r"§(M\d+[a-z]?)")
PHRASE = re.compile(r"[\"“]([^\"”]{6,120})[\"”]")
HEADING = re.compile(r"^\*\* (M\d+[a-z]?):", re.M)


def milestone_extents(text: str) -> dict[str, str]:
    """Each `** M<id>:` heading mapped to its own body, cut at the next one.

    The extent and not the whole file, so a phrase belonging to a neighbouring
    milestone cannot satisfy a citation.
    """
    marks = [(m.group(1), m.start()) for m in HEADING.finditer(text)]
    out: dict[str, str] = {}
    for index, (mid, start) in enumerate(marks):
        end = marks[index + 1][1] if index + 1 < len(marks) else len(text)
        out[mid] = text[start:end]
    return out


def index_milestones(text: str) -> set[str]:
    """Milestone ids the index's own table lists, for an index-targeted citation."""
    return set(re.findall(r"\[\[file:[^\]]*\]\[(M\d+[a-z]?)[^\]]*\]\]", text)) | set(
        re.findall(r"\|\s*(M\d+[a-z]?)\s*\|", text)
    )


def check_file(path: Path) -> list[str]:
    problems: list[str] = []
    try:
        lines = path.read_text(encoding="utf-8", errors="replace").split("\n")
    except OSError as exc:
        return [f"{path}: unreadable ({exc})"]

    for number, line in enumerate(lines, 1):
        for hit in CITATION.finditer(line):
            name = hit.group(0)
            target = SPECS / name
            if not target.is_file():
                problems.append(
                    f"{path}:{number}: cites `{name}`, which does not exist under "
                    f"platform/specs/. The ledger is an index plus six parts; name the "
                    f"part that carries the milestone."
                )
                continue
            text = target.read_text(encoding="utf-8", errors="replace")
            tail = line[hit.end() :]
            section = SECTION.search(tail)
            if not section:
                continue
            mid = section.group(1)
            is_index = ".part" not in name
            extents = milestone_extents(text)
            if is_index:
                if mid not in index_milestones(text):
                    problems.append(
                        f"{path}:{number}: cites the index §{mid}, but the index's "
                        f"milestone table does not list {mid}."
                    )
                    continue
                body = None  # the index carries no milestone bodies, by design
            else:
                if mid not in extents:
                    problems.append(
                        f"{path}:{number}: cites `{name}` §{mid}, but that part carries "
                        f"no {mid} heading (it has: {', '.join(sorted(extents)) or 'none'})."
                    )
                    continue
                body = extents[mid]
            phrase = PHRASE.search(tail)
            if phrase and body is not None:
                needle = phrase.group(1)
                if needle not in body:
                    where = [k for k, v in extents.items() if needle in v]
                    problems.append(
                        f"{path}:{number}: cites `{name}` §{mid} \"{needle}\", but that "
                        f"phrase is not inside {mid}'s own extent"
                        + (f" (it is in {', '.join(where)})." if where else ".")
                    )
    return problems


def main(argv: list[str]) -> int:
    if not SPECS.is_dir():
        # A standalone clone without the platform submodule has nothing to
        # resolve against. Visible skip rather than a false pass, matching the
        # `ah_parent` guard the platform-side hooks use in the other direction.
        print(
            "skip: platform/specs not found, so ledger citations cannot be resolved",
            file=sys.stderr,
        )
        return 0
    problems: list[str] = []
    for name in argv:
        path = Path(name)
        if path.is_file():
            problems.extend(check_file(path))
    for problem in problems:
        print(problem, file=sys.stderr)
    if problems:
        print(
            f"\n{len(problems)} unresolvable TPWI ledger citation(s). "
            f"A citation names a PART and optionally §M<id> and a quoted phrase; "
            f"the phrase must be inside that milestone's own extent.",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
