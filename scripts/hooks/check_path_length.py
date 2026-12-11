#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Refuse tracked paths too long to check out on the Windows runners.

Git for Windows checks files out through the Win32 API, whose MAX_PATH is 260
characters unless both `core.longpaths` and the system's LongPathsEnabled
policy are set, and the self-hosted Windows runners set neither. The runners
check this repository out at `C:\\actions-runner\\_work\\agent-harbor\\agent-harbor\\`
(47 characters), so a tracked path of 213 characters or more fails
`actions/checkout` with "Filename too long" and stops every Windows job.
Release dry run 47466000352 (2026-12-05) failed that way on a 214-character
issue file name.

MAX_PATH_LENGTH leaves room for a runner work directory up to 20 characters
deeper than today's. Reference:
https://learn.microsoft.com/en-us/windows/win32/fileio/maximum-file-path-limitation
"""

from __future__ import annotations

import subprocess
import sys
from collections.abc import Iterable

# 260 (MAX_PATH, including the terminating NUL) - 47 (today's runner
# checkout prefix) - 20 (headroom for a deeper work directory) - 1.
MAX_PATH_LENGTH = 192


def too_long(paths: Iterable[str], limit: int = MAX_PATH_LENGTH) -> list[str]:
    """Return the paths longer than `limit` characters, in input order."""
    return [path for path in paths if len(path) > limit]


def tracked_paths() -> list[str]:
    """The paths in the index: what the commit being made will contain."""
    out = subprocess.run(
        ["git", "ls-files", "-z"], check=True, capture_output=True
    ).stdout
    return [p for p in out.decode("utf-8", "surrogateescape").split("\0") if p]


def main() -> int:
    offenders = too_long(tracked_paths())
    for path in offenders:
        print(
            f"{path}: {len(path)} characters; tracked paths must be at most "
            f"{MAX_PATH_LENGTH} so Windows runners can check them out "
            "(shorten the file name)",
            file=sys.stderr,
        )
    return 1 if offenders else 0


if __name__ == "__main__":
    sys.exit(main())
