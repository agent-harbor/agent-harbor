#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# prek hook: refuse to commit files that still contain merge-conflict
# markers ("<<<<<<<", "=======", ">>>>>>>").
#
# Written in Python instead of a bash+rg one-liner because prek on Windows
# funnels the hook entry through an outer `bash -c "cmd file1 file2 ..."`
# invocation, and file paths that contain shell-syntax characters (notably
# `(` in SolidJS route groups like `webui/app/src/routes/(app)/...`) make
# that outer bash refuse to parse the command line before the hook ever
# runs. Python takes argv straight from CreateProcess, so no re-parsing
# happens on any platform.

import re
import sys

MARKER_RE = re.compile(rb"^(<<<<<<<|=======|>>>>>>>)")


def check(path: str) -> bool:
    try:
        with open(path, "rb") as f:
            for lineno, line in enumerate(f, start=1):
                if MARKER_RE.match(line):
                    print(f"Merge conflict markers in {path}:{lineno}")
                    return True
    except OSError:
        # Missing/unreadable file — nothing to check, consistent with the
        # old `[ -f "$f" ] || continue` guard.
        return False
    return False


def main(argv: list[str]) -> int:
    found = False
    for path in argv:
        if check(path):
            found = True
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
