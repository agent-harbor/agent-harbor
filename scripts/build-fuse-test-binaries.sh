#!/usr/bin/env sh
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Build FUSE test binaries for Linux and macOS (with macFUSE)

if [ "$(uname)" = "Linux" ]; then
  # `just start-ah-fs-snapshots-daemon` defaults to release-mode binaries and
  # keeps their paths in the long-running daemon environment. Rebuild that
  # release toolchain here so a clean test run after `cargo clean` does not
  # leave the daemon pointing at missing helper binaries.
  cargo build --release --package ah-fs-snapshots-daemon --bins
  cargo build --release --package agentharborfs-daemon
  cargo build --release --package agentharborfs-interpose-shim
  cargo build --release --package agentharborfs-fuse-host --features fuse

  # Some harnesses spawn their own debug daemon/host from the workspace target
  # directory, so keep the debug FUSE host available as well.
  cargo build --package agentharborfs-fuse-host --features fuse
  cargo build --package agentharborfs-fuse-stress --release
elif [ "$(uname)" = "Darwin" ]; then
  # Check if macFUSE is installed
  if [ -d "/Library/Filesystems/macfuse.fs" ]; then
    echo "Building FUSE test binaries for macOS (macFUSE detected)"
    cargo build --release --package ah-fs-snapshots-daemon --bins
    cargo build --release --package agentharborfs-daemon
    cargo build --release --package agentharborfs-interpose-shim
    cargo build --release --package agentharborfs-fuse-host --features fuse
    cargo build --package agentharborfs-fuse-host --features fuse
  else
    echo "Skipping FUSE tests on macOS: macFUSE not installed"
    echo "Install macFUSE from https://osxfuse.github.io/"
  fi
else
  echo "Skipping FUSE tests on unsupported platform ($(uname))"
fi
