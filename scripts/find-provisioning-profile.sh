#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Find a macOS provisioning profile by its internal Name field.
#
# Searches both the Xcode 16+ directory and the legacy MobileDevice directory.
# Xcode 16 (Sep 2024) moved profiles to a new location; this script checks
# the new location first, then falls back to the legacy path.
#
# Usage: find-provisioning-profile.sh [--copy-to <dest>] <profile-name>
#
# The profile name can use underscores in place of spaces (e.g.
# "Agent_Harbor_Development" matches "Agent Harbor Development").
#
# Options:
#   --copy-to <dest>  Copy the found profile to <dest> instead of printing the path
#
# Output: absolute path to the matching .provisionprofile file (unless --copy-to)
# Exit:   0 on success, 1 if not found

set -euo pipefail

COPY_TO=""
while [[ $# -gt 0 ]]; do
  case "$1" in
  --copy-to)
    COPY_TO="$2"
    shift 2
    ;;
  *)
    break
    ;;
  esac
done

if [ $# -lt 1 ]; then
  echo "Usage: $0 [--copy-to <dest>] <profile-name>" >&2
  echo "  profile-name: the Name field inside the provisioning profile" >&2
  echo "  Underscores are converted to spaces automatically." >&2
  echo "  Example: $0 Agent_Harbor_Development" >&2
  exit 1
fi

# Convert underscores to spaces so callers can pass shell-friendly names
PROFILE_NAME="${1//_/ }"

SEARCH_DIRS=(
  "$HOME/Library/Developer/Xcode/UserData/Provisioning Profiles"
  "$HOME/Library/MobileDevice/Provisioning Profiles"
)

for dir in "${SEARCH_DIRS[@]}"; do
  [ -d "$dir" ] || continue
  for f in "$dir"/*.provisionprofile; do
    [ -f "$f" ] || continue
    name=$(security cms -D -i "$f" 2>/dev/null | plutil -extract Name raw - 2>/dev/null || true)
    if [ "$name" = "$PROFILE_NAME" ]; then
      if [ -n "$COPY_TO" ]; then
        cp "$f" "$COPY_TO"
        echo "Copied '$PROFILE_NAME' → $COPY_TO"
      else
        echo "$f"
      fi
      exit 0
    fi
  done
done

echo "Error: No provisioning profile named '$PROFILE_NAME' found." >&2
echo "Searched in:" >&2
for dir in "${SEARCH_DIRS[@]}"; do
  echo "  $dir" >&2
done
echo "" >&2
echo "Install profiles via Xcode automatic signing or download from the Apple Developer portal." >&2
echo "See docs/contributors/how-to-set-up-code-signing-for-fskit-development.md" >&2
exit 1
