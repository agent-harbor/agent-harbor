#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Copy native addon to dist-electron so it can be found without PnP
# This is needed for Playwright testing where PnP loader doesn't work properly
#
# If the native addon is not built, creates a stub module that returns mock values.
# This allows running tests without building the Rust native addon.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DIST_DIR="$SCRIPT_DIR/../dist-electron"
REPO_ROOT="$SCRIPT_DIR/../.."

# Find the native addon in PnP cache or local build
ADDON_FILE=$(find "$REPO_ROOT/.yarn/unplugged" -name "ah-gui-core.*.node" -type f 2>/dev/null | head -1)

# Also check in crates/ah-gui-core if it exists
if [ -z "$ADDON_FILE" ] && [ -d "$REPO_ROOT/crates/ah-gui-core" ]; then
  ADDON_FILE=$(find "$REPO_ROOT/crates/ah-gui-core" -name "*.node" -type f 2>/dev/null | head -1)
fi

if [ -z "$ADDON_FILE" ]; then
  echo "Warning: Native addon not found, creating stub module for testing" >&2

  # Create stub module directory
  mkdir -p "$DIST_DIR/node_modules/@agent-harbor/gui-core"

  # Create stub index.js that provides mock implementations
  cat >"$DIST_DIR/node_modules/@agent-harbor/gui-core/index.js" <<'EOF'
// Stub module for @agent-harbor/gui-core (native addon not built)
// This provides mock implementations for testing purposes
module.exports = {
  helloFromRust: () => "Hello from Rust (stub)",
  getPlatform: () => process.platform,
};
EOF

  # Create stub package.json
  cat >"$DIST_DIR/node_modules/@agent-harbor/gui-core/package.json" <<'EOF'
{
  "name": "@agent-harbor/gui-core",
  "version": "0.0.0-stub",
  "main": "index.js"
}
EOF

  echo "Created stub module at $DIST_DIR/node_modules/@agent-harbor/gui-core/"
  exit 0
fi

# Create node_modules/@agent-harbor/gui-core in dist-electron
mkdir -p "$DIST_DIR/node_modules/@agent-harbor/gui-core"

# Get the addon directory
ADDON_DIR=$(dirname "$ADDON_FILE")

# Copy the addon
cp "$ADDON_FILE" "$DIST_DIR/node_modules/@agent-harbor/gui-core/"

# Copy package.json
if [ -f "$ADDON_DIR/package.json" ]; then
  cp "$ADDON_DIR/package.json" "$DIST_DIR/node_modules/@agent-harbor/gui-core/"
fi

# Copy index.js (required for module loading)
if [ -f "$ADDON_DIR/index.js" ]; then
  cp "$ADDON_DIR/index.js" "$DIST_DIR/node_modules/@agent-harbor/gui-core/"
fi

# Copy index.d.ts (TypeScript definitions)
if [ -f "$ADDON_DIR/index.d.ts" ]; then
  cp "$ADDON_DIR/index.d.ts" "$DIST_DIR/node_modules/@agent-harbor/gui-core/"
fi

echo "Copied native addon to $DIST_DIR/node_modules/@agent-harbor/gui-core/"
