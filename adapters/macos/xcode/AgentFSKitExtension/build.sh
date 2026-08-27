#!/bin/bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Build script for AgentFSKitExtension
# This script builds the Rust crates and prepares them for Swift linking
#
# Usage:
#   ./build.sh                    # Build for current architecture
#   ARCH=universal ./build.sh     # Build universal binary (arm64 + x86_64)
#   CONFIGURATION=debug ./build.sh # Build in debug mode

set -e

echo "Building AgentFS FSKit Extension..."

# Get the project root (assuming this script is in adapters/macos/xcode/AgentFSKitExtension/)
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/../../../.." && pwd)"
echo "Script dir: $SCRIPT_DIR"
echo "Calculated project root: $PROJECT_ROOT"

# Configuration
CONFIGURATION=${CONFIGURATION:-release}
ARCH=${ARCH:-native} # native, arm64, x86_64, or universal
echo "Building in $CONFIGURATION configuration for $ARCH architecture"

# Verify we have the correct project root by checking for Cargo.toml
if [ ! -f "$PROJECT_ROOT/Cargo.toml" ]; then
  echo "Error: Could not find Cargo.toml in $PROJECT_ROOT"
  echo "Script dir: $SCRIPT_DIR"
  echo "Calculated project root: $PROJECT_ROOT"
  exit 1
fi

echo "Project root: $PROJECT_ROOT"

# Build the Rust crates first
echo "Building Rust crates..."
cd "$PROJECT_ROOT"

# Determine cargo release flag
CARGO_PROFILE=""
if [ "$CONFIGURATION" = "release" ]; then
  CARGO_PROFILE="--release"
fi

# Where cargo actually writes. The devshell relocates the build directory via
# CARGO_TARGET_DIR, so the in-tree `target/` is only the fallback — reading from
# it unconditionally meant the cargo builds below succeeded and the lipo/cp that
# consumes them then failed on a path that never existed.
TARGET_ROOT="${CARGO_TARGET_DIR:-$PROJECT_ROOT/target}"
RUST_CONFIG_DIR=$([ "$CONFIGURATION" = "release" ] && echo "release" || echo "debug")

# Build unified library to avoid duplicate symbol issues with Swift linking
# See: https://mozilla.github.io/application-services/book/design/swift-package-manager.html
echo "Building unified AgentFS FSKit library (agentfs-fskit-unified)..."

mkdir -p "$SCRIPT_DIR/libs"

if [ "$ARCH" = "universal" ]; then
  # Build for both architectures and create fat library
  echo "Building for aarch64-apple-darwin..."
  cargo build $CARGO_PROFILE --target aarch64-apple-darwin -p agentfs-fskit-unified

  echo "Building for x86_64-apple-darwin..."
  cargo build $CARGO_PROFILE --target x86_64-apple-darwin -p agentfs-fskit-unified

  echo "Creating universal Rust library with lipo..."
  lipo -create \
    "$TARGET_ROOT/aarch64-apple-darwin/$RUST_CONFIG_DIR/libagentfs_fskit_unified.a" \
    "$TARGET_ROOT/x86_64-apple-darwin/$RUST_CONFIG_DIR/libagentfs_fskit_unified.a" \
    -output "$SCRIPT_DIR/libs/libagentfs_fskit_unified.a"
elif [ "$ARCH" = "arm64" ]; then
  cargo build $CARGO_PROFILE --target aarch64-apple-darwin -p agentfs-fskit-unified
  cp "$TARGET_ROOT/aarch64-apple-darwin/$RUST_CONFIG_DIR/libagentfs_fskit_unified.a" "$SCRIPT_DIR/libs/"
elif [ "$ARCH" = "x86_64" ]; then
  cargo build $CARGO_PROFILE --target x86_64-apple-darwin -p agentfs-fskit-unified
  cp "$TARGET_ROOT/x86_64-apple-darwin/$RUST_CONFIG_DIR/libagentfs_fskit_unified.a" "$SCRIPT_DIR/libs/"
else
  # Native architecture
  cargo build $CARGO_PROFILE -p agentfs-fskit-unified
  cp "$TARGET_ROOT/$RUST_CONFIG_DIR/libagentfs_fskit_unified.a" "$SCRIPT_DIR/libs/"
fi

echo "Building Swift extension with Swift Package Manager..."
cd "$SCRIPT_DIR"

