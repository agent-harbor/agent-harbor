#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11 sanity probe — runs as the final RUN step of the recipe-driven
# build of `agent-harbor-nix-base`. The Dockerfile alongside this
# script does the heavy lifting; the probe just asserts that the
# resulting image is what we expect.

set -euo pipefail

echo "==> probe: agent-harbor-nix-base"

# Nix must be on PATH for the vscode user.
if ! command -v nix >/dev/null 2>&1; then
  echo "FAIL: nix not on PATH (looked at: ${PATH})"
  exit 1
fi
echo "    nix: $(command -v nix) ($(nix --version 2>&1 | head -1))"

# nix.conf must enable flakes.
if ! grep -q "experimental-features.*flakes" "$HOME/.config/nix/nix.conf"; then
  echo "FAIL: nix.conf missing 'experimental-features = ... flakes'"
  exit 1
fi
echo "    nix.conf: flakes enabled"

# Helper scripts must exist.
for util in setup-nix-substituters sync-cargo-caches efficient-copy; do
  if [[ ! -x "$HOME/.local/bin/$util" ]]; then
    echo "FAIL: $util missing from \$HOME/.local/bin"
    exit 1
  fi
done
echo "    helper scripts: setup-nix-substituters, sync-cargo-caches, efficient-copy"

# Entry point shim must be in place.
if [[ ! -x /usr/local/bin/ah-container-entrypoint.sh ]]; then
  echo "FAIL: /usr/local/bin/ah-container-entrypoint.sh missing"
  exit 1
fi
echo "    entrypoint shim: /usr/local/bin/ah-container-entrypoint.sh"

# tini must be available for PID-1 supervisor wrapping.
if ! command -v tini >/dev/null 2>&1; then
  echo "FAIL: tini missing"
  exit 1
fi
echo "    tini: $(command -v tini)"

echo "==> probe: PASS"
