#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 — idempotent tear-down of the harness cluster.
# Safe to run when nothing is up.

set -euo pipefail

PROJECT="${AH_SC15_INCUS_PROJECT:-ah-sc15}"

if ! command -v incus >/dev/null 2>&1; then
  echo "[sc15:cleanup] incus not on PATH; nothing to do." >&2
  exit 0
fi

export INCUS_PROJECT="$PROJECT"

instances=(
  ah-host
  ah-executor-1
  ah-executor-2
  k3s-control-plane
  k3s-worker-1
  k3s-worker-2
  nomad-server
  nomad-client-1
  nomad-client-2
  mock-cloud
)

for inst in "${instances[@]}"; do
  if incus info "$inst" >/dev/null 2>&1; then
    echo "[sc15:cleanup] removing $inst" >&2
    incus delete "$inst" --force >/dev/null 2>&1 || true
  fi
done

# Project + profiles stay (cheap; speeds up the next run).
echo "[sc15:cleanup] done." >&2
