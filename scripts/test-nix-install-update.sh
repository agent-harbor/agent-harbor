#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail
root_dir="$(cd "$(dirname "$0")/.." && pwd)"
nix=(nix --extra-experimental-features 'nix-command flakes')

INSTALL_NIX="${root_dir}/tests/nix-install-test/install.nix"
echo "Building .#ah and extracting store path..."
STORE_PATH=$("${nix[@]}" build .#ah --print-out-paths 2>/dev/null | head -1 || echo "")
if [[ -z "$STORE_PATH" ]]; then
  echo "Warning: No store path available (package not built yet)"
  STORE_PATH="null"
else
  echo "Found store path: $STORE_PATH"
  # Escape for sed
  STORE_PATH="\"${STORE_PATH}\""
fi

# Detect system and determine which param to update
SYSTEM=$("${nix[@]}" eval --impure --expr 'builtins.currentSystem' 2>/dev/null || echo "unknown")
case "$SYSTEM" in
x86_64-linux)
  PARAM="x86_64_linux_path"
  ;;
aarch64-linux)
  PARAM="aarch64_linux_path"
  ;;
x86_64-darwin)
  PARAM="x86_64_darwin_path"
  ;;
aarch64-darwin)
  PARAM="aarch64_darwin_path"
  ;;
*)
  echo "Warning: Unknown system '$SYSTEM', updating x86_64_linux_path as default"
  PARAM="x86_64_linux_path"
  ;;
esac

# Update the install.nix file - replace the default value (null or previous path)
# Pattern: param ? "..." or param ? null
sed -i -E "s|, ${PARAM} \? (\"[^\"]*\"|null)|, ${PARAM} ? ${STORE_PATH}|" "$INSTALL_NIX"

echo "Updated $PARAM in $INSTALL_NIX"
echo "New default: ${STORE_PATH}"

# Show git diff
git diff --no-color "$INSTALL_NIX" 2>/dev/null || true
