#!/usr/bin/env sh
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Build FUSE test binaries for Linux and macOS (with macFUSE)

if [ "$(uname)" = "Linux" ]; then
  cargo build --package agentfs-fuse-host --features fuse
  cargo build --package agentfs-fuse-stress --release
elif [ "$(uname)" = "Darwin" ]; then
  # Check if macFUSE is installed
  if [ -d "/Library/Filesystems/macfuse.fs" ]; then
    echo "Building FUSE test binaries for macOS (macFUSE detected)"
    cargo build --package agentfs-fuse-host --features fuse
  else
    echo "Skipping FUSE tests on macOS: macFUSE not installed"
    echo "Install macFUSE from https://osxfuse.github.io/"
  fi
else
  echo "Skipping FUSE tests on unsupported platform ($(uname))"
fi
