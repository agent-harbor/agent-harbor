#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Cleanup ZFS snapshots and clones created by agent-harbor sessions.
#
# These snapshots (prefixed with ah_session_ or ah_snapshot_) and their
# clones (prefixed with ah_clone_ or ah_branch_) can accumulate and prevent
# disk space from being freed even after files are deleted.
#
# Usage:
#   cleanup-zfs-snapshots.sh [--dry-run] [--all] [PATTERN]
#
# Options:
#   --dry-run   Show what would be deleted without actually deleting
#   --all       Delete both ah_session_ and ah_snapshot_ (and their clones)
#   PATTERN     Custom grep pattern (default: ah_session_)
#
# Examples:
#   cleanup-zfs-snapshots.sh                    # Delete all ah_session_ snapshots
#   cleanup-zfs-snapshots.sh --dry-run          # Preview what would be deleted
#   cleanup-zfs-snapshots.sh --all              # Delete all ah_* snapshots/clones
#   cleanup-zfs-snapshots.sh "ah_session_ah_123" # Delete snapshots matching pattern

set -euo pipefail

DRY_RUN=false
PATTERN="ah_session_"

# Parse arguments
while [[ $# -gt 0 ]]; do
  case "$1" in
  --dry-run)
    DRY_RUN=true
    shift
    ;;
  --all)
    PATTERN="ah_"
    shift
    ;;
  -h | --help)
    head -n 22 "$0" | tail -n 20 | sed 's/^# \?//'
    exit 0
    ;;
  *)
    PATTERN="$1"
    shift
    ;;
  esac
done

# Get list of matching snapshots
SNAPSHOTS=$(zfs list -t snapshot -o name,used -H | grep "$PATTERN" || true)

# Get list of clones for matching snapshots.
# Clone names use the pattern: dataset-ah_clone_<id> or dataset-ah_branch_<id>
# We search for both patterns since both are used in the codebase.
if [[ "$PATTERN" == "ah_session_" || "$PATTERN" == "ah_snapshot_" ]]; then
  # Default patterns: search for both ah_clone_ and ah_branch_
  CLONES=$(zfs list -t filesystem -o name,used -H | grep -E "ah_clone_|ah_branch_" || true)
elif [[ "$PATTERN" == "ah_" ]]; then
  # --all flag: search for both ah_clone_ and ah_branch_
  CLONES=$(zfs list -t filesystem -o name,used -H | grep -E "ah_clone_|ah_branch_" || true)
else
  # Custom pattern: derive clone patterns from snapshot pattern
  CLONE_PATTERN1="${PATTERN/ah_session_/ah_clone_}"
  CLONE_PATTERN1="${CLONE_PATTERN1/ah_snapshot_/ah_clone_}"
  CLONE_PATTERN2="${PATTERN/ah_session_/ah_branch_}"
  CLONE_PATTERN2="${CLONE_PATTERN2/ah_snapshot_/ah_branch_}"
  CLONES=$(zfs list -t filesystem -o name,used -H | grep -E "$CLONE_PATTERN1|$CLONE_PATTERN2" || true)
fi

if [[ -z "$SNAPSHOTS" && -z "$CLONES" ]]; then
  echo "No snapshots or clones matching pattern '$PATTERN' found."
  exit 0
fi

# Display clones
if [[ -n "$CLONES" ]]; then
  CLONE_COUNT=$(echo "$CLONES" | wc -l)
  echo "Found $CLONE_COUNT clone(s) (will be deleted first):"
  echo ""
  while read -r name size; do
    echo "  $size  $name"
  done <<<"$CLONES"
  echo ""
fi

# Display snapshots
if [[ -n "$SNAPSHOTS" ]]; then
  SNAPSHOT_COUNT=$(echo "$SNAPSHOTS" | wc -l)
  echo "Found $SNAPSHOT_COUNT snapshot(s) matching '$PATTERN':"
  echo ""
  while read -r name size; do
    # Check if this snapshot has clones that block deletion
    snapshot_clones=$(zfs list -t snapshot -o clones -H "$name" 2>/dev/null | grep -v '^-$' || true)
    if [[ -n "$snapshot_clones" ]]; then
      echo "  $size  $name"
      echo "         └── clone: $snapshot_clones"
    else
      echo "  $size  $name"
    fi
  done <<<"$SNAPSHOTS"
  echo ""
else
  SNAPSHOT_COUNT=0
fi

if [[ "$DRY_RUN" == "true" ]]; then
  echo "[DRY RUN] Would delete ${CLONE_COUNT:-0} clone(s) and ${SNAPSHOT_COUNT:-0} snapshot(s)."
  exit 0
fi

# Confirm before deletion
TOTAL=$((${CLONE_COUNT:-0} + ${SNAPSHOT_COUNT:-0}))
read -p "Delete $TOTAL item(s) (clones first, then snapshots)? [y/N] " -n 1 -r
echo ""

if [[ ! $REPLY =~ ^[Yy]$ ]]; then
  echo "Aborted."
  exit 1
fi

# Validate sudo access upfront (prompts for password once)
sudo -v || {
  echo "Error: sudo access required."
  exit 1
}

DELETED=0
FAILED=0

# Delete clones first (required before snapshots can be deleted)
if [[ -n "$CLONES" ]]; then
  echo "Deleting clones..."
  while read -r name _size; do
    if sudo zfs destroy "$name" 2>/dev/null; then
      echo "  Deleted: $name"
      ((DELETED++)) || true
    else
      echo "  Failed:  $name"
      ((FAILED++)) || true
    fi
  done <<<"$CLONES"
  echo ""
fi

# Delete snapshots
if [[ -n "$SNAPSHOTS" ]]; then
  echo "Deleting snapshots..."
  while read -r name _size; do
    if sudo zfs destroy "$name" 2>/dev/null; then
      echo "  Deleted: $name"
      ((DELETED++)) || true
    else
      echo "  Failed:  $name"
      ((FAILED++)) || true
    fi
  done <<<"$SNAPSHOTS"
  echo ""
fi

echo "Done. Deleted $DELETED item(s), failed $FAILED."
