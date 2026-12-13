#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Refuse a release artifact that names a machine of Agent Harbor's fleet.

The shipped `ah` embeds string literals, the web UI bundle
(crates/ah-rest-server/src/webui_assets.rs) and the ah-lib tree
(crates/ah-lib-loader), all uncompressed, so a fleet host name in any of them
is readable with `grep -a` in the published binary
(issues/2026-12-13-the-dev-channel-ah-embeds-internal-fleet-host-names-and-milestone-measurement-notes.org).
This check scans the raw bytes of the files and directories it is given for
the names in scripts/release-fleet-names.txt and exits 1, listing each match
with its surrounding text, when it finds any.

A scan that finds nothing proves something only if it could have found
something. So it also requires a positive control: a string that must occur
in what was scanned (`agent-harbor` unless `--control` says otherwise). A
missing, empty, stripped or compressed artifact fails here instead of passing
quietly.

Usage:
  scripts/check-release-fleet-names.py [--control TEXT] [--names FILE] PATH...

Exit status: 0 clean, 1 a fleet name was found or the control is missing,
2 bad usage or an unreadable path.
"""

from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_NAMES = ROOT / "scripts" / "release-fleet-names.txt"
DEFAULT_CONTROL = "agent-harbor"
#: Bytes of surrounding text printed with each match.
CONTEXT = 60
#: Matches printed per file; the count is always printed in full.
SHOWN_PER_FILE = 10


@dataclass(frozen=True)
class Match:
    path: Path
    offset: int
    name: str
    context: str


def load_names(path: Path) -> re.Pattern[bytes]:
    """Compile the fleet-name list into one case-insensitive byte pattern."""
    patterns = []
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            re.compile(line)  # report a bad entry by its own text
            patterns.append(f"(?:{line})")
    if not patterns:
        raise ValueError(f"{path} lists no names")
    return re.compile("|".join(patterns).encode(), re.IGNORECASE)


def files_under(paths: list[Path]) -> list[Path]:
    """The regular files named, and those under the directories named, in a stable order."""
    found: list[Path] = []
    for path in paths:
        if path.is_dir():
            found.extend(sorted(p for p in path.rglob("*") if p.is_file()))
        elif path.is_file():
            found.append(path)
        else:
            raise FileNotFoundError(f"{path}: no such file or directory")
    return found


def printable(data: bytes) -> str:
    return "".join(chr(b) if 32 <= b < 127 else "." for b in data)


def scan(files: list[Path], names: re.Pattern[bytes], control: bytes) -> tuple[list[Match], int]:
    """The fleet-name matches in ``files``, and how often ``control`` occurs in them."""
    matches: list[Match] = []
    control_count = 0
    for path in files:
        data = path.read_bytes()
        control_count += data.count(control)
        for m in names.finditer(data):
            start, end = max(0, m.start() - CONTEXT), min(len(data), m.end() + CONTEXT)
            matches.append(Match(path, m.start(), m.group().decode(errors="replace"), printable(data[start:end])))
    return matches, control_count


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("paths", nargs="+", type=Path, help="artifacts to scan: files, or directories scanned recursively")
    parser.add_argument("--names", type=Path, default=DEFAULT_NAMES, help="the fleet-name list (default: %(default)s)")
    parser.add_argument("--control", default=DEFAULT_CONTROL, help="a string that must occur in what is scanned (default: %(default)s)")
    args = parser.parse_args(argv)

    try:
        names = load_names(args.names)
        files = files_under(args.paths)
    except (OSError, ValueError, re.error) as err:
        print(f"check-release-fleet-names: {err}", file=sys.stderr)
        return 2
    if not args.control:
        print("check-release-fleet-names: --control must not be empty", file=sys.stderr)
        return 2

    matches, control_count = scan(files, names, args.control.encode())
    scanned = " ".join(str(p) for p in args.paths)
    status = 0
    if control_count == 0:
        print(
            f"FAIL: the control string {args.control!r} occurs nowhere in {scanned} "
            f"({len(files)} file(s)), so a clean result would prove nothing",
            file=sys.stderr,
        )
        status = 1
    if matches:
        print(f"FAIL: {len(matches)} fleet host name(s) in {scanned}:", file=sys.stderr)
        shown: dict[Path, int] = {}
        for m in matches:
            shown[m.path] = shown.get(m.path, 0) + 1
            if shown[m.path] <= SHOWN_PER_FILE:
                print(f"  {m.path} @ {m.offset}: {m.name}  …{m.context}…", file=sys.stderr)
        for path, count in shown.items():
            if count > SHOWN_PER_FILE:
                print(f"  {path}: {count - SHOWN_PER_FILE} more not shown", file=sys.stderr)
        print(
            "Fleet names belong in specs, milestones, issues, comments and tests, "
            "not in string literals, embedded config or bundled web UI code "
            "(scripts/release-fleet-names.txt).",
            file=sys.stderr,
        )
        status = 1
    if status == 0:
        print(f"ok: no fleet host names in {scanned} ({len(files)} file(s); control {args.control!r} seen {control_count} time(s))")
    return status


if __name__ == "__main__":
    sys.exit(main())