# The Nix devshell exports DEVELOPER_DIR/SDKROOT pointing at the Nix `apple-sdk`
# and puts a Nix `swift` on PATH, so cargo builds reproducibly. SwiftPM, however,
# must build the FSKit extension against a SELF-CONSISTENT Apple toolchain: the
# Swift compiler and the SDK it links have to come from the same release. Mixing
# the system compiler with the older Nix SDK (or vice-versa) fails with
#   error: failed to build module 'Swift'; this SDK is not supported by the
#   compiler (the SDK is built with 'Apple Swift version X', while this compiler
#   is 'Apple Swift version Y'). Please select a toolchain which matches the SDK.
# Merely unsetting SDKROOT is not enough — the Nix `swift` driver on PATH still
# re-injects the Nix SDK even while dispatching to the system swiftc via
# DEVELOPER_DIR. So pin the WHOLE toolchain to the system Xcode/CommandLineTools
# for these invocations only: invoke /usr/bin/swift explicitly (the macOS shim
# that honors DEVELOPER_DIR) and set SDKROOT to the matching system SDK. The
# cargo steps above keep the Nix SDK.
# CRITICAL: `xcode-select -p` ECHOES $DEVELOPER_DIR when that env var is set, and
# the Nix devshell exports DEVELOPER_DIR=<nix apple-sdk>. So a plain
# `xcode-select -p` returns the NIX path, not the real system selection — which is
# exactly why earlier attempts kept linking the Nix SDK. Query it with
# DEVELOPER_DIR (and SDKROOT) UNSET to get the persistent system toolchain, and
# reject any /nix/store result as a belt-and-suspenders guard.
SYSTEM_DEVELOPER_DIR="$(env -u DEVELOPER_DIR -u SDKROOT /usr/bin/xcode-select -p 2>/dev/null || true)"
case "$SYSTEM_DEVELOPER_DIR" in
"" | /nix/store/*) SYSTEM_DEVELOPER_DIR="/Library/Developer/CommandLineTools" ;;
esac
# Resolve the matching system SDK with the system xcrun, again with the Nix
# DEVELOPER_DIR/SDKROOT dropped so xcrun cannot echo the Nix SDK back.
SYSTEM_SDKROOT="$(env -u DEVELOPER_DIR -u SDKROOT DEVELOPER_DIR="$SYSTEM_DEVELOPER_DIR" /usr/bin/xcrun --sdk macosx --show-sdk-path 2>/dev/null || true)"
case "$SYSTEM_SDKROOT" in
/nix/store/*) SYSTEM_SDKROOT="" ;;
esac
echo "Using system Swift toolchain: DEVELOPER_DIR=$SYSTEM_DEVELOPER_DIR SDKROOT=${SYSTEM_SDKROOT:-<unset>}"
# SwiftPM links `libs/libagentfs_fskit_unified.a` through linker FLAGS, which
# creates no dependency edge on the archive. So when only the Rust side changes,
# SwiftPM considers the executable up to date and SKIPS the link — and the deploy
# then happily bundles, signs and installs a binary containing stale Rust. That
# failure is silent and expensive: it produced a string of "the fix had no
# effect" conclusions that were really "the fix was never in the binary",
# including one chased across several hours.
#
# Force the relink whenever the archive is newer than the link product.
invalidate_stale_link_product() {
  local cfg_dir="$1"
  local product="$SCRIPT_DIR/.build/$cfg_dir/AgentFSKitExtension"
  local archive="$SCRIPT_DIR/libs/libagentfs_fskit_unified.a"
  if [ -f "$product" ] && [ -f "$archive" ] && [ "$archive" -nt "$product" ]; then
    echo "Rust archive is newer than the Swift link product — forcing relink"
    rm -f "$product"
  fi
}

swift_build() {
  # Always neutralize the leaked Nix env: pin DEVELOPER_DIR to the resolved system
  # toolchain and either set the resolved system SDK or unset SDKROOT so the system
  # toolchain self-resolves its own matching SDK. The Nix SDK never reaches swift.
  if [ -n "$SYSTEM_SDKROOT" ]; then
    env DEVELOPER_DIR="$SYSTEM_DEVELOPER_DIR" SDKROOT="$SYSTEM_SDKROOT" /usr/bin/swift build "$@"
  else
    env -u SDKROOT DEVELOPER_DIR="$SYSTEM_DEVELOPER_DIR" /usr/bin/swift build "$@"
  fi
}

# Build with SwiftPM
if [ "$ARCH" = "universal" ]; then
  # Build for both architectures
  echo "Building Swift for arm64..."
  invalidate_stale_link_product "arm64-apple-macosx/$CONFIGURATION"
  swift_build --configuration "$CONFIGURATION" --arch arm64

  echo "Building Swift for x86_64..."
  invalidate_stale_link_product "x86_64-apple-macosx/$CONFIGURATION"
  swift_build --configuration "$CONFIGURATION" --arch x86_64
else
  invalidate_stale_link_product "arm64-apple-macosx/$CONFIGURATION"
  swift_build --configuration "$CONFIGURATION"
fi

# Create the .appex bundle structure manually
echo "Creating extension bundle..."
mkdir -p "$SCRIPT_DIR/AgentFSKitExtension.appex/Contents/MacOS"
mkdir -p "$SCRIPT_DIR/AgentFSKitExtension.appex/Contents/Resources"

# Find and copy the built binary
find_binary() {
  local arch_dir="$1"
  local config="$2"
  local paths=(
    "$SCRIPT_DIR/.build/$arch_dir-apple-macosx/$config/AgentFSKitExtension"
    "$SCRIPT_DIR/.build/apple/Products/$config/AgentFSKitExtension"
  )
  for p in "${paths[@]}"; do
    if [ -f "$p" ]; then
      echo "$p"
      return 0
    fi
  done
  return 1
}

if [ "$ARCH" = "universal" ]; then
  # Create universal binary with lipo
  ARM64_BINARY=$(find_binary "arm64" "$CONFIGURATION") || true
  X86_64_BINARY=$(find_binary "x86_64" "$CONFIGURATION") || true

  if [ -z "$ARM64_BINARY" ] || [ -z "$X86_64_BINARY" ]; then
    echo "Error: Could not find both architecture binaries"
    echo "ARM64: $ARM64_BINARY"
    echo "X86_64: $X86_64_BINARY"
    find "$SCRIPT_DIR/.build" -name "AgentFSKitExtension" -type f 2>/dev/null || echo "No binaries found"
    exit 1
  fi

  echo "Creating universal Swift binary with lipo..."
  echo "  ARM64: $ARM64_BINARY"
  echo "  X86_64: $X86_64_BINARY"
  lipo -create "$ARM64_BINARY" "$X86_64_BINARY" \
    -output "$SCRIPT_DIR/AgentFSKitExtension.appex/Contents/MacOS/AgentFSKitExtension"
else
  # Single architecture
  BINARY_PATH=""
  if [ -f "$SCRIPT_DIR/.build/arm64-apple-macosx/$CONFIGURATION/AgentFSKitExtension" ]; then
    BINARY_PATH="$SCRIPT_DIR/.build/arm64-apple-macosx/$CONFIGURATION/AgentFSKitExtension"
  elif [ -f "$SCRIPT_DIR/.build/x86_64-apple-macosx/$CONFIGURATION/AgentFSKitExtension" ]; then
    BINARY_PATH="$SCRIPT_DIR/.build/x86_64-apple-macosx/$CONFIGURATION/AgentFSKitExtension"
  elif [ -f "$SCRIPT_DIR/.build/apple/Products/$CONFIGURATION/AgentFSKitExtension" ]; then
    BINARY_PATH="$SCRIPT_DIR/.build/apple/Products/$CONFIGURATION/AgentFSKitExtension"
  elif [ -f "$SCRIPT_DIR/.build/apple/Products/Release/AgentFSKitExtension" ] && [ "$CONFIGURATION" = "release" ]; then
    BINARY_PATH="$SCRIPT_DIR/.build/apple/Products/Release/AgentFSKitExtension"
  elif [ -f "$SCRIPT_DIR/.build/apple/Products/Debug/AgentFSKitExtension" ] && [ "$CONFIGURATION" = "debug" ]; then
    BINARY_PATH="$SCRIPT_DIR/.build/apple/Products/Debug/AgentFSKitExtension"
  else
    echo "Error: Could not find AgentFSKitExtension binary in $CONFIGURATION configuration"
    find "$SCRIPT_DIR/.build" -name "AgentFSKitExtension" -type f -executable 2>/dev/null || echo "No executable found"
    exit 1
  fi

  echo "Found binary at: $BINARY_PATH"
  cp "$BINARY_PATH" "$SCRIPT_DIR/AgentFSKitExtension.appex/Contents/MacOS/"
fi

# Copy Info.plist from the source tree and resolve Xcode build variables.
# The source plist uses $(VARIABLE) placeholders that Xcode resolves at build
# time. Since we build with SwiftPM, we resolve them here.
sed -e 's/$(DEVELOPMENT_LANGUAGE)/en/g' \
  -e 's/$(EXECUTABLE_NAME)/AgentFSKitExtension/g' \
  -e 's/$(PRODUCT_NAME)/AgentFSKitExtension/g' \
  -e 's/$(PRODUCT_MODULE_NAME)/AgentFSKitExtension/g' \
  "$SCRIPT_DIR/AgentFSKitExtension/Info.plist" \
  >"$SCRIPT_DIR/AgentFSKitExtension.appex/Contents/Info.plist"

echo "Extension build complete. Bundle created at: $SCRIPT_DIR/AgentFSKitExtension.appex"
