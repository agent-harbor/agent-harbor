#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M25: verify that the lightweight Linux packages in dist/ carry no /nix/store
# dependencies (so they run on stock distros). Nix-bundler packages (named
# *-nix* or versioned 1.0/1.0-1) intentionally contain the closure and are
# excluded. Delegates per-file to verify-package-deps.sh.
set -euo pipefail

failed=0

check() {
  local pkg="$1"
  [[ -f "$pkg" ]] || return 0
  echo "Checking: $(basename "$pkg")"
  if ! ./scripts/verify-package-deps.sh "$pkg"; then
    failed=1
  fi
  echo ""
}

echo "Verifying lightweight packages have no /nix/store dependencies..."
echo ""

for pkg in dist/*.deb; do
  [[ "$pkg" == *"_1.0_"* || "$pkg" == *"-nix"* ]] && continue
  check "$pkg"
done
for pkg in dist/*.rpm; do
  [[ "$pkg" == *"-1.0-1."* || "$pkg" == *"-nix"* ]] && continue
  check "$pkg"
done
for pkg in dist/*.apk; do
  check "$pkg"
done
for pkg in dist/*.pkg.tar.zst; do
  check "$pkg"
done

if [[ "$failed" -eq 1 ]]; then
  echo ""
  echo "ERROR: One or more packages have /nix/store dependencies!"
  echo "These packages will not work on end-user systems without Nix."
  exit 1
fi

echo "All lightweight packages verified - no /nix/store dependencies found."
