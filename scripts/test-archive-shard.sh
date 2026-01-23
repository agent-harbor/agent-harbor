#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Run tests from a nextest archive with proper workspace remapping.
# Used by both CI (with pre-downloaded archive) and local testing.
#
# Usage:
#   test-archive-shard.sh <shard> <total> [--archive <path>] [--create] [--clean-target] [nextest args...]
#
# Options:
#   --archive <path>  Path to archive file (default: tests.tar.zst)
#   --create          Create the archive before running tests (for local testing)
#   --clean-target    Remove target/debug and target/release before running (for local testing)
#
# Examples:
#   # CI usage (archive already downloaded):
#   test-archive-shard.sh 1 2 --archive tests.tar.zst
#
#   # Local testing (create archive, clean, run):
#   test-archive-shard.sh 1 2 --create --clean-target

set -euo pipefail

if [[ $# -lt 2 ]]; then
  echo "Usage: $0 <shard> <total> [--archive <path>] [--create] [--clean-target] [nextest args...]"
  exit 1
fi

SHARD="$1"
TOTAL="$2"
shift 2

# Defaults
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
ARCHIVE_FILE="$ROOT_DIR/tests.tar.zst"
CREATE_ARCHIVE=false
CLEAN_TARGET=false
NEXTEST_ARGS=()

# Parse options
while [[ $# -gt 0 ]]; do
  case "$1" in
  --archive)
    ARCHIVE_FILE="$2"
    shift 2
    ;;
  --create)
    CREATE_ARCHIVE=true
    shift
    ;;
  --clean-target)
    CLEAN_TARGET=true
    shift
    ;;
  *)
    NEXTEST_ARGS+=("$1")
    shift
    ;;
  esac
done

cd "$ROOT_DIR"

if [[ "$CREATE_ARCHIVE" == "true" ]]; then
  echo "==> Creating nextest archive..."
  cargo nextest archive --workspace --archive-file "$ARCHIVE_FILE"
fi

if [[ "$CLEAN_TARGET" == "true" ]]; then
  echo "==> Cleaning target directory..."
  rm -rf target/debug target/release
fi

echo "==> Running tests from archive (shard $SHARD/$TOTAL)..."
# --extract-to . extracts the archive to the current directory, creating target/debug/
# --extract-overwrite allows extracting even if target/ already exists
# --workspace-remap maps the build machine's workspace path to current directory
cargo nextest run \
  --archive-file "$ARCHIVE_FILE" \
  --workspace-remap "$ROOT_DIR" \
  --extract-to . \
  --extract-overwrite \
  --partition "hash:$SHARD/$TOTAL" \
  "${NEXTEST_ARGS[@]}"

if [[ "$CREATE_ARCHIVE" == "true" ]]; then
  echo "==> Cleaning up archive..."
  rm -f "$ARCHIVE_FILE"
fi

echo "==> Done!"
