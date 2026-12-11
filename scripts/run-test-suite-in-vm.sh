#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# run-test-suite-in-vm.sh — Execute the workspace test suite inside a
# pre-provisioned Tart VM so the linker peak (~3.9 GB resident per
# ld.mold) cannot OOM-kill the host.
#
# WHY THIS EXISTS
# ---------------
# Running `cargo nextest run --workspace` on the host has been
# intermittently bringing down macOS Apple-Silicon dev machines. Root
# cause: cargo parallel-links several test binaries simultaneously
# (ah-tui in particular), each linker process tops out near ~3.9 GiB
# resident, and 6-8 concurrent links exhaust host RAM. The kernel OOM
# killer then takes down whatever it can find — usually the WindowServer
# / SSH agent / user shell — and the box wedges.
#
# Containing the run inside a guest VM provides hard memory + CPU
# isolation: the guest can OOM, swap, or crash without affecting the
# host. Host responsiveness during a full VM-side run measured at ~1.5×
# baseline latency (probe latency 0.06s → 0.09s max), versus complete
# multi-minute freezes on direct host execution.
#
# REQUIREMENTS (one-time setup on the host)
# -----------------------------------------
# 1. Tart installed (https://tart.run/).
# 2. A pre-provisioned Tart VM (see `nix/vm-recipes/ah-test-guest/` for
#    the long-term NixOS recipe). The interim Ubuntu image we currently
#    use should have:
#      • 32 GiB RAM, 240 GiB disk, 8 GiB swap.
#      • Rust toolchain (rustup, cargo, cargo-nextest).
#      • mold linker on PATH (`mold --version`).
#      • libraries from nix/devshell.nix Linux branch (libgtk-3-dev,
#        fontconfig, …).
#      • A passwordless SSH key authorised for the build account.
# 3. An SSH key whose public half is in the VM's ~agent/.ssh/authorized_keys.
#
# Override the defaults via env if your VM is named differently:
#   AH_VM_NAME   — Tart VM name        (default: ah-test-runner)
#   AH_VM_USER   — guest username      (default: admin)
#   AH_VM_KEY    — host-side SSH key   (default: ~/.ssh/ah-test-vm)
#   AH_VM_DEST   — guest worktree path (default: /home/<user>/agent-harbor)
#   AH_VM_SKIP_PREP=1  — bypass the prereq prep step (FUSE config,
#                        helper builds, snapshots daemon restart) when
#                        iterating against an already-prepared guest.
#
# USAGE
# -----
#   ./scripts/run-test-suite-in-vm.sh                   # default profile
#   ./scripts/run-test-suite-in-vm.sh --profile single  # serial profile
#   ./scripts/run-test-suite-in-vm.sh -p ah-tui -- --no-fail-fast
#
# All args are forwarded to `cargo nextest run` (after `--`) so callers
# can scope the run. Output streams live to stdout AND is captured to
# `target/vm-tests/<timestamp>.log`. Exit code mirrors nextest's.
#
# PREP STEP
# ---------
# Before each run the script (unless AH_VM_SKIP_PREP=1) ensures:
#   1. /etc/fuse.conf has user_allow_other  (FUSE mounts with allow_other)
#   2. All workspace test binaries are pre-built (so individual tests
#      do not panic with "Test helper binary not found").
#   3. Test filesystems (Btrfs loop + AgentHarborFS FUSE) recreated.
#   4. ah-fs-snapshots-daemon (re)started and FUSE auto-mounted.
# This mirrors the Linux portion of `just clean-restart-ah-fs-snapshots-
# daemon` + `just build-rust-test-binaries`. Without it ~half the
# workspace fails with daemon-not-running / missing-helper errors that
# are NOT real test failures.

set -euo pipefail

AH_VM_NAME="${AH_VM_NAME:-ah-test-runner}"
AH_VM_USER="${AH_VM_USER:-admin}"
AH_VM_KEY="${AH_VM_KEY:-$HOME/.ssh/ah-test-vm}"
AH_VM_DEST="${AH_VM_DEST:-/home/${AH_VM_USER}/agent-harbor}"

if ! command -v tart >/dev/null 2>&1; then
  echo "error: tart not on PATH. Install Tart from https://tart.run/" >&2
  exit 127
fi

if ! tart list 2>/dev/null | awk '{print $2}' | grep -qx "$AH_VM_NAME"; then
  echo "error: Tart VM '$AH_VM_NAME' does not exist." >&2
  echo "       Build it from nix/vm-recipes/ah-test-guest/ or set AH_VM_NAME." >&2
  exit 1
fi

# Start the VM if it isn't already running. Tart starts return non-zero
# if the VM is already up, so check state first.
vm_state="$(tart list 2>/dev/null | awk -v n="$AH_VM_NAME" '$2==n {print $5}')"
if [[ "$vm_state" != "running" ]]; then
  echo ">>> Starting Tart VM '$AH_VM_NAME' (background)..."
  tart run --no-graphics "$AH_VM_NAME" >/dev/null 2>&1 &
  # Tart needs a moment for DHCP to assign the IP.
  for _ in $(seq 1 60); do
    if tart ip "$AH_VM_NAME" 2>/dev/null | grep -qE '^[0-9]'; then
      break
    fi
    sleep 1
  done
fi

VM_IP="$(tart ip "$AH_VM_NAME" 2>/dev/null || true)"
if [[ -z "$VM_IP" ]]; then
  echo "error: could not determine VM IP for '$AH_VM_NAME'." >&2
  exit 1
fi
echo ">>> VM '$AH_VM_NAME' is up at $VM_IP"

