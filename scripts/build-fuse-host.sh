#!/usr/bin/env sh
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

PROFILE="${FUSE_BUILD_PROFILE:-debug}"
OS="$(uname)"

# FUSE host supported on Linux (libfuse) and macOS (macFUSE)
if [ "$OS" = "Linux" ] || [ "$OS" = "Darwin" ]; then
  # On macOS, macFUSE must be installed separately (kernel extension, not nix-managed)
  # Install from: https://osxfuse.github.io/ or `brew install macfuse`
  if [ "$OS" = "Darwin" ]; then
    # Ensure pkg-config can find macFUSE (prepend to handle nix-shell's pkg-config)
    export PKG_CONFIG_PATH="/usr/local/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"

    # Check if macFUSE is installed by looking for its .pc file directly
    # (nix's pkg-config wrapper may not honor PKG_CONFIG_PATH)
    if [ ! -f "/usr/local/lib/pkgconfig/fuse.pc" ]; then
      echo "Error: macFUSE is not installed (fuse.pc not found)."
      echo ""
      echo "macFUSE is required to build the FUSE host on macOS."
      echo "It cannot be managed through nix because it requires a kernel extension."
      echo ""
      echo "Install macFUSE from: https://osxfuse.github.io/"
      echo "Or via Homebrew: brew install macfuse"
      echo ""
      echo "After installation, you may need to approve the kernel extension in:"
      echo "  System Settings > Privacy & Security"
      exit 1
    fi
  fi

  if [ "$PROFILE" = "release" ]; then
    cargo build --release --package agentharborfs-fuse-host --features fuse --bin agentharborfs-fuse-host
  else
    cargo build --package agentharborfs-fuse-host --features fuse --bin agentharborfs-fuse-host
  fi
else
  echo "Skipping FUSE host build on unsupported platform ($OS)"
fi
