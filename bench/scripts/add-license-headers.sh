#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Benchmark script: add a license header to every text file missing one.
#
# This exercises:
#   - File listing (git ls-files or find)
#   - File reading (grep for existing header, head, cat)
#   - File writing (prepend header via tmp + mv)
#
# For CoW providers (ZFS, btrfs, AgentFS), each write triggers a
# copy-on-write at the block/page level, so this measures write
# amplification under realistic edit patterns.

set -euo pipefail

LICENSE_HEADER="// Copyright 2025 Example Corp. All rights reserved."
EDITED=0
SKIPPED=0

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
done

echo "Edited: $EDITED, Skipped: $SKIPPED (total: $((EDITED + SKIPPED)) text files)"
