#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Updates the Homebrew formula with the correct version and SHA-256 checksums
# from the release artifacts.
#
# Usage:
#   ./scripts/update-homebrew-formula.sh <version> <arm64-sha256> <x86_64-sha256>
#
# Example:
#   ./scripts/update-homebrew-formula.sh 1.0.0 abc123... def456...
#
# This script is called by the release pipeline after building artifacts.

set -euo pipefail

if [ $# -lt 3 ]; then
  echo "Usage: $0 <version> <arm64-sha256> <x86_64-sha256>" >&2
  exit 1
fi

VERSION="$1"
SHA256_ARM64="$2"
SHA256_X86_64="$3"

FORMULA="packaging/homebrew/agent-harbor.rb"

if [ ! -f "$FORMULA" ]; then
  echo "Error: Formula not found at $FORMULA" >&2
  exit 1
fi

# Update version
sed -i '' "s/version \".*\"/version \"${VERSION}\"/" "$FORMULA"

# Update the main url placeholder
sed -i '' "s|url \"https://github.com/blocksense-network/agent-harbor/releases/download/v[^\"]*\"|url \"https://github.com/blocksense-network/agent-harbor/releases/download/v${VERSION}/ah-macos-arm64.tar.gz\"|" "$FORMULA"

# Update the placeholder sha256
sed -i '' "s/sha256 \"[0-9a-f]\{64\}\"/sha256 \"${SHA256_ARM64}\"/" "$FORMULA"

echo "Formula updated: version=${VERSION}"
echo "  arm64 sha256: ${SHA256_ARM64}"
echo "  x86_64 sha256: ${SHA256_X86_64}"
