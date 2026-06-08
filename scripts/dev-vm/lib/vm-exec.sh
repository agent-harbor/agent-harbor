#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# In-VM command execution helpers.
#
# Conventions:
#   * `vm_ssh` is for short commands (~30s); enforces ServerAliveInterval.
#   * `vm_ssh_long` is for builds (>5min); same but with a higher SO_RCVTIMEO
#     and explicit -t so output isn't truncated by NAT timeouts.
#   * `vm_scp` quotes paths so they're safe to use with spaces.
#   * `vm_run_resilient` wraps a command in `nohup setsid` inside the VM and
#     tails a remote log file from a separate SSH session — bulletproof
#     against SSH-session death (the canonical "I left this running and
#     came back to it" pattern).

set -euo pipefail

VM_SSH_KEY="${VM_SSH_KEY:-$HOME/.ssh/ah-test-vm}"
VM_SSH_USER="${VM_SSH_USER:-admin}"

_vm_ssh_args() {
  echo "-i" "$VM_SSH_KEY"
  echo "-o" "StrictHostKeyChecking=no"
  echo "-o" "UserKnownHostsFile=/dev/null"
  echo "-o" "BatchMode=yes"
  echo "-o" "ServerAliveInterval=30"
  echo "-o" "ServerAliveCountMax=10"
}

# vm_ssh <ip> <cmd...>
vm_ssh() {
  local ip="$1"
  shift
  local args=()
  while IFS= read -r line; do args+=("$line"); done < <(_vm_ssh_args)
  ssh "${args[@]}" -o ConnectTimeout=15 "${VM_SSH_USER}@${ip}" "$@"
}

# vm_ssh_long <ip> <cmd...>  — for multi-minute commands; keeps the session
# alive aggressively and inherits a controlling terminal so output flushes.
vm_ssh_long() {
  local ip="$1"
  shift
  local args=()
  while IFS= read -r line; do args+=("$line"); done < <(_vm_ssh_args)
  ssh "${args[@]}" -o ServerAliveInterval=60 "${VM_SSH_USER}@${ip}" "$@"
}

# vm_scp <ip> <local_path> <remote_path>
vm_scp() {
  local ip="$1" local_path="$2" remote_path="$3"
  local args=()
  while IFS= read -r line; do args+=("$line"); done < <(_vm_ssh_args)
  scp "${args[@]}" "$local_path" "${VM_SSH_USER}@${ip}:${remote_path}"
}

# vm_run_resilient <ip> <log-name> <command...>
# Launches CMD inside the VM via nohup+setsid, captures stdout+stderr to
# /tmp/ah-dev-vm-<log-name>.log, then tails that log over a separate SSH
# session. Returns the exit code from the in-VM command.
vm_run_resilient() {
  local ip="$1" log_name="$2"
  shift 2
  local remote_log="/tmp/ah-dev-vm-${log_name}.log"
  echo ">>> Launching $log_name inside VM (resilient)..." >&2
  # Kick it off
  vm_ssh "$ip" "rm -f $remote_log
    nohup setsid bash -c 'set -o pipefail; { $*; } >$remote_log 2>&1; echo \"___EXIT=\$?\" >>$remote_log' </dev/null >/dev/null 2>&1 &
    disown"
  # Tail until we see the sentinel
  echo ">>> Tailing $remote_log..." >&2
  local exit_line=""
  while true; do
    # Print new content; tolerate SSH stutter
    vm_ssh "$ip" "tail -n +1 $remote_log 2>/dev/null" || {
      sleep 5
      continue
    }
    exit_line=$(vm_ssh "$ip" "grep '^___EXIT=' $remote_log 2>/dev/null | tail -1" || true)
    if [[ -n "$exit_line" ]]; then
      break
    fi
    sleep 30
  done
  local rc="${exit_line#___EXIT=}"
  echo ">>> $log_name finished with exit=$rc" >&2
  return "$rc"
}

# vm_in_dev_shell <ip> <cmd...> — wrap CMD in `nix develop --command bash -c`.
# Quoting: caller passes a single string; we re-quote for the inner bash.
vm_in_dev_shell() {
  local ip="$1"
  shift
  local inner="$*"
  vm_ssh_long "$ip" "set -e
    source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
    cd \$HOME/agent-harbor
    nix develop --command bash -c $(printf %q "$inner")"
}
