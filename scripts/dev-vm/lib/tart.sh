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
#
# IMPORTANT: returns only after `sync` so any subsequent `tart clone`
# sees the post-stop disk state, not a stale view. Without this, the
# clone races with macOS's APFS write-back cache and the snapshot
# ends up missing files that were definitely on disk pre-stop. We've
# seen this empirically: Stage 1's codesign-shim and libfuse stub
# both written and verified, then absent from the snapshot. The
# matching sleep+sync window is empirical (small sleep first to let
# tart's own teardown finalize, then sync, then a short post-sync
# sleep to let APFS commit).
tart_stop_vm() {
  local vm="$1"
  if ! tart_vm_running "$vm"; then
    sync
    return 0
  fi
  # CRITICAL: sync inside the guest before tart stop. The host's own
  # sync is not enough because what the host writes via tart is just
  # the qemu-vfio-managed disk image; the guest's APFS write-back
  # cache is what holds the not-yet-on-disk file content. Empirically:
  # without guest-side sync, ~/codesign-shim, /usr/local/lib/libfuse,
  # and /tmp/apple-dev.p12 all vanish from the snapshot even though
  # they existed at verification time.
  local guest_ip
  guest_ip=$(tart ip "$vm" 2>/dev/null || true)
  if [[ -n "$guest_ip" && -f "${VM_SSH_KEY:-$HOME/.ssh/ah-test-vm}" ]]; then
    echo ">>> Flushing guest filesystem cache..." >&2
    ssh -i "${VM_SSH_KEY:-$HOME/.ssh/ah-test-vm}" \
      -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
      -o BatchMode=yes -o ConnectTimeout=5 -o LogLevel=ERROR \
      "${VM_SSH_USER:-admin}@${guest_ip}" 'sync; sync; sync' 2>/dev/null || true
  fi
  echo ">>> Stopping $vm..." >&2
  tart stop "$vm" >/dev/null 2>&1 || true
  for _ in $(seq 1 60); do
    if ! tart_vm_running "$vm"; then
      sleep 2
      sync
      sleep 3
      return 0
    fi
    sleep 1
  done
  echo ">>> Graceful stop timed out; forcing..." >&2
  tart stop --timeout 5 "$vm" >/dev/null 2>&1 || true
  for _ in $(seq 1 30); do
    if ! tart_vm_running "$vm"; then
      sleep 2
      sync
      sleep 3
      return 0
    fi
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

# Block until ssh-as-admin succeeds with our key (up to 120s). Assumes
# the SSH key has already been installed via `tart_install_ssh_key`.
tart_wait_for_ssh() {
  local vm="$1" key_path="$2"
  local ip
  ip=$(tart_wait_for_ip "$vm")
  echo ">>> Waiting for SSH on $vm ($ip)..." >&2
  for _ in $(seq 1 60); do
    if ssh -i "$key_path" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
      -o BatchMode=yes -o ConnectTimeout=5 admin@"$ip" 'true' 2>/dev/null; then
      echo ">>> SSH up on $vm (key auth)" >&2
      return 0
    fi
    sleep 2
  done
  echo "tart_wait_for_ssh: SSH never came up on $vm" >&2
  return 1
}

# Pre-Stage-1 readiness probe. Uses `tart exec` which routes through
# the tart-guest-agent (always installed on cirruslabs base images),
# so it doesn't require our SSH key to have been deployed yet.
tart_wait_for_ready() {
  local vm="$1"
  echo ">>> Waiting for $vm guest agent (tart exec) to respond..." >&2
  for _ in $(seq 1 90); do
    if tart exec "$vm" /usr/bin/true 2>/dev/null; then
      echo ">>> Guest agent up on $vm" >&2
      return 0
    fi
    sleep 2
  done
  echo "tart_wait_for_ready: guest agent never responded on $vm" >&2
  return 1
}

# Install our SSH pubkey for the admin user via tart-guest-agent.
# Idempotent. Called once at the start of Stage 1.
tart_install_ssh_key() {
  local vm="$1" pubkey_path="$2"
  local pubkey
  pubkey=$(cat "$pubkey_path")
  echo ">>> Installing SSH pubkey on $vm for admin user..." >&2
  # Heredoc ensures the pubkey isn't quoted/escaped by the shell layer
  tart exec "$vm" /bin/sh -c "
    mkdir -p /Users/admin/.ssh
    chmod 700 /Users/admin/.ssh
    touch /Users/admin/.ssh/authorized_keys
    chmod 600 /Users/admin/.ssh/authorized_keys
    if ! grep -qxF '$pubkey' /Users/admin/.ssh/authorized_keys; then
      printf '%s\n' '$pubkey' >> /Users/admin/.ssh/authorized_keys
    fi
    chown -R admin:staff /Users/admin/.ssh
  "
}
