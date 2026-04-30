#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Benchmark script: produce a disk usage report of the working tree.
# Tests metadata/stat throughput — du walks every directory and stats every file.
# Prints total size and top directories for comparison across providers.

set -euo pipefail

TOTAL=$(du -sh . 2>/dev/null | cut -f1)
DIR_COUNT=$(find . -type d -not -path './.git/*' -not -path './.git' | wc -l)
FILE_COUNT=$(find . -type f -not -path './.git/*' -not -name '.git' | wc -l)

echo "Total: $TOTAL  ($FILE_COUNT files, $DIR_COUNT dirs)"
echo "---"
du -h --max-depth=1 . 2>/dev/null | sort -rh | head -10
