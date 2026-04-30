#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Benchmark script: compute a combined SHA-256 over every tracked file.
# Tests read throughput across the entire working tree.
# Prints the combined hash for integrity comparison across providers.

set -euo pipefail

# Use git ls-files for a deterministic file list (only tracked files).
# Fall back to find if not in a git repo.
if git rev-parse --git-dir > /dev/null 2>&1; then
    FILE_LIST=$(git ls-files | sort)
else
    FILE_LIST=$(find . -type f -not -path './.git/*' -not -name '.git' | sed 's|^\./||' | sort)
fi

COUNT=0
COMBINED_HASH=$(echo "$FILE_LIST" | while IFS= read -r f; do
    [ -f "$f" ] && sha256sum "$f"
done | sha256sum | cut -d' ' -f1)

COUNT=$(echo "$FILE_LIST" | wc -l)
echo "Hashed $COUNT files -> $COMBINED_HASH"
