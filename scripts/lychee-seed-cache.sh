#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Seed the lychee cache with known-good URLs from .lychee-known-good-urls
# These are manually verified URLs that may fail automated checks (bot detection, etc.)

set -euo pipefail

KNOWN_GOOD_FILE=".lychee-known-good-urls"
CACHE_FILE=".lycheecache"

if [[ ! -f "$KNOWN_GOOD_FILE" ]]; then
  echo "Error: $KNOWN_GOOD_FILE not found"
  exit 1
fi

timestamp=$(date +%s)
added=0

while IFS= read -r url || [[ -n "$url" ]]; do
  # Skip comments and empty lines
  [[ "$url" =~ ^#.*$ || -z "$url" ]] && continue
  # Add to cache if not already present
  if ! grep -qF "$url" "$CACHE_FILE" 2>/dev/null; then
    echo "$url,200,$timestamp" >>"$CACHE_FILE"
    echo "Added: $url"
    ((added++)) || true
  fi
done <"$KNOWN_GOOD_FILE"

if [[ $added -eq 0 ]]; then
  echo "Cache already up to date with known-good URLs."
else
  echo "Added $added URLs to cache. Run 'just md-links' to populate remaining URLs."
fi
