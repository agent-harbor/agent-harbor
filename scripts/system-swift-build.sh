#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Run `swift build` (or `swift test`) against a SELF-CONSISTENT system Apple
# toolchain, from inside the Nix devshell.
#
# WHY THIS EXISTS
# ---------------
# The Nix devshell exports DEVELOPER_DIR/SDKROOT pointing at the Nix `apple-sdk`
# and puts a Nix `swift` on PATH, so cargo builds reproducibly. SwiftPM, however,
# must build against a self-consistent Apple toolchain: the Swift compiler and
# the SDK it links have to come from the same release. Mixing them fails with
#
#   error: failed to build module 'Swift'; this SDK is not supported by the
#   compiler (the SDK is built with 'Apple Swift version X', while this compiler
#   is 'Apple Swift version Y'). Please select a toolchain which matches the SDK.
#
# Merely unsetting SDKROOT is NOT enough — the Nix `swift` driver on PATH
# re-injects the Nix SDK even while dispatching to the system swiftc via
# DEVELOPER_DIR. So pin the WHOLE toolchain to the system Xcode/CommandLineTools
# for these invocations only; cargo steps keep the Nix SDK.
#
# CRITICAL: `xcode-select -p` ECHOES $DEVELOPER_DIR when that variable is set, and
# the devshell exports DEVELOPER_DIR=<nix apple-sdk>. A plain `xcode-select -p`
# therefore returns the NIX path, not the real system selection — which is
# exactly how the Nix SDK keeps getting linked. Query it with DEVELOPER_DIR and
# SDKROOT UNSET, and reject any /nix/store answer as a belt-and-braces guard.
#
# This logic originated inline in
# adapters/macos/xcode/AgentHarborFSKitExtension/build.sh, which had it right while the
# `build-fskit-test-host*` just recipes called a bare `swift build` and failed.
# Keep it in ONE place so the two cannot drift apart again.
#
# USAGE
#   scripts/system-swift-build.sh [--test] <package-dir> [swift args...]
# e.g.
#   scripts/system-swift-build.sh apps/macos/AgentHarbor --configuration release
#   scripts/system-swift-build.sh --test adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSOpenRecords
#
# --test runs `swift test` instead of `swift build`, on the same toolchain: a
# package's tests compile against the same compiler/SDK pair as its build.

set -euo pipefail

if [ "$(uname -s)" != "Darwin" ]; then
  echo "system-swift-build.sh: macOS only (host is $(uname -s))" >&2
  exit 1
fi

SWIFT_SUBCOMMAND=build
if [ "${1:-}" = "--test" ]; then
  SWIFT_SUBCOMMAND=test
  shift
fi

if [ $# -lt 1 ]; then
  echo "usage: $0 [--test] <package-dir> [swift args...]" >&2
  exit 2
fi

PACKAGE_DIR="$1"
shift

# The resolution itself (including the xcode-select/$DEVELOPER_DIR trap above)
# lives in scripts/lib/system-xcode.sh, so this script and dev-bin/xcodebuild —
# which needs the stricter "a developer dir that really has xcodebuild" variant
# of the same question — cannot drift apart.
# shellcheck source=lib/system-xcode.sh
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)/lib/system-xcode.sh"

SYSTEM_DEVELOPER_DIR="$(ah_system_developer_dir || true)"
[ -n "$SYSTEM_DEVELOPER_DIR" ] || SYSTEM_DEVELOPER_DIR="/Library/Developer/CommandLineTools"

SYSTEM_SDKROOT="$(env -u DEVELOPER_DIR -u SDKROOT DEVELOPER_DIR="$SYSTEM_DEVELOPER_DIR" \
  /usr/bin/xcrun --sdk macosx --show-sdk-path 2>/dev/null || true)"
case "$SYSTEM_SDKROOT" in
/nix/store/*) SYSTEM_SDKROOT="" ;;
esac

echo "system-swift-build: DEVELOPER_DIR=$SYSTEM_DEVELOPER_DIR SDKROOT=${SYSTEM_SDKROOT:-<unset>}"

cd "$PACKAGE_DIR"

# Always neutralize the leaked Nix env: pin DEVELOPER_DIR to the resolved system
# toolchain, and either set the matching system SDK or unset SDKROOT so the system
# toolchain self-resolves. The Nix SDK never reaches swift.
if [ -n "$SYSTEM_SDKROOT" ]; then
  exec env DEVELOPER_DIR="$SYSTEM_DEVELOPER_DIR" SDKROOT="$SYSTEM_SDKROOT" \
    /usr/bin/swift "$SWIFT_SUBCOMMAND" "$@"
else
  exec env -u SDKROOT DEVELOPER_DIR="$SYSTEM_DEVELOPER_DIR" \
    /usr/bin/swift "$SWIFT_SUBCOMMAND" "$@"
fi
