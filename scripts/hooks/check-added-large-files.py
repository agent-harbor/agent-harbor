#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# prek hook: refuse to commit files larger than $LIMIT bytes (default 1 MiB).
#
# Written in Python instead of a bash one-liner because prek on Windows
# funnels the hook entry through an outer `bash -c "cmd file1 file2 ..."`
# invocation, and file paths that contain shell-syntax characters (notably
# `(` in SolidJS route groups like `webui/app/src/routes/(app)/...`) make
# that outer bash refuse to parse the command line before the hook ever
# runs. Python takes argv straight from CreateProcess, so no re-parsing
# happens on any platform.

import hashlib
import os
import sys
from pathlib import Path


REPOSITORY_ROOT = Path(__file__).resolve().parents[2]
# Upstream deliberately vendors this release so development setup needs no
# Corepack download. Approve its reviewed bytes, not a directory, extension or
# unbounded filename exception. A Yarn upgrade must update this record too.
# https://github.com/agent-harbor/agent-harbor/commit/3fe65780ae78bf29760558827ae93c204737693b
REVIEWED_LARGE_FILES = {
    ".yarn/releases/yarn-4.13.0.cjs": (
        3004059,
        "730e0619753d39754c9e7613c7e57f084ea18b3244f5ba9a5a60bd3da048450b",
    ),
}


def is_reviewed_large_file(path: str, size: int) -> bool:
    """Accept only an exact repository-relative path, size and content digest."""
    candidate = Path(path).resolve()
    try:
        relative = candidate.relative_to(REPOSITORY_ROOT).as_posix()
    except ValueError:
        return False
    reviewed = REVIEWED_LARGE_FILES.get(relative)
    if reviewed is None or reviewed[0] != size:
        return False
    digest = hashlib.sha256()
    with candidate.open("rb") as source:
        for chunk in iter(lambda: source.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest() == reviewed[1]


def main(argv: list[str]) -> int:
    limit = int(os.environ.get("LIMIT", "") or "1048576")
    rc = 0
    for path in argv:
        if not os.path.isfile(path):
            continue
        size = os.path.getsize(path)
        if size > limit and not is_reviewed_large_file(path, size):
            print(f"File too large: {path} ({size} bytes)")
            rc = 1
    return rc


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
