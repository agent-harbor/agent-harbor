#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Add URLs to the lychee known-good URLs list
# Usage: lychee-allow-urls.sh <url1> [url2] [url3] ...

set -euo pipefail

KNOWN_GOOD_FILE=".lychee-known-good-urls"
CACHE_FILE=".lycheecache"

if [[ $# -eq 0 ]]; then
  echo "Usage: $0 <url1> [url2] [url3] ..."
  echo "Add URLs to the known-good list for lychee link checking"
  exit 1
fi

if [[ ! -f "$KNOWN_GOOD_FILE" ]]; then
  echo "Error: $KNOWN_GOOD_FILE not found"
  exit 1
fi

timestamp=$(date +%s)
added=0

for url in "$@"; do
  # Check if URL already exists in known-good file
  if grep -qF "$url" "$KNOWN_GOOD_FILE" 2>/dev/null; then
    echo "Already in list: $url"
    continue
  fi

  # Add to known-good file
  echo "$url" >>"$KNOWN_GOOD_FILE"
  echo "Added to known-good list: $url"

  # Also add to cache immediately
  if ! grep -qF "$url" "$CACHE_FILE" 2>/dev/null; then
    echo "$url,200,$timestamp" >>"$CACHE_FILE"
  fi

  ((added++)) || true
done

if [[ $added -gt 0 ]]; then
  echo ""
  echo "Added $added URL(s). Don't forget to commit .lychee-known-good-urls"
fi
