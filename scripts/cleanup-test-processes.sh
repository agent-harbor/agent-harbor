#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Clean up long-lived processes that are owned by the Agent Harbor test suite.
#
# This script is intentionally conservative:
# - llm-api-proxy test servers are only killed when their command line points at
#   the current worktree.
# - WezTerm mux servers are only killed when they use the worktree-local socket
#   directory introduced by the test harness. Legacy `/tmp/wt-...` mux servers
#   are killed only when already orphaned under PID 1, because older test code
#   could not encode the worktree in the socket path.

set -euo pipefail

phase="${1:-cleanup}"
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="${AH_TEST_WORKTREE_ROOT:-}"
if [[ -z "$repo_root" ]]; then
  repo_root="$(cd "$script_dir/.." && pwd)"
fi
repo_hash="$(printf '%s' "$repo_root" | md5sum | cut -c1-8)"

proc_source() {
  local comm_path pid comm ppid args key value

  # Reading every process command line through procps can block indefinitely
  # when an unrelated task is stuck in an uninterruptible kernel operation.
  # `/proc/<pid>/comm` is a small kernel-owned field, so narrow the scan to the
  # executable names that this cleanup routine can possibly own before reading
  # their command lines. Linux truncates `comm` to 15 bytes; keep the matching
  # names below in that representation.
  for comm_path in /proc/[0-9]*/comm; do
    [[ -r "$comm_path" ]] || continue
    if ! IFS= read -r comm <"$comm_path"; then
      continue
    fi
    case "$comm" in
    ah | llm-api-proxy | ah-fs-snapshot* | agentfs-daemon | wezterm-mux-ser) ;;
    *) continue ;;
    esac

    pid=${comm_path#/proc/}
    pid=${pid%/comm}
    [[ "$pid" == "$$" ]] && continue

    ppid=""
    while read -r key value _; do
      if [[ "$key" == "PPid:" ]]; then
        ppid="$value"
        break
      fi
    done <"/proc/$pid/status" 2>/dev/null || true
    [[ -n "$ppid" ]] || continue

    if ! args="$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null)"; then
      continue
    fi
    args=${args% }
    [[ -n "$args" ]] || continue
    printf '%s %s %s\n' "$pid" "$ppid" "$args"
  done
}

ps_source() {
  if [[ -n "${AH_TEST_CLEANUP_PS_FIXTURE:-}" ]]; then
    cat "$AH_TEST_CLEANUP_PS_FIXTURE"
  elif [[ -d /proc/self ]]; then
    proc_source
  else
    ps -axo pid=,ppid=,args=
  fi
}

collect_test_pids() {
  local pid ppid args
  while read -r pid ppid args; do
    [[ -z "${pid:-}" ]] && continue
    [[ "$pid" == "$$" ]] && continue

    if [[ "$args" == *"$repo_root"* && "$args" == *"llm-api-proxy test-server"* ]]; then
      printf '%s\n' "$pid"
      continue
    fi

    if [[ "$args" == "$repo_root"/target/*"/ah "* && "$args" == *" daemon serve "* ]]; then
      printf '%s\n' "$pid"
      continue
    fi

    if [[ "$args" == "$repo_root"/target/*"/ah --log-file "$repo_root"/target/test-logs/"*" server start "* ]]; then
      printf '%s\n' "$pid"
      continue
    fi

    if [[ "$args" == "$repo_root"/target/*"/ah --log-file "*"/.aht-${repo_hash}/run-"*" server start "* ]]; then
      printf '%s\n' "$pid"
      continue
    fi

    # Native-TUI tests launch `ah agent record` from this worktree and place
    # recordings beneath the wrapper's worktree-hashed temp root. If nextest is
    # interrupted, the recorder and its agent child can be reparented to the
    # user service manager and survive indefinitely. Match both the worktree
    # binary and temp hash so cleanup cannot touch a developer recording or a
    # concurrently tested worktree.
    if [[ "$args" == "$repo_root"/target/*"/ah agent record --out-file "*"/.aht-${repo_hash}/run-"* ]]; then
      printf '%s\n' "$pid"
      continue
    fi

    if [[ "$args" == *"/.aht-${repo_hash}/run-"* &&
      "$args" == *"/external-installed-roots/"*"/bin/ah daemon serve --daemon-child --upgrade-from "* ]]; then
      printf '%s\n' "$pid"
      continue
    fi

    if [[ "$args" == "$repo_root"/target/*"/ah-fs-snapshots-daemon "* ]]; then
      printf '%s\n' "$pid"
      continue
    fi

    if [[ "$args" == *"agentfs-daemon /tmp/ah-afs-interpose-"* &&
      "$args" == *" --log-dir /tmp/sandbox-workspace-agentfs-linux-"* ]]; then
      printf '%s\n' "$pid"
      continue
    fi

    if [[ "$args" == *"wezterm-mux-server --config unix_domains ="* &&
      "$args" == *"socket_path = '$repo_root/target/test-runtime/wezterm/"*"/srv.sock'"* ]]; then
      printf '%s\n' "$pid"
      continue
    fi

    if [[ "$ppid" == "1" &&
      "$args" == *"wezterm-mux-server --config unix_domains ="* &&
      "$args" == *"socket_path = '/tmp/wt-"*"/srv.sock'"* ]]; then
      printf '%s\n' "$pid"
    fi
  done < <(ps_source)
}

kill_test_pids() {
  local pids=("$@")
  if [[ "${#pids[@]}" -eq 0 ]]; then
    return 0
  fi

  echo "Cleaning stale Agent Harbor test processes during ${phase}: ${pids[*]}" >&2
  if [[ "${AH_TEST_CLEANUP_DRY_RUN:-0}" == "1" ]]; then
    return 0
  fi

  kill "${pids[@]}" 2>/dev/null || true
  sleep 0.3

  local survivors=()
  local live
  while read -r live; do
    [[ -n "$live" ]] && survivors+=("$live")
  done < <(collect_test_pids)

  if [[ "${#survivors[@]}" -gt 0 ]]; then
    kill -9 "${survivors[@]}" 2>/dev/null || true
  fi
}

mapfile -t pids < <(collect_test_pids | sort -n | uniq)
kill_test_pids "${pids[@]}"

if [[ "${AH_TEST_CLEANUP_DRY_RUN:-0}" != "1" ]]; then
  rm -rf "$repo_root/target/test-runtime/wezterm" 2>/dev/null || true
fi
