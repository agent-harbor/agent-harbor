#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Benchmark script: add a license header to every file missing one,
# creating a snapshot after each edit.
#
# This exercises:
#   - File listing (git ls-files)
#   - File reading (grep for existing header)
#   - File writing (prepend header)
#   - Snapshot creation (ah agent fs snapshot per file)
#
# The snapshot count at the end shows how many files were modified.

set -euo pipefail

LICENSE_HEADER="// Copyright 2025 Example Corp. All rights reserved."
EDITED=0
SKIPPED=0
SNAPSHOT_OK=0
SNAPSHOT_FAIL=0

# Use git ls-files for tracked files; fall back to find.
if git rev-parse --git-dir > /dev/null 2>&1; then
    FILES=$(git ls-files)
else
    FILES=$(find . -type f -not -path './.git/*')
fi

for f in $FILES; do
    # Skip directories and binary files.
    [ -f "$f" ] || continue
    file "$f" 2>/dev/null | grep -q "text" || continue

    # Check if the file already has a license-like header.
    if head -3 "$f" | grep -qi "copyright\|license\|SPDX"; then
        SKIPPED=$((SKIPPED + 1))
        continue
    fi

    # Prepend the license header.
    TEMP=$(mktemp)
    { echo "$LICENSE_HEADER"; echo ""; cat "$f"; } > "$TEMP"
    mv "$TEMP" "$f"
    EDITED=$((EDITED + 1))

    # Create a snapshot after each edit.
    if command -v ah > /dev/null 2>&1; then
        if ah agent fs snapshot --name "license-$(basename "$f")" > /dev/null 2>&1; then
            SNAPSHOT_OK=$((SNAPSHOT_OK + 1))
        else
            SNAPSHOT_FAIL=$((SNAPSHOT_FAIL + 1))
        fi
    fi

    # Stop after 50 files to keep the benchmark manageable.
    if [ "$EDITED" -ge 50 ]; then
        break
    fi
done

echo "Edited: $EDITED files, Skipped: $SKIPPED files"
echo "Snapshots: $SNAPSHOT_OK ok, $SNAPSHOT_FAIL failed"
