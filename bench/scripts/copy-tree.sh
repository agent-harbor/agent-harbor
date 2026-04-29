#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Benchmark script: copy the entire working tree to a temp location.
# Tests write throughput and CoW behavior — on a CoW overlay, the copy
# materializes all files in the overlay layer.

set -euo pipefail

DEST=$(mktemp -d)
cp -a . "$DEST/copy" 2>/dev/null || cp -r . "$DEST/copy"
FILE_COUNT=$(find "$DEST/copy" -type f -not -path '*/.git/*' | wc -l)
COPY_SIZE=$(du -sh "$DEST/copy" 2>/dev/null | cut -f1)
rm -rf "$DEST"

echo "Copied $FILE_COUNT files ($COPY_SIZE)"
