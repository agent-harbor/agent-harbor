#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# nix-diff-sorted.sh - Compare two nix derivations with sorted inputs
#
# This script compares two nix flake outputs by:
# 1. Extracting the buildInputs package names from each derivation
# 2. Sorting the package lists alphabetically
# 3. Showing the diff between the sorted lists
#
# This is useful for verifying that refactoring commits are functionally
# equivalent even if they change the order of packages in buildInputs.
#
# Usage:
#   ./scripts/nix-diff-sorted.sh <flake-ref1> <flake-ref2>
#
# Examples:
#   # Compare a git revision with the current working tree
#   ./scripts/nix-diff-sorted.sh '.?rev=abc123#devShells.x86_64-linux.default' '.#devShells.x86_64-linux.default'
#
#   # Compare two git revisions
#   ./scripts/nix-diff-sorted.sh '.?rev=abc123#devShells.x86_64-linux.default' '.?rev=def456#devShells.x86_64-linux.default'
#
#   # Compare with main branch
#   ./scripts/nix-diff-sorted.sh '.?rev=main#devShells.x86_64-linux.default' '.#devShells.x86_64-linux.default'

set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "Usage: $0 <flake-ref1> <flake-ref2>" >&2
  echo "" >&2
  echo "Examples:" >&2
  echo "  $0 '.?rev=abc123#devShells.x86_64-linux.default' '.#devShells.x86_64-linux.default'" >&2
  echo "  $0 '.?rev=main#devShells.x86_64-linux.default' '.#devShells.x86_64-linux.default'" >&2
  exit 1
fi

FLAKE_REF1="$1"
FLAKE_REF2="$2"

# Extract package names from a flake reference's buildInputs
# Returns sorted, unique package names (one per line)
extract_sorted_packages() {
  local flake_ref="$1"
  nix eval "${flake_ref}.buildInputs" \
    --apply 'builtins.map (x: x.name or "unknown")' \
    2>/dev/null |
    sed 's/\[ "//; s/" \]//; s/" "/\n/g' |
    sort |
    uniq
}

echo "Comparing buildInputs (sorted):"
echo "  Left:  $FLAKE_REF1"
echo "  Right: $FLAKE_REF2"
echo ""

# Create temporary files for the sorted package lists
TMPDIR=$(mktemp -d)
trap 'rm -rf "$TMPDIR"' EXIT

echo "Extracting packages from left derivation..."
extract_sorted_packages "$FLAKE_REF1" >"$TMPDIR/left.txt"

echo "Extracting packages from right derivation..."
extract_sorted_packages "$FLAKE_REF2" >"$TMPDIR/right.txt"

LEFT_COUNT=$(wc -l <"$TMPDIR/left.txt")
RIGHT_COUNT=$(wc -l <"$TMPDIR/right.txt")

echo ""
echo "Package counts: left=$LEFT_COUNT, right=$RIGHT_COUNT"
echo ""

# Show the diff
if diff -u "$TMPDIR/left.txt" "$TMPDIR/right.txt"; then
  echo "✓ No differences found (sorted buildInputs are identical)"
  exit 0
else
  echo ""
  echo "Differences found (see above)"
  echo ""
  echo "Legend:"
  echo "  - lines starting with '-' are only in the left derivation"
  echo "  - lines starting with '+' are only in the right derivation"
  exit 1
fi
