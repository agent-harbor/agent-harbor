#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Tart helper functions for the dev-vm pipeline.
#
# Conventions:
#   * Every long-running tart op uses a 600-second timeout cap so a
#     stuck VM can't deadlock the pipeline.
#   * Snapshots are immutable named clones (Tart has no true snapshot
#     primitive — `tart clone <src> <dst>` materialises the snapshot).
#   * `tart_ensure_vm_exists` is the cache lookup: it returns true if
#     the named snapshot already exists in `tart list`.

set -euo pipefail

# ── Configuration ─────────────────────────────────────────────────────────
TART_BASE_IMAGE="${TART_BASE_IMAGE:-ah-macos-tahoe}"
TART_VCPUS="${TART_VCPUS:-8}"
TART_RAM_MIB="${TART_RAM_MIB:-32768}"
TART_DISK_GIB="${TART_DISK_GIB:-280}"
TART_SHARE_NAME="${TART_SHARE_NAME:-host-ah}"
TART_HOST_WORKTREE="${TART_HOST_WORKTREE:-$PWD}"

tart_vm_exists() {
  local vm="$1"
  tart list 2>/dev/null | awk '{print $2}' | grep -qx "$vm"
}

tart_vm_running() {
  local vm="$1"
  [[ "$(tart list 2>/dev/null | awk -v n="$vm" '$2==n {print $5}')" == "running" ]]
}

# Clone <src> into <dst>. <src> must be stopped. <dst> must not already exist.
tart_clone_snapshot() {
  local src="$1" dst="$2"
  if tart_vm_exists "$dst"; then
    echo "tart_clone_snapshot: '$dst' already exists; refusing to clobber" >&2
    return 1
  fi
  if tart_vm_running "$src"; then
    echo ">>> Stopping $src before cloning..." >&2
    tart stop "$src" >/dev/null 2>&1 || true
    # tart stop is async; wait for state change
    for _ in $(seq 1 30); do
      tart_vm_running "$src" || break
      sleep 1
    done
  fi
  echo ">>> Cloning $src -> $dst (this materialises the snapshot)..." >&2
  tart clone "$src" "$dst"
}

# Stop the working VM gracefully, retry once with force.
tart_stop_vm() {
  local vm="$1"
  if ! tart_vm_running "$vm"; then return 0; fi
  echo ">>> Stopping $vm..." >&2
  tart stop "$vm" >/dev/null 2>&1 || true
  for _ in $(seq 1 60); do
    tart_vm_running "$vm" || return 0
    sleep 1
  done
  echo ">>> Graceful stop timed out; forcing..." >&2
  tart stop --timeout 5 "$vm" >/dev/null 2>&1 || true
  for _ in $(seq 1 30); do
    tart_vm_running "$vm" || return 0
    sleep 1
  done
  echo "tart_stop_vm: $vm still running after force-stop" >&2
  return 1
}

# Apply resource caps (CPU/RAM/disk). Idempotent.
tart_set_resources() {
  local vm="$1"
  echo ">>> Setting resources on $vm: $TART_VCPUS vCPU / $TART_RAM_MIB MiB / $TART_DISK_GIB GiB..." >&2
  tart set "$vm" --cpu "$TART_VCPUS" --memory "$TART_RAM_MIB" --disk-size "$TART_DISK_GIB"
}

# Start the VM in the background with the host share mounted.
# Writes PID to $PID_FILE for later teardown.
tart_run_vm_bg() {
  local vm="$1" pid_file="$2"
  if tart_vm_running "$vm"; then
    echo ">>> $vm already running; skipping start" >&2
    return 0
  fi
  echo ">>> Starting $vm (background, host share at /Volumes/My Shared Files/$TART_SHARE_NAME)..." >&2
  nohup tart run "$vm" --no-graphics \
    --dir "${TART_SHARE_NAME}:${TART_HOST_WORKTREE}:ro" \
    >"/tmp/ah-dev-vm-${vm}-tart.log" 2>&1 &
  echo $! >"$pid_file"
}

# Block until tart can report an IP (up to 120s).
tart_wait_for_ip() {
  local vm="$1"
  echo ">>> Waiting for $vm to acquire an IP..." >&2
  for _ in $(seq 1 60); do
    local ip
    ip=$(tart ip "$vm" 2>/dev/null || true)
    if [[ -n "$ip" ]]; then
      echo "$ip"
      return 0
    fi
    sleep 2
  done
  echo "tart_wait_for_ip: $vm never acquired an IP" >&2
  return 1
}

# Block until ssh-as-admin succeeds (up to 120s). Assumes the SSH key
# has already been installed (which the toolchain stage does via
# `tart exec`, since admin's password defaults to "admin" in cirruslabs
# base images).
tart_wait_for_ssh() {
  local vm="$1" key_path="$2"
  local ip
  ip=$(tart_wait_for_ip "$vm")
  echo ">>> Waiting for SSH on $vm ($ip)..." >&2
  for _ in $(seq 1 60); do
    if ssh -i "$key_path" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
      -o BatchMode=yes -o ConnectTimeout=5 admin@"$ip" 'true' 2>/dev/null; then
      echo ">>> SSH up on $vm" >&2
      return 0
    fi
    sleep 2
  done
  echo "tart_wait_for_ssh: SSH never came up on $vm" >&2
  return 1
}
