#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Find a macOS provisioning profile by its internal Name field, with
# automatic fallback to searching by application-identifier.
#
# Searches both the Xcode 16+ directory and the legacy MobileDevice directory.
# Xcode 16 (Sep 2024) moved profiles to a new location; this script checks
# the new location first, then falls back to the legacy path.
#
# The name-based search handles profiles created manually (e.g. via the Apple
# Developer portal), while the app-id fallback handles profiles created by
# Xcode automatic signing (which uses names like "Mac Team Provisioning
# Profile: <bundle-id>").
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

# Map known profile names to their application-identifiers for fallback search.
# Xcode automatic signing creates profiles with different names (e.g.
# "Mac Team Provisioning Profile: <bundle-id>"), so when the name doesn't
# match, we try matching by the app-id embedded in the profile's entitlements.
declare -A NAME_TO_APPID=(
  ["Agent Harbor Development"]="22N368X833.com.agentharbor.AgentHarbor"
  ["AgentHarborFS Provisioning Profile"]="22N368X833.com.agentharbor.AgentHarbor.AgentHarborFS"
  ["Agent Harbor Provisioning Profile"]="22N368X833.com.agentharbor.AgentHarbor"
)

output_result() {
  local f="$1"
  if [ -n "$COPY_TO" ]; then
    cp "$f" "$COPY_TO"
    echo "Copied profile → $COPY_TO"
  else
    echo "$f"
  fi
  exit 0
}

# Pass 1: search by Name (exact match)
for dir in "${SEARCH_DIRS[@]}"; do
  [ -d "$dir" ] || continue
  for f in "$dir"/*.provisionprofile; do
    [ -f "$f" ] || continue
    name=$(security cms -D -i "$f" 2>/dev/null | plutil -extract Name raw - 2>/dev/null || true)
    if [ "$name" = "$PROFILE_NAME" ]; then
      output_result "$f"
    fi
  done
done

# Pass 2: fallback to application-identifier if we have a mapping.
# When multiple profiles match the same app-id, pick the one with the latest
# expiration date (newest profiles are most likely to include the current
# developer's cert and device).
TARGET_APPID="${NAME_TO_APPID[$PROFILE_NAME]:-}"
if [ -n "$TARGET_APPID" ]; then
  BEST_FILE=""
  BEST_EXPIRY=""
  for dir in "${SEARCH_DIRS[@]}"; do
    [ -d "$dir" ] || continue
    for f in "$dir"/*.provisionprofile; do
      [ -f "$f" ] || continue
      plist=$(security cms -D -i "$f" 2>/dev/null || true)
      [ -n "$plist" ] || continue
      appid=$(echo "$plist" |
        plutil -extract 'Entitlements.com\.apple\.application-identifier' raw - 2>/dev/null || true)
      if [ "$appid" = "$TARGET_APPID" ]; then
        expiry=$(echo "$plist" | plutil -extract ExpirationDate raw - 2>/dev/null || echo "")
        if [ -z "$BEST_FILE" ] || [[ "$expiry" > "$BEST_EXPIRY" ]]; then
          BEST_FILE="$f"
          BEST_EXPIRY="$expiry"
        fi
      fi
    done
  done
  if [ -n "$BEST_FILE" ]; then
    output_result "$BEST_FILE"
  fi
fi

echo "Error: No provisioning profile found for '$PROFILE_NAME'." >&2
if [ -n "$TARGET_APPID" ]; then
  echo "Also searched by app-id: $TARGET_APPID" >&2
fi
echo "Searched in:" >&2
for dir in "${SEARCH_DIRS[@]}"; do
  echo "  $dir" >&2
done
echo "" >&2
echo "Install profiles via Xcode automatic signing or download from the Apple Developer portal." >&2
echo "See docs/contributors/how-to-set-up-code-signing-for-fskit-development.md" >&2
exit 1
