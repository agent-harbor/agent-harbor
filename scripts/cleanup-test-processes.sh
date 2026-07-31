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
    ah | llm-api-proxy | ah-fs-snapshot* | agentfs-daemon | node | wezterm-mux-ser) ;;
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
  local pid ppid args socket_path socket_dir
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

    # The unified recording/replay tests launch the TypeScript loop driver.
    # If nextest is interrupted, Node can outlive the Rust test process and
    # keep its REST task and workspace alive. Require both this worktree's
    # built entry point and its hashed test temp root before claiming it.
    if [[ "$args" == *"$repo_root/packages/loop-driver/dist/cli.js run "* &&
      "$args" == *"/.aht-${repo_hash}/run-"* ]]; then
      printf '%s\n' "$pid"
      continue
    fi

    if [[ "$args" == *"/.aht-${repo_hash}/run-"* &&
      "$args" == *"/external-installed-roots/"*"/bin/ah daemon serve --daemon-child --upgrade-from "* ]]; then
      printf '%s\n' "$pid"
      continue
    fi

    if [[ "$args" == "$repo_root"/target/*"/ah-fs-snapshots-daemon "* ]]; then
      # A worktree's development daemon uses the same target binary as tests,
      # so the executable path alone is not evidence of test ownership. Test
      # daemons either log below target/test-logs, use the hashed test temp
      # root, or carry the marker written by the overlay test auto-spawner.
      if [[ "$args" == *" --log-dir $repo_root/target/test-logs/"* ||
        "$args" == *" --log-dir target/test-logs/"* ||
        "$args" == *"/.aht-${repo_hash}/run-"* ]]; then
        printf '%s\n' "$pid"
        continue
      fi

      socket_path=""
      if [[ "$args" =~ (^|[[:space:]])--socket-path[[:space:]]+([^[:space:]]+) ]]; then
        socket_path="${BASH_REMATCH[2]}"
      fi
      if [[ -n "$socket_path" ]]; then
        socket_dir="$(dirname "$socket_path")"
        if [[ -e "$socket_dir/.auto-spawned-by-test-harness" ]]; then
          printf '%s\n' "$pid"
        fi
      fi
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

# ── Windows: release worktree-owned binaries that block the next build ────
#
# Everything above walks `/proc`, which on an MSYS shell does not see
# Windows-native processes at all — so on Windows this script used to be a
# no-op and stale test daemons survived every run.
#
# That is not cosmetic. Windows refuses to replace a RUNNING executable, so a
# single `agentfs-winfsp-host.exe` left over from an earlier AgentFS test run
# makes the very next `just test-rust` die during `build-rust-test-binaries`:
#
#     error: failed to remove file `target\debug\agentfs-winfsp-host.exe`
#     Access is denied. (os error 5)
#
# which reads like a product failure but is pure leftover state.
#
# Killing these is safe: the AgentFS Windows tests lazy auto-spawn a host when
# none is running (`resolve_agentfs_control_path` in
# crates/ah-cli/tests/sandbox_workspace_agentfs_windows.rs), exactly like the
# Linux `ensure_test_agentfs_daemon` pattern — so a host removed here is
# recreated on demand by whichever test needs it.
#
# Scoping matches the rest of this script's conservatism: a process is killed
# ONLY when its image path lives under THIS worktree's `target/`, so a sibling
# worktree running its own suite is never touched.
cleanup_windows_worktree_binaries() {
  case "$(uname -s 2>/dev/null || echo unknown)" in
  MINGW* | MSYS* | CYGWIN*) ;;
  *) return 0 ;;
  esac
  command -v powershell.exe >/dev/null 2>&1 || return 0
  [[ "${AH_TEST_CLEANUP_DRY_RUN:-0}" == "1" ]] && return 0

  # Native (backslash) spelling of the worktree root for the path comparison.
  local win_root
  win_root="$(cygpath -w "$repo_root" 2>/dev/null || printf '%s' "$repo_root")"

  AH_CLEANUP_WIN_ROOT="$win_root" powershell.exe -NoProfile -NonInteractive \
    -Command '
      $root = $env:AH_CLEANUP_WIN_ROOT
      if (-not $root) { exit 0 }
      $names = @("agentfs-winfsp-host","agentfs-daemon","ah","mock_server","ah-admin-api")
      Get-CimInstance Win32_Process -ErrorAction SilentlyContinue |
        Where-Object {
          $_.ExecutablePath -and
          ($names -contains [System.IO.Path]::GetFileNameWithoutExtension($_.Name)) -and
          $_.ExecutablePath.StartsWith($root, [System.StringComparison]::OrdinalIgnoreCase)
        } |
        ForEach-Object {
          Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue
        }
      exit 0
    ' >/dev/null 2>&1 || true
}

mapfile -t pids < <(collect_test_pids | sort -n | uniq)
kill_test_pids "${pids[@]}"
cleanup_windows_worktree_binaries

if [[ "${AH_TEST_CLEANUP_DRY_RUN:-0}" != "1" ]]; then
  rm -rf "$repo_root/target/test-runtime/wezterm" 2>/dev/null || true
fi
