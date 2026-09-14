#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Benchmark script: add a license header to every text file missing one,
# creating a snapshot after each edit.
#
# This exercises:
#   - File listing (git ls-files or find)
#   - File reading (grep for existing header, head, cat)
#   - File writing (prepend header via tmp + mv)
#   - Snapshot creation (ah agent fs snapshot per file, when available)
#
# For CoW providers (ZFS, btrfs, AgentHarborFS), each write triggers a
# copy-on-write at the block/page level. The optional snapshots measure
# provider overhead for checkpoint creation.

set -euo pipefail

LICENSE_HEADER="// Copyright 2025 Example Corp. All rights reserved."
EDITED=0
SKIPPED=0
SNAPSHOT_OK=0
SNAPSHOT_FAIL=0

# Use git ls-files for tracked files; fall back to find.
if git rev-parse --git-dir >/dev/null 2>&1; then
  FILES=$(git ls-files | sort)
else
  FILES=$(find . -type f -not -path './.git/*' -not -name '.git' | sed 's|^\./||' | sort)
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
  {
    echo "$LICENSE_HEADER"
    echo ""
    cat "$f"
  } >"$TEMP"
  mv "$TEMP" "$f"
  EDITED=$((EDITED + 1))

  # Create a snapshot after each edit, but only inside a sandbox (where the
  # context file tells ah which provider to use). Without it, ah would
  # auto-detect the host filesystem and create unintended snapshots.
  if [ -f /tmp/.ah-sandbox-context ] && command -v ah >/dev/null 2>&1 && [ "$SNAPSHOT_FAIL" -eq 0 ]; then
    if ah agent fs snapshot >/dev/null 2>&1; then
      SNAPSHOT_OK=$((SNAPSHOT_OK + 1))
    else
      SNAPSHOT_FAIL=1
    fi
  fi
done

echo "Edited: $EDITED, Skipped: $SKIPPED, Snapshots: ${SNAPSHOT_OK}ok/${SNAPSHOT_FAIL}fail"
