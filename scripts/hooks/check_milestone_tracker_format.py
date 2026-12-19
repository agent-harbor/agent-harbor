#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Keep tracked Markdown status files out of the active milestone directory."""

import os
import subprocess
import sys


def main() -> int:
    rev = os.environ.get("PRE_COMMIT_TO_REF")
    if rev and not rev.strip("0"):
        return 0  # A branch deletion has no tree to check.
    # At commit time the index is authoritative. A push can name another tree.
    command = (
        ["ls-tree", "--full-tree", "-r", "--name-only", "-z", rev]
        if rev
        else ["ls-files", "--cached", "--full-name", "-z"]
    )
    result = subprocess.run(
        ["git", *command, "--", ":(top)milestones/"], stdout=subprocess.PIPE
    )
    if result.returncode:
        return result.returncode

    offenders = [
        path for path in result.stdout.split(b"\0") if path.endswith(b".status.md")
    ]
    for path in offenders:
        print(
            f"{os.fsdecode(path)}: use a .milestones.org or .plan.org tracker "
            "under milestones/ and keep historical Markdown outside milestones/.",
            file=sys.stderr,
        )
    return int(bool(offenders))


if __name__ == "__main__":
    sys.exit(main())
