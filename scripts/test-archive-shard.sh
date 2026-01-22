#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Test the nextest archive workflow locally
# This simulates the CI build-once, test-many pattern:
# 1. Creates a nextest archive from already-built test binaries
# 2. Cleans the target directory to simulate a fresh CI runner
# 3. Runs tests from the archive with workspace remapping

set -euo pipefail

if [[ $# -lt 2 ]]; then
  echo "Usage: $0 <shard> <total> [extra nextest args...]"
  echo "Example: $0 1 2  # Run shard 1 of 2"
  exit 1
fi

SHARD="$1"
TOTAL="$2"
shift 2

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
ARCHIVE_FILE="$ROOT_DIR/tests.tar.zst"

cd "$ROOT_DIR"

echo "==> Creating nextest archive..."
cargo nextest archive --workspace --archive-file "$ARCHIVE_FILE"

echo "==> Cleaning target directory to simulate fresh CI runner..."
# Remove compiled artifacts but keep the archive
rm -rf target/debug target/release

echo "==> Running tests from archive (shard $SHARD/$TOTAL)..."
# --extract-to . extracts the archive to the current directory, creating target/debug/
# --extract-overwrite allows extracting even if target/ already exists
# This ensures test binaries are found at their expected paths (e.g., target/debug/ah)
cargo nextest run \
  --archive-file "$ARCHIVE_FILE" \
  --workspace-remap "$ROOT_DIR" \
  --extract-to . \
  --extract-overwrite \
  --partition "hash:$SHARD/$TOTAL" \
  "$@"

echo "==> Cleaning up archive..."
rm -f "$ARCHIVE_FILE"

echo "==> Done!"
