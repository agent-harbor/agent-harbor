#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Stage 3 — Starting point.
#
# Per-commit (or per-dirty-state) workspace build. Re-runs after every
# code change. Should be cheap thanks to the warm Stage 2 cargo cache.
#
# Modes:
#   --clean             check out HEAD's commit, ignore uncommitted
#   --dirty (default)   rsync uncommitted changes from host share
#
# Invoked with: WORK_VM, IP, MODE.

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/vm-exec.sh
source "$SCRIPT_DIR/lib/vm-exec.sh"

WORK_VM="${1:?usage: stage3-starting-point.sh <vm-name> <ip> <clean|dirty>}"
IP="${2:?usage: stage3-starting-point.sh <vm-name> <ip> <clean|dirty>}"
MODE="${3:-dirty}"

SHARE_NAME="${TART_SHARE_NAME:-host-ah}"
TARGET_REF="${AH_DEV_VM_REF:-HEAD}"

echo "==> Stage 3 (starting point, mode=$MODE, ref=$TARGET_REF) on $WORK_VM @ $IP" >&2

# ── 3.1 Get the latest source into the VM ───────────────────────────────
if [[ "$MODE" == "clean" ]]; then
  vm_ssh "$IP" "cd \$HOME/agent-harbor
    git fetch '/Volumes/My Shared Files/$SHARE_NAME' 2>&1 | tail -3
    git reset --hard FETCH_HEAD
    # Re-init platform submodule against the share (in case the pin moved)
    git -c protocol.file.allow=always submodule update --init --recursive platform 2>&1 | tail -3"
else
  # Dirty: rsync the worktree from the share, preserving uncommitted
  # files. Skip target/ (rebuilt in-VM) and the .git directory (we
  # want to keep the VM's own .git so submodule refs aren't churned).
  # The share IS the host worktree, so we can rsync from it directly.
  vm_ssh "$IP" "rsync -a --delete \
      --exclude '/target/' \
      --exclude '/.git/' \
      --exclude '/node_modules/' \
      --exclude '/.direnv/' \
      --exclude '/result' --exclude '/result-*' \
      --exclude '/platform/' \
      '/Volumes/My Shared Files/$SHARE_NAME/' \
      \$HOME/agent-harbor/"
fi

# ── 3.2 Build workspace ─────────────────────────────────────────────────
echo ">>> Building workspace (cargo build --workspace --tests)..." >&2
vm_run_resilient "$IP" "stage3-cargo-build" \
  "cd \$HOME/agent-harbor && \
   source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh && \
   STUBS=\$(nix build --no-link --print-out-paths nixpkgs#macfuse-stubs) && \
   nix develop --command bash -c 'export PKG_CONFIG_PATH_FOR_TARGET=\$STUBS/lib/pkgconfig:\$PKG_CONFIG_PATH_FOR_TARGET; export CARGO_INCREMENTAL=0; cargo build --workspace --tests --jobs 4'"

# ── 3.3 Verification ────────────────────────────────────────────────────
echo ">>> Stage 3 verification..." >&2
vm_ssh "$IP" "cd \$HOME/agent-harbor && \
  source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh && \
  nix develop --command bash -c 'cargo check --workspace --quiet' && echo Stage_3_verification_PASSED" |
  tail -5
echo "==> Stage 3 done." >&2
