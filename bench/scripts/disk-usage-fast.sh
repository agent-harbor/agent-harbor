#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Benchmark script: fast disk usage scan using dust, dua, or du.
# Prefers modern Rust-based alternatives (parallel I/O, faster stat) over
# coreutils du. Tests metadata/stat throughput at maximum speed.

set -euo pipefail

if command -v dust &>/dev/null; then
  TOOL="dust"
  dust -n 10 -d 1 .
elif command -v dua &>/dev/null; then
  TOOL="dua"
  dua aggregate .
else
  TOOL="du"
  du -h --max-depth=1 . 2>/dev/null | sort -rh | head -10
fi

FILE_COUNT=$(find . -type f -not -path './.git/*' -not -name '.git' | wc -l)
echo "($TOOL: $FILE_COUNT files)"
