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

# Emits one ssh argument per line so the caller (which uses
# `while IFS= read -r line; do args+=("$line"); done < <(_vm_ssh_args)`)
# gets one token per array slot. DO NOT combine multiple args into
# one echo — `echo -i "$key"` produces "-i /path" as a single line
# which ssh then parses as `-i ` (with space-prefixed value).
_vm_ssh_args() {
  printf -- '-i\n%s\n' "$VM_SSH_KEY"
  printf -- '-o\nStrictHostKeyChecking=no\n'
  printf -- '-o\nUserKnownHostsFile=/dev/null\n'
  printf -- '-o\nBatchMode=yes\n'
  printf -- '-o\nServerAliveInterval=30\n'
  printf -- '-o\nServerAliveCountMax=10\n'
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
#
# Launches CMD inside the VM, fully detached so SSH-session death
# doesn't kill it. Output goes to /tmp/ah-dev-vm-<log-name>.log on
# the VM; we poll the tail from new SSH sessions until the sentinel
# "___EXIT=<rc>" appears, then return rc.
#
# Detachment recipe (must work on macOS — setsid is Linux-only):
#   `( nohup bash -c '…' >LOG 2>&1 </dev/null & )` — the outer subshell
#   exits immediately after backgrounding the bash; the bash itself
#   has no controlling tty (nohup) and a parent that's exited (so it
#   gets reparented to launchd/init and survives SSH-disconnect).
#
# Tail-loop discipline: poll the sentinel via a separate ssh; also
# print the log's *new* bytes each poll (track byte-offset locally to
# avoid re-printing the whole log on every iteration).
vm_run_resilient() {
  local ip="$1" log_name="$2"
  shift 2
  local remote_log="/tmp/ah-dev-vm-${log_name}.log"
  local cmd="$*"
  echo ">>> Launching $log_name inside VM (resilient)..." >&2
  # Kick it off
  vm_ssh "$ip" "rm -f $remote_log
    ( nohup bash -lc 'set -o pipefail; { $cmd; } >$remote_log 2>&1; printf \"___EXIT=%d\n\" \"\$?\" >>$remote_log' </dev/null >/dev/null 2>&1 & )"
  # Tail until we see the sentinel
  echo ">>> Tailing $remote_log..." >&2
  local offset=0
  local exit_line=""
  while true; do
    # Fetch only new bytes since last poll
    local new
    new=$(vm_ssh "$ip" "if [ -f $remote_log ]; then size=\$(wc -c < $remote_log); if [ \$size -gt $offset ]; then tail -c +\$(($offset + 1)) $remote_log; fi; echo \"__OFFSET=\$size\"; fi" 2>/dev/null) || {
      sleep 5
      continue
    }
    # Strip trailing __OFFSET line + extract new offset
    local new_offset
    new_offset=$(printf '%s\n' "$new" | grep -E '^__OFFSET=' | tail -1 | cut -d= -f2)
    if [[ -n "$new_offset" ]]; then
      offset="$new_offset"
      # Print everything except the __OFFSET marker
      printf '%s\n' "$new" | grep -v '^__OFFSET=' || true
    fi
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
