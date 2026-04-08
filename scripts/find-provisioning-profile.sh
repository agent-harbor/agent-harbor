#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Find a macOS provisioning profile by application-identifier (preferred)
# or by its internal Name field (fallback).
#
# Searches both the Xcode 16+ directory and the legacy MobileDevice directory.
# Xcode 16 (Sep 2024) moved profiles to a new location; this script checks
# the new location first, then falls back to the legacy path.
#
# When multiple profiles match, preference is given to profiles whose
# DeveloperCertificates include a certificate present in the local keychain
# (i.e. profiles that will actually work for signing on this machine).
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

# Map known profile names to their application-identifiers.
# This enables matching both manually-created profiles (exact name) and
# Xcode automatic signing profiles (which use names like "Mac Team
# Provisioning Profile: <bundle-id>").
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

# Collect SHA-1 fingerprints of signing certs in the keychain.
# We use this to prefer profiles whose DeveloperCertificates include a
# cert we can actually sign with on this machine.
KEYCHAIN_CERTS=""
while IFS= read -r line; do
  # Lines look like:  1) AABBCC... "Apple Development: ..."
  sha1=$(echo "$line" | sed -n 's/^[[:space:]]*[0-9]*)[[:space:]]*\([A-F0-9]*\).*/\1/p')
  if [ -n "$sha1" ]; then
    KEYCHAIN_CERTS="${KEYCHAIN_CERTS}${sha1} "
  fi
done < <(security find-identity -v -p codesigning 2>/dev/null || true)

# Check whether a profile's DeveloperCertificates contain any cert
# matching the keychain. Uses python3 to extract cert SHA-1 fingerprints.
profile_has_keychain_cert() {
  local profile_file="$1"
  [ -n "$KEYCHAIN_CERTS" ] || return 1
  local cert_shas
  cert_shas=$(security cms -D -i "$profile_file" 2>/dev/null | /usr/bin/python3 -c "
import plistlib, sys, hashlib
data = sys.stdin.buffer.read()
plist = plistlib.loads(data)
for cert in plist.get('DeveloperCertificates', []):
    print(hashlib.sha1(cert).hexdigest().upper())
" 2>/dev/null || true)
  local sha
  for sha in $cert_shas; do
    if [[ "$KEYCHAIN_CERTS" == *"$sha"* ]]; then
      return 0
    fi
  done
  return 1
}

# --- Pass 1: search by application-identifier (preferred) ---
# When we have an app-id mapping, match by app-id rather than name.
# This finds both manually-created and Xcode-managed profiles.
# Prefer profiles whose cert matches the keychain.
TARGET_APPID="${NAME_TO_APPID[$PROFILE_NAME]:-}"
if [ -n "$TARGET_APPID" ]; then
  BEST_FILE=""
  BEST_HAS_CERT=false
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
        has_cert=false
        if profile_has_keychain_cert "$f"; then
          has_cert=true
        fi
        # Prefer profiles with matching cert; among equals, pick latest expiry
        if [ -z "$BEST_FILE" ] ||
          { "$has_cert" && ! "$BEST_HAS_CERT"; } ||
          { "$has_cert" == "$BEST_HAS_CERT" && [[ "$expiry" > "$BEST_EXPIRY" ]]; }; then
          BEST_FILE="$f"
          BEST_HAS_CERT="$has_cert"
          BEST_EXPIRY="$expiry"
        fi
      fi
    done
  done
  if [ -n "$BEST_FILE" ]; then
    output_result "$BEST_FILE"
  fi
fi

# --- Pass 2: search by Name (exact match, fallback) ---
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
