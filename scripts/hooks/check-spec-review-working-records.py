#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# prek hook: refuse a new or changed file under the two directories where the spec-review campaign's working
# records used to be.
#
# The campaign's working records (finding ledgers and question inbox) live in the project's private records;
# this hook keeps them from being re-added here by accident, for example by a tool pointed at the wrong
# directory or a file restored from history.
#
# Deleting a file is not refused (a commit that removes one passes: prek passes only added and changed paths),
# and neither is anything else under the campaign's data directory. If a record must live here again, change
# this hook and the pattern in `.pre-commit-config.yaml` in the same reviewed commit.

from __future__ import annotations

import re
import sys

# Keep in step with the `files:` pattern of the `spec-review-working-records` hook in `.pre-commit-config.yaml`
# (scripts/test_check_spec_review_working_records.py fails when they drift apart).
FORBIDDEN = re.compile(r"^milestones/2026-11-25-Spec-Review-Campaign\.data/(?:ledgers/finding-states|questions/inbox)/")


def violations(paths: list[str]) -> list[str]:
    """The given repository-relative paths that lie under a forbidden directory, in order."""
    return [path for path in paths if FORBIDDEN.search(path)]


def main(argv: list[str] | None = None) -> int:
    bad = violations(list(sys.argv[1:] if argv is None else argv))
    if not bad:
        return 0
    print(
        "spec-review working records are private: do not add or change files here. They live in the project's "
        "private records, and the campaign's tools write them there.",
        file=sys.stderr,
    )
    for path in bad:
        print(f"  {path}", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
