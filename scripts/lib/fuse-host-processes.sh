#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Precise detection of running `agentharborfs-fuse-host` processes.
#
# `pgrep -f agentharborfs-fuse-host` matches the string anywhere in a command
# line, which is far broader than intended. On a machine that also hosts a
# GitHub Actions runner it matches, among others:
#
#   cargo nextest run --workspace --exclude agentharborfs-fuse-host ...
#   cargo build -p agentharborfs-fuse-host --features fuse
#
# Neither is a fuse-host. Measured on a runner host, the broad pattern matched
# six processes and none of them was one. The consequences were real: the FUSE
# harnesses abort when they "find existing processes", so any concurrent nextest
# job whose exclude list names the binary wedged the suite; and `umount-fuse.sh`
# called `pkill -f` on the same pattern, which would have killed that unrelated
# CI job and the runner's own shell wrappers.
#
# `pgrep -x` is not an option: the name exceeds the 15-character comm limit.
# Instead, use the broad match only as a cheap candidate filter and then confirm
# each candidate by its argv[0]. `/proc/<pid>/cmdline` stays readable for other
# users' processes, so this works for processes we do not own.

# Print the PID of every genuine agentharborfs-fuse-host process, one per line.
# Prints nothing and succeeds when there are none.
agentharborfs_host_pids() {
  local pid argv0
  for pid in $(pgrep -f agentharborfs-fuse-host 2>/dev/null); do
    # Skip ourselves and our own subshells.
    [ "$pid" = "$$" ] && continue
    argv0="$(tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | head -1)"
    [ -n "$argv0" ] || continue
    if [ "${argv0##*/}" = "agentharborfs-fuse-host" ]; then
      printf '%s\n' "$pid"
    fi
  done
  return 0
}

# Terminate only genuine fuse-host processes. Never uses a `pkill` pattern.
agentharborfs_kill_hosts() {
  local pids
  pids="$(agentharborfs_host_pids)"
  if [ -z "$pids" ]; then
    return 0
  fi
  echo "⚠️  Killing lingering agentharborfs-fuse-host processes: $(echo "$pids" | tr '\n' ' ')"
  # shellcheck disable=SC2086
  kill $pids 2>/dev/null || true
  sleep 1
  pids="$(agentharborfs_host_pids)"
  if [ -n "$pids" ]; then
    # shellcheck disable=SC2086
    kill -9 $pids 2>/dev/null || true
    sleep 1
  fi
  return 0
}
