#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Clean lychee cache of failed entries
# Network errors get cached with empty status codes, which need to be removed

set -euo pipefail

CACHE_FILE=".lycheecache"

if [[ ! -f "$CACHE_FILE" ]]; then
  echo "No cache file found"
  exit 0
fi

before=$(wc -l <"$CACHE_FILE")
grep ",200," "$CACHE_FILE" >"${CACHE_FILE}.tmp" && mv "${CACHE_FILE}.tmp" "$CACHE_FILE"
after=$(wc -l <"$CACHE_FILE")
removed=$((before - after))

echo "Cleaned cache: $before -> $after entries (removed $removed failed entries)"
