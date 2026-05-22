#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail
root_dir="$(cd "$(dirname "$0")/.." && pwd)"

INSTALL_NIX="${root_dir}/tests/nix-install-test/install.nix"
for param in x86_64_linux_path aarch64_linux_path x86_64_darwin_path aarch64_darwin_path; do
  sed -i -E "s|, ${param} \? (\"[^\"]*\"|null)|, ${param} ? null|" "$INSTALL_NIX"
done
echo "Reset all store paths to null in $INSTALL_NIX"
git diff --no-color "$INSTALL_NIX" 2>/dev/null || true
