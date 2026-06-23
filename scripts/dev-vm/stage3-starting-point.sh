#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Stage 3 — Starting point.
#
# Per-commit workspace build. Re-runs after every code change. Should
# be cheap thanks to the warm Stage 2 cargo cache.
#
# Modes:
#   --clean (default)   check out HEAD's commit, ignore uncommitted
#   --dirty             use an already-applied ah-workspace-delta state
#
# Invoked with: WORK_VM, IP, MODE.

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/vm-exec.sh
source "$SCRIPT_DIR/lib/vm-exec.sh"

WORK_VM="${1:?usage: stage3-starting-point.sh <vm-name> <ip> <clean|dirty>}"
IP="${2:?usage: stage3-starting-point.sh <vm-name> <ip> <clean|dirty>}"
MODE="${3:-clean}"

SHARE_NAME="${TART_SHARE_NAME:-host-ah}"
TARGET_REF="${AH_DEV_VM_REF:-HEAD}"
BUILD_COMMAND="${AH_STARTING_POINT_BUILD_COMMAND:-cargo check --workspace --all-targets --locked}"
VERIFY_COMMAND="${AH_STARTING_POINT_VERIFY_COMMAND:-cargo check --workspace --quiet}"

echo "==> Stage 3 (starting point, mode=$MODE, ref=$TARGET_REF) on $WORK_VM @ $IP" >&2

# ── 3.1 Get the latest source into the VM ───────────────────────────────
if [[ "$MODE" == "clean" ]]; then
  vm_ssh "$IP" "cd \$HOME/agent-harbor
    git fetch '/Volumes/My Shared Files/$SHARE_NAME' 2>&1 | tail -3
    git reset --hard FETCH_HEAD
    # Re-init platform submodule against the share (in case the pin moved)
    git -c protocol.file.allow=always submodule update --init --recursive platform 2>&1 | tail -3"
elif [[ "$MODE" == "dirty" ]]; then
  if [[ "${AH_WORKSPACE_DELTA_APPLIED:-0}" != "1" ]]; then
    cat >&2 <<'ERR'
FAIL: dirty VM starting points must be materialized with ah-workspace-delta.
      This legacy Tart stage intentionally refuses to copy the host share
      into the guest workspace. Apply the delta inside the VM first, then
      rerun with AH_WORKSPACE_DELTA_APPLIED=1.
ERR
    exit 4
  fi
  vm_ssh "$IP" "cd \$HOME/agent-harbor && git status --short || true"
else
  echo "FAIL: unknown mode '$MODE' (expected clean|dirty)" >&2
  exit 3
fi

# ── 3.2 Warm workspace ──────────────────────────────────────────────────
echo ">>> Warming workspace ($BUILD_COMMAND)..." >&2
quoted_build_command="$(printf '%q' "$BUILD_COMMAND")"
vm_run_resilient "$IP" "stage3-starting-point-build-command" \
  "cd \$HOME/agent-harbor && \
   source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh && \
   export STUBS=\$(nix build --no-link --print-out-paths nixpkgs#macfuse-stubs) && \
   AH_STARTING_POINT_BUILD_COMMAND=$quoted_build_command \
   nix develop --command bash -lc 'export PKG_CONFIG_PATH_FOR_TARGET=\"\$STUBS/lib/pkgconfig:\${PKG_CONFIG_PATH_FOR_TARGET:-}\"; export CARGO_INCREMENTAL=\"\${AH_STARTING_POINT_CARGO_INCREMENTAL:-0}\"; eval \"\$AH_STARTING_POINT_BUILD_COMMAND\"'"

# ── 3.3 Verification ────────────────────────────────────────────────────
echo ">>> Stage 3 verification..." >&2
quoted_verify_command="$(printf '%q' "$VERIFY_COMMAND")"
vm_ssh "$IP" "cd \$HOME/agent-harbor && \
  source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh && \
  AH_STARTING_POINT_VERIFY_COMMAND=$quoted_verify_command \
  nix develop --command bash -lc 'eval \"\$AH_STARTING_POINT_VERIFY_COMMAND\"' && echo Stage_3_verification_PASSED" |
  tail -5
echo "==> Stage 3 done." >&2
