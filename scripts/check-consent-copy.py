#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The parent half of TPWI M27's consent-copy gate.

Four of the seven user-visible surface classes the spec enumerates live in THIS
repository and not in ``platform/``: product docs, SDK examples, quick-starts and
in-product micro-copy. A platform test cannot read them -- standalone ``platform``
CI has no parent -- and a test that skips when a tree is absent is a false green,
which is the blind spot ``just check-cross-tree-generated-artifacts`` was invented
for. So the rule has one home and the walk has two, and this is the second.

**The rule is NOT restated here.** Both the prohibited phrases and the list of
parent-resident surfaces are read out of
``platform/crates/ah-platform-api/src/third_party/consent_copy.rs`` -- the same
file the Rust gate enforces -- so the two walks cannot disagree about what they
are looking for. A second transcription of the phrase list is exactly how the
surfaces started disagreeing in the first place.

Both extractions are calibrated before any verdict rests on them: each must find
at least a stated floor of entries, and a floor miss is an error about this
script rather than a clean bill about the tree. Five of six text scanners in one
milestone of this campaign were wrong on first use, every one in the permissive
direction.

Exit codes: 0 clean, 1 violations found, 2 the rule could not be read (platform
absent, or the extraction found less than its floor).
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

RULE_SOURCE = Path("platform/crates/ah-platform-api/src/third_party/consent_copy.rs")

# The floors are transcribed independently of the Rust file, so an extraction
# that silently matches nothing is an error here rather than a pass.
MIN_PHRASES = 4
MIN_PARENT_SURFACES = 4

# A floor is a single literal, and this unit's prediction exercise found that
# lowering it to 0 makes the whole self-test pass VACUOUSLY: the positive
# controls are a loop over the extracted phrases, and a loop over nothing passes.
# So the extraction must also produce a phrase known independently of it. These
# two are transcribed from the spec (Third-Party-Web-Integration.md lines
# 3539-3543), not from the Rust file, which is the point.
REQUIRED_PHRASES = ("operator-private", "AH cannot exfiltrate")


def read_rule(root: Path) -> tuple[list[str], list[tuple[str, str, str]]]:
    """Return (prohibited phrases, [(id, kind, path)]) from the platform module."""
    source = root / RULE_SOURCE
    if not source.is_file():
        print(
            f"ERROR: {source} is absent, so the consent-copy rule cannot be read.\n"
            "       This gate exists to read it; skipping would be a false green.\n"
            "       run: git submodule update --init platform",
            file=sys.stderr,
        )
        raise SystemExit(2)
    text = source.read_text(encoding="utf-8")

    # The phrases come out of `ProhibitedClaim::phrase`'s match arms.
    body = text.split("pub const fn phrase(self) -> &'static str {", 1)
    if len(body) != 2:
        print("ERROR: ProhibitedClaim::phrase is not where this script expects it", file=sys.stderr)
        raise SystemExit(2)
    arms = body[1].split("}", 1)[0]
    phrases = re.findall(r'=>\s*"([^"]+)"', arms)

    # The parent-resident surfaces come out of COPY_SURFACES.
    registry = text.split("pub static COPY_SURFACES: &[CopySurface] = &[", 1)
    if len(registry) != 2:
        print("ERROR: COPY_SURFACES is not where this script expects it", file=sys.stderr)
        raise SystemExit(2)
    entries = re.findall(
        r'id:\s*"([^"]+)",\s*kind:\s*CopySurfaceKind::(\w+),\s*tree:\s*SurfaceTree::(\w+),\s*'
        r'path:\s*"([^"]*)",',
        registry[1],
    )
    parent = [(sid, kind, path) for sid, kind, tree, path in entries if tree == "Parent"]

    missing = [phrase for phrase in REQUIRED_PHRASES if phrase not in phrases]
    if missing:
        print(
            f"ERROR: the extraction did not produce {missing}, which the spec names "
            "directly. A floor alone cannot catch this: lowering it to 0 makes every "
            "positive control a loop over nothing.",
            file=sys.stderr,
        )
        raise SystemExit(2)
    if len(phrases) < MIN_PHRASES:
        print(
            f"ERROR: extracted {len(phrases)} prohibited phrases, expected at least "
            f"{MIN_PHRASES}. The extraction is broken, which would make every silence "
            "meaningless.",
            file=sys.stderr,
        )
        raise SystemExit(2)
    if len(parent) < MIN_PARENT_SURFACES:
        print(
            f"ERROR: extracted {len(parent)} parent-resident surfaces, expected at least "
            f"{MIN_PARENT_SURFACES}.",
            file=sys.stderr,
        )
        raise SystemExit(2)
    return phrases, parent


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="the parent repository root (default: this script's parent's parent)",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="calibrate the scanner on a known-present positive and a known-absent negative, "
        "then exit; writes and reads nothing in the tree",
    )
    args = parser.parse_args()
    phrases, parent = read_rule(args.root)

    print(f"rule: {len(phrases)} prohibited phrase(s) from {RULE_SOURCE}")
    for phrase in phrases:
        print(f"  - {phrase!r}")

    if args.self_test:
        # POSITIVE: each phrase is found in a text built to contain it, on the
        # right line. NEGATIVE: a text containing none is clean.
        failures = []
        for index, phrase in enumerate(phrases):
            found = scan(f"clean line\nhere: {phrase} and more\n", phrases)
            if found != [(2, phrase)]:
                failures.append(f"positive control {index} failed: {found}")
        clean = scan("Agent Harbor runs the agent where you tell it to.\n", phrases)
        if clean:
            failures.append(f"negative control failed: {clean}")
        if failures:
            print("SELF-TEST FAILED:", *failures, sep="\n  ", file=sys.stderr)
            return 2
        print(f"self-test: {len(phrases)} positive control(s) and 1 negative control OK")
        return 0

    violations = []
    read = 0
    for sid, kind, rel in parent:
        path = args.root / rel
        if not path.is_file():
            print(
                f"ERROR: declared surface `{sid}` ({kind}) is absent at {path}.\n"
                "       A declared surface that cannot be read is an unscanned surface, not a "
                "clean one.",
                file=sys.stderr,
            )
            return 2
        text = path.read_text(encoding="utf-8")
        read += len(text)
        for line, phrase in scan(text, phrases):
            violations.append(f"{rel}:{line}: `{phrase}` ({kind} surface `{sid}`)")
        print(f"  scanned [{kind}] {rel} ({len(text)} bytes)")

    if read == 0:
        print("ERROR: the walk read 0 bytes", file=sys.stderr)
        return 2
    if violations:
        print(
            f"consent-copy gate: {len(violations)} violation(s) in the parent tree",
            file=sys.stderr,
        )
        for violation in violations:
            print(f"  {violation}", file=sys.stderr)
        return 1
    print(f"consent-copy gate: {len(parent)} parent surface(s) clean, {read} bytes read")
    return 0


def scan(text: str, phrases: list[str]) -> list[tuple[int, str]]:
    """Every (1-based line, phrase) occurrence, ASCII-case-insensitively."""
    needles = [(phrase, phrase.lower()) for phrase in phrases]
    found = []
    for number, line in enumerate(text.splitlines(), start=1):
        lowered = line.lower()
        for phrase, needle in needles:
            if needle in lowered:
                found.append((number, phrase))
    return found


if __name__ == "__main__":
    raise SystemExit(main())
