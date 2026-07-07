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

import os
import sys


def main(argv: list[str]) -> int:
    limit = int(os.environ.get("LIMIT", "") or "1048576")
    rc = 0
    for path in argv:
        if not os.path.isfile(path):
            continue
        size = os.path.getsize(path)
        if size > limit:
            print(f"File too large: {path} ({size} bytes)")
            rc = 1
    return rc


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
