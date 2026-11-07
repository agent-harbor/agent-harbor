#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Copy the 'ah' CLI binary to dist-electron/cli so it can be found at runtime.
#
# This simulates the packaged app bundle layout where the CLI is in resources/cli/.
# In development, app.isPackaged is false, so getAhBinaryPath() doesn't look in
# resources/cli/ by default. To test the production layout, we need to either:
#   1. Set AH_BINARY env var to point to the binary
#   2. Set ELECTRON_IS_PACKAGED=true to make it look in the cli/ folder
#
# This script copies the binary and sets up the structure so tests can verify
# the production code path.
#
# Usage:
#   ./copy-cli-binary.sh [release|debug]
#
# If no argument is provided, defaults to release.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DIST_DIR="$SCRIPT_DIR/../dist-electron"
REPO_ROOT="$SCRIPT_DIR/../.."

# Determine build profile
PROFILE="${1:-release}"

if [[ "$PROFILE" != "release" && "$PROFILE" != "debug" ]]; then
  echo "Error: Profile must be 'release' or 'debug'" >&2
  exit 1
fi

# Determine architecture
ARCH=$(uname -m)
case "$ARCH" in
arm64 | aarch64)
  ARCH_NAME="arm64"
  ;;
x86_64 | amd64)
  ARCH_NAME="x64"
  ;;
*)
  echo "Warning: Unknown architecture $ARCH, defaulting to x64" >&2
  ARCH_NAME="x64"
  ;;
esac

# Source binary path
SOURCE_BINARY="$REPO_ROOT/target/$PROFILE/ah"

if [[ ! -f "$SOURCE_BINARY" ]]; then
  echo "Error: CLI binary not found at $SOURCE_BINARY" >&2
  echo "Run 'cargo build -p ah-cli $([ "$PROFILE" = "release" ] && echo "--release")' first" >&2
  exit 1
fi

# Create destination directory
CLI_DIR="$DIST_DIR/cli"
mkdir -p "$CLI_DIR"

# Destination binary name (matches getAhBinaryPath in ah-webui-subprocess.ts)
DEST_BINARY="$CLI_DIR/ah-$ARCH_NAME"

# Copy the binary
cp "$SOURCE_BINARY" "$DEST_BINARY"
chmod +x "$DEST_BINARY"

# Ad-hoc sign the binary (required on macOS to prevent SIGKILL when spawned from Electron).
# A failed signature is a failed copy: the binary would be killed on its first spawn.
if [[ "$(uname)" == "Darwin" ]]; then
  echo "Ad-hoc signing binary for macOS..."
  codesign --force -s - "$DEST_BINARY"
fi

echo "Copied CLI binary to $DEST_BINARY"