SSH=(ssh -i "$AH_VM_KEY"
  -o StrictHostKeyChecking=no
  -o UserKnownHostsFile=/dev/null
  -o BatchMode=yes
  -o ServerAliveInterval=30)

# Wait for SSH to accept connections.
for _ in $(seq 1 60); do
  if "${SSH[@]}" "${AH_VM_USER}@${VM_IP}" 'true' 2>/dev/null; then
    break
  fi
  sleep 1
done
if ! "${SSH[@]}" "${AH_VM_USER}@${VM_IP}" 'true' 2>/dev/null; then
  echo "error: SSH to ${AH_VM_USER}@${VM_IP} did not come up." >&2
  exit 1
fi

# Sync the current worktree into the VM. --delete to avoid drift,
# excluding heavy/derived directories that the guest can rebuild.
HOST_WT="$(git rev-parse --show-toplevel)"
echo ">>> Syncing $HOST_WT -> ${AH_VM_USER}@${VM_IP}:${AH_VM_DEST}"
rsync -a --delete \
  --exclude '/target/' \
  --exclude '/.git/' \
  --exclude '/result' \
  --exclude '/result-*' \
  --exclude '/node_modules/' \
  --exclude '/.direnv/' \
  -e "ssh -i $AH_VM_KEY -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o BatchMode=yes" \
  "$HOST_WT/" "${AH_VM_USER}@${VM_IP}:${AH_VM_DEST}/"

# ── Test-suite prerequisites (idempotent; matches `just
# clean-restart-ah-fs-snapshots-daemon` semantics on Linux) ───────────
# Without these, ~half of the workspace tests fail with daemon-not-running
# or missing-helper-binary errors — not actual bugs. Set
# AH_VM_SKIP_PREP=1 to bypass if you've already prepared the guest by
# hand (e.g. during iterative debugging where re-building helpers each
# run is wasted time).
if [[ "${AH_VM_SKIP_PREP:-0}" != "1" ]]; then
  echo ">>> Preparing test prerequisites in guest..."
  "${SSH[@]}" "${AH_VM_USER}@${VM_IP}" "bash -lc 'set -euo pipefail
    cd ${AH_VM_DEST}
    # FUSE: many tests mount with allow_other, which requires
    # user_allow_other in /etc/fuse.conf (off by default on Ubuntu).
    if ! grep -qE \"^user_allow_other\" /etc/fuse.conf 2>/dev/null; then
      echo \"user_allow_other\" | sudo tee -a /etc/fuse.conf >/dev/null
    fi
    # Build all test-helper binaries (agentharborfs-e2e-test-helper, sbx-helper,
    # shim libraries, etc.) ahead of the cargo nextest run so individual
    # tests do not panic with \"Test helper binary not found\".
    RUSTFLAGS=\"-C link-arg=-fuse-ld=mold\" \
      CARGO_PROFILE_DEV_DEBUG=line-tables-only \
      cargo build --tests --workspace --jobs 2 -q
    # Stop any prior daemon + cleanup orphan FUSE mounts before recreating
    # the test filesystems (mirrors clean-restart-ah-fs-snapshots-daemon).
    # Only the daemon and children this worktree recorded are stopped; the
    # sweep fails (and so does the prep) if an unrecorded daemon for this
    # worktree is still running, instead of killing it by name.
    bash scripts/stop-ah-fs-snapshots-daemon.sh || true
    bash scripts/kill-worktree-ah-fs-snapshots-daemons.sh
    bash scripts/cleanup-test-filesystems.sh 2>/dev/null || true
    bash scripts/create-test-filesystems.sh
    bash scripts/start-ah-fs-snapshots-daemon.sh --no-build
  '"
fi

# Forward args. Profile defaults to default (90m global) for full runs;
# pass --profile single explicitly if you want serial execution.
NEXTEST_ARGS=("$@")
if [[ ${#NEXTEST_ARGS[@]} -eq 0 ]]; then
  NEXTEST_ARGS=(--no-fail-fast --status-level=fail)
fi
QUOTED=$(printf '%q ' "${NEXTEST_ARGS[@]}")

LOG_DIR="$HOST_WT/target/vm-tests"
mkdir -p "$LOG_DIR"
TS="$(date +%Y%m%d-%H%M%S)"
LOG="$LOG_DIR/$TS.log"
echo ">>> Streaming output to $LOG"

# Run inside `bash -lc` so rustup-installed cargo/rustc are on PATH.
# AH_TEST_RESOURCE_GUARD=1 instead of scripts/run-test-suite.sh: the guest is a
# dedicated, single-tenant VM, so the isolation the runner provides (per-worktree
# tmux socket, the RunQuota lease on a shared host) is supplied by the VM
# boundary itself: no other worktree runs tests in it, and an OOM or a full
# disk stays inside the guest.
# Force unbuffered stdout via `stdbuf -oL` so the host-side log stays
# current (block-buffered stdout was a problem during early runs).
"${SSH[@]}" "${AH_VM_USER}@${VM_IP}" \
  "bash -lc 'cd ${AH_VM_DEST} && \
    RUSTFLAGS=\"-C link-arg=-fuse-ld=mold\" \
    CARGO_PROFILE_DEV_DEBUG=line-tables-only \
    AH_TEST_RESOURCE_GUARD=1 \
    stdbuf -oL cargo nextest run --workspace ${QUOTED}'" \
  2>&1 | tee "$LOG"
exit_code="${PIPESTATUS[0]}"

echo ">>> Done. Exit code: $exit_code. Log: $LOG"
exit "$exit_code"
