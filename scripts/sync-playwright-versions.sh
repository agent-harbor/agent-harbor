#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Synchronize Playwright package versions with Nix playwright-driver version.
# This script updates @playwright/test and playwright versions in package.json files
# to match the version provided by pkgs.playwright-driver in nixpkgs.
#
# Usage: sync-playwright-versions.sh [--install]
#
# Options:
#   --install    Run yarn install after updating package.json files
#
# Exit codes:
#   0  - Success (versions synchronized)
#   1  - Error (failed to detect version or update files)
#   2  - No changes needed (versions already synchronized)

set -euo pipefail

# Parse arguments
RUN_INSTALL=false
if [ "${1:-}" = "--install" ]; then
  RUN_INSTALL=true
fi

# Detect the Nix playwright-driver version
echo "🔍 Detecting Nix playwright-driver version..."

# Try to use PLAYWRIGHT_NIX_VERSION if already set in the devshell
if [ -n "${PLAYWRIGHT_NIX_VERSION:-}" ]; then
  NIX_VERSION="$PLAYWRIGHT_NIX_VERSION"
  echo "   Using PLAYWRIGHT_NIX_VERSION from environment: $NIX_VERSION"
else
  # Otherwise, we need to run in the devshell to get the correct version
  # This ensures we use the flake's nixpkgs, not the system channel
  echo "   PLAYWRIGHT_NIX_VERSION not set, entering devshell to query..."

  # Run nix develop and extract just the version (last line of output)
  # The devshell hook prints various messages to stdout, so we take the last line
  NIX_VERSION_OUTPUT=$(nix develop --command bash -c 'echo $PLAYWRIGHT_NIX_VERSION' 2>&1)

  if [ $? -ne 0 ]; then
    echo "❌ ERROR: Failed to enter devshell" >&2
    echo "$NIX_VERSION_OUTPUT" >&2
    exit 1
  fi

  # Extract the last line which should be the version
  NIX_VERSION=$(echo "$NIX_VERSION_OUTPUT" | tail -1)

  # Validate it looks like a version number
  if ! echo "$NIX_VERSION" | grep -qE '^[0-9]+\.[0-9]+\.[0-9]+$'; then
    echo "❌ ERROR: Invalid version format detected: '$NIX_VERSION'" >&2
    echo "   Full output:" >&2
    echo "$NIX_VERSION_OUTPUT" >&2
    echo "   This indicates a problem with nix/devshell.nix configuration" >&2
    exit 1
  fi

  echo "   Detected from devshell: $NIX_VERSION"
fi

if [ -z "$NIX_VERSION" ]; then
  echo "❌ ERROR: playwright-driver version is empty" >&2
  exit 1
fi

echo ""
echo "📝 Target Playwright version: $NIX_VERSION"
echo ""

# List of package.json files to update
PACKAGE_JSON_FILES=(
  "package.json" # Root monorepo - used by scripts in scripts/ directory
  "webui/e2e-tests/package.json"
  "electron-app/package.json"
  "webui/app/package.json" # Has @storybook/test-runner which pulls in playwright
)

# Track if any files were modified
MODIFIED=false

# Function to update a single package.json file
update_package_json() {
  local pkg_json="$1"

  if [ ! -f "$pkg_json" ]; then
    echo "⚠️  WARNING: $pkg_json not found, skipping"
    return
  fi

  # Read current versions
  local current_test_version=""
  local current_pw_version=""

  if grep -q '"@playwright/test"' "$pkg_json"; then
    current_test_version=$(grep -o '"@playwright/test":[[:space:]]*"[^^~]*[0-9.]*"' "$pkg_json" | grep -o '[0-9][0-9.]*' | head -1)
  fi

  if grep -q '"playwright"' "$pkg_json"; then
    current_pw_version=$(grep -o '"playwright":[[:space:]]*"[^^~]*[0-9.]*"' "$pkg_json" | grep -o '[0-9][0-9.]*' | head -1)
  fi

  local needs_update=false

  echo "📦 Checking $pkg_json:"

  if [ -n "$current_test_version" ]; then
    if [ "$current_test_version" != "$NIX_VERSION" ]; then
      echo "   @playwright/test: $current_test_version → $NIX_VERSION"
      needs_update=true
    else
      echo "   @playwright/test: $current_test_version (✓ already up to date)"
    fi
  fi

  if [ -n "$current_pw_version" ]; then
    if [ "$current_pw_version" != "$NIX_VERSION" ]; then
      echo "   playwright: $current_pw_version → $NIX_VERSION"
      needs_update=true
    else
      echo "   playwright: $current_pw_version (✓ already up to date)"
    fi
  fi

  if [ "$needs_update" = false ]; then
    echo ""
    return
  fi

  # Create a backup
  cp "$pkg_json" "$pkg_json.bak"

  # Update versions using sed
  # This removes any ^ or ~ prefix and sets exact version
  sed -i.tmp \
    -e 's/"@playwright\/test":[[:space:]]*"[^^~]*[0-9.]*"/"@playwright\/test": "'"$NIX_VERSION"'"/' \
    -e 's/"playwright":[[:space:]]*"[^^~]*[0-9.]*"/"playwright": "'"$NIX_VERSION"'"/' \
    "$pkg_json"

  # Remove sed backup file
  rm -f "$pkg_json.tmp"

  # Verify the update worked
  local new_test_version=""
  local new_pw_version=""

  if grep -q '"@playwright/test"' "$pkg_json"; then
    new_test_version=$(grep -o '"@playwright/test":[[:space:]]*"[0-9.]*"' "$pkg_json" | grep -o '[0-9][0-9.]*' | head -1)
  fi

  if grep -q '"playwright"' "$pkg_json"; then
    new_pw_version=$(grep -o '"playwright":[[:space:]]*"[0-9.]*"' "$pkg_json" | grep -o '[0-9][0-9.]*' | head -1)
  fi

  if ([ -n "$current_test_version" ] && [ "$new_test_version" != "$NIX_VERSION" ]) ||
    ([ -n "$current_pw_version" ] && [ "$new_pw_version" != "$NIX_VERSION" ]); then
    echo "   ❌ ERROR: Update verification failed for $pkg_json" >&2
    # Restore backup
    mv "$pkg_json.bak" "$pkg_json"
    exit 1
  fi

  # Remove backup if successful
  rm -f "$pkg_json.bak"

  echo "   ✅ Updated successfully"
  echo ""
  MODIFIED=true
}

# Update all package.json files
for pkg_json in "${PACKAGE_JSON_FILES[@]}"; do
  update_package_json "$pkg_json"
done

if [ "$MODIFIED" = false ]; then
  echo "✅ All package.json files are already synchronized with Nix version $NIX_VERSION"
  exit 2
fi

echo "✅ Successfully synchronized Playwright versions to $NIX_VERSION"
echo ""

# Optionally run yarn install
if [ "$RUN_INSTALL" = true ]; then
  echo "📦 Running yarn install in updated directories..."
  echo ""

  for pkg_json in "${PACKAGE_JSON_FILES[@]}"; do
    if [ -f "$pkg_json" ]; then
      pkg_dir=$(dirname "$pkg_json")
      echo "   Installing dependencies in $pkg_dir..."
      (cd "$pkg_dir" && yarn install)
    fi
  done

  echo ""
  echo "✅ Yarn dependencies installed successfully"
fi

echo ""
echo "💡 Next steps:"
if [ "$RUN_INSTALL" = false ]; then
  echo "   - Run 'yarn install' in the updated directories"
fi
echo "   - Exit and re-enter the devshell to verify (no warnings should appear)"
echo "   - Commit the updated package.json files"
