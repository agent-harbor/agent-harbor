#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Sync a flake input's rev with the current HEAD of a git submodule.
#
# This updates flake.nix to use the current commit from the submodule,
# which is useful after updating the submodule to a new version.
#
# Usage:
#   ./scripts/sync-flake-rev.sh <input-name> <submodule-path>
#
# Examples:
#   ./scripts/sync-flake-rev.sh goose vendor/goose
#   ./scripts/sync-flake-rev.sh opencode vendor/opencode

set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "Usage: $0 <input-name> <submodule-path>"
  echo "Example: $0 goose vendor/goose"
  exit 1
fi

INPUT_NAME="$1"
SUBMODULE_PATH="$2"

# Get the current HEAD of the submodule
# Use git -C which handles all submodule setups (regular, worktrees, etc.)
if [[ -e "${SUBMODULE_PATH}/.git" ]]; then
  CURRENT_REV=$(git -C "${SUBMODULE_PATH}" rev-parse HEAD)
elif [[ -f ".git/modules/${SUBMODULE_PATH}/HEAD" ]]; then
  # Fallback for older git versions
  CURRENT_REV=$(cat ".git/modules/${SUBMODULE_PATH}/HEAD")
else
  echo "Error: Cannot find git info for submodule at ${SUBMODULE_PATH}"
  echo "Make sure the submodule is initialized: git submodule update --init ${SUBMODULE_PATH}"
  exit 1
fi

echo "Current ${INPUT_NAME} submodule HEAD: ${CURRENT_REV}"

# Find and update the rev in flake.nix
# The pattern we're looking for is: url = "github:owner/repo?rev=<hash>";
# We need to find the block for the specific input and update its rev

if ! grep -q "^[[:space:]]*${INPUT_NAME}[[:space:]]*=" flake.nix; then
  echo "Error: Cannot find input '${INPUT_NAME}' in flake.nix"
  exit 1
fi

# Use sed to update the rev in the URL
# This handles the pattern: url = "github:owner/repo?rev=<old-hash>";
OLD_REV=$(grep -A5 "^[[:space:]]*${INPUT_NAME}[[:space:]]*=" flake.nix | grep -oP 'rev=\K[a-f0-9]+' | head -1)

if [[ -z "$OLD_REV" ]]; then
  echo "Error: Cannot find rev= in URL for input '${INPUT_NAME}'"
  echo "Make sure the input uses a GitHub URL with ?rev= parameter"
  exit 1
fi

if [[ "$OLD_REV" == "$CURRENT_REV" ]]; then
  echo "flake.nix is already up to date (rev=${CURRENT_REV})"
  exit 0
fi

echo "Updating flake.nix: rev=${OLD_REV} -> rev=${CURRENT_REV}"

# Perform the replacement
sed -i "s|rev=${OLD_REV}|rev=${CURRENT_REV}|g" flake.nix

echo "Done! Run 'nix flake update ${INPUT_NAME}' to update the lock file"
