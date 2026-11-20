#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Regression test for scripts/winfsp-rebaseall-kill-scope.ps1 -- the helper
# that scripts/winfsp-rebaseall.bat now uses instead of a bare
# `taskkill /F /IM bash.exe` (and mintty.exe, dash.exe, sh.exe,
# ssh-agent.exe, ssh-pageant.exe), which killed every such process on the
# WHOLE MACHINE, including other concurrent sessions' shells that had
# nothing to do with the Git-Bash install being rebased
# (agent-harbor-pm issues/2026-10-29-winfsp-rebaseall-taskkills-msys-
# processes-host-wide.md).
#
# Windows only (the scoping script is PowerShell; off Windows this test is
# a no-op PASS, matching scripts/tests/test-windows-search-path.sh).
#
# Phase A proves the OLD defect shape is real: two stand-in processes share
# one fabricated image name (`ah-test-winfsp-bash.exe`, never used by any
# real program), one inside a fake Git-Bash `usr\bin`, one not. A bare
# `taskkill /F /IM ah-test-winfsp-bash.exe` -- the literal shape of the code
# being replaced, aimed at a name nothing else on the machine uses -- kills
# BOTH, including the one that was never inside the target install. This
# reproduces the bug without ever touching a real bash.exe/sh.exe/mintty.exe
# on this shared host.
#
# Phase B proves the fix: scripts/winfsp-rebaseall-kill-scope.ps1, pointed
# at the fake Git-Bash root, lists (and, with -Force, kills) only the
# process whose own executable actually lives under that root's
# `usr\bin` -- the bystander outside it is left running throughout.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
LOG_DIR="$REPO_ROOT/target/test-logs"
mkdir -p "$LOG_DIR"
LOG="$LOG_DIR/winfsp-rebaseall-kill-scope-$$.log"
: >"$LOG"

fail() {
  echo "FAIL: $1" >&2
  echo "winfsp-rebaseall-kill-scope test log: $LOG ($(wc -c <"$LOG" | tr -d ' ') bytes)" >&2
  exit 1
}

case "$(uname -s 2>/dev/null || echo unknown)" in
MINGW* | MSYS* | CYGWIN* | Windows_NT) : ;;
*)
  echo "PASS: winfsp-rebaseall-kill-scope (skipped off Windows)"
  exit 0
  ;;
esac

TMP_ROOT="$(mktemp -d)"
declare -a LIVE_PIDS=()

cleanup() {
  local pid
  for pid in "${LIVE_PIDS[@]:-}"; do
    [ -n "$pid" ] || continue
    taskkill //F //PID "$pid" >>"$LOG" 2>&1 || true
  done
  rm -rf "$TMP_ROOT"
}
trap cleanup EXIT

PWSH="$(cygpath -u "$SYSTEMROOT")/System32/WindowsPowerShell/v1.0/powershell.exe"
[ -x "$PWSH" ] || fail "Windows PowerShell not found at $PWSH"

IMAGE_NAME="ah-test-winfsp-bash.exe"

# spawn_stub <dir> <pidfile> <stopflag>
# Copies PowerShell to <dir>/$IMAGE_NAME and starts it waiting on <stopflag>,
# writing its own PID to <pidfile> first. Returns (echoes) the PID once the
# process has actually started.
spawn_stub() {
  local dir="$1" pidfile="$2" stopflag="$3"
  mkdir -p "$dir"
  local exe="$dir/$IMAGE_NAME"
  cp "$PWSH" "$exe"
  local pidfile_w stopflag_w
  pidfile_w="$(cygpath -w "$pidfile")"
  stopflag_w="$(cygpath -w "$stopflag")"
  "$exe" -NoProfile -NonInteractive -WindowStyle Hidden -Command \
    "\$PID | Out-File -FilePath '$pidfile_w' -Encoding ascii -NoNewline; while (-not (Test-Path '$stopflag_w')) { Start-Sleep -Milliseconds 200 }" \
    >>"$LOG" 2>&1 &

  local waited=0
  while [ ! -s "$pidfile" ]; do
    sleep 0.2
    waited=$((waited + 1))
    [ "$waited" -lt 50 ] || fail "stub process in $dir never wrote its PID file"
  done
  cat "$pidfile"
}

is_pid_alive() {
  tasklist //FI "PID eq $1" //NH 2>>"$LOG" | grep -q "^$IMAGE_NAME" ||
    tasklist //FI "PID eq $1" //NH 2>>"$LOG" | grep -qE "^\"?$IMAGE_NAME"
}

### Phase A: prove the old bare `taskkill /IM` shape kills an uninvolved
### bystander that shares nothing but the image name.
fake_root_a="$TMP_ROOT/phaseA-fakegitbash"
mkdir -p "$fake_root_a/usr/bin"
victim_a_pidfile="$TMP_ROOT/victimA.pid"
victim_a_stop="$TMP_ROOT/victimA.stop"
victim_a_pid="$(spawn_stub "$fake_root_a/usr/bin" "$victim_a_pidfile" "$victim_a_stop")"
LIVE_PIDS+=("$victim_a_pid")

bystander_a_dir="$TMP_ROOT/phaseA-bystander"
bystander_a_pidfile="$TMP_ROOT/bystanderA.pid"
bystander_a_stop="$TMP_ROOT/bystanderA.stop"
bystander_a_pid="$(spawn_stub "$bystander_a_dir" "$bystander_a_pidfile" "$bystander_a_stop")"
LIVE_PIDS+=("$bystander_a_pid")

is_pid_alive "$victim_a_pid" || fail "phase A victim ($victim_a_pid) did not start"
is_pid_alive "$bystander_a_pid" || fail "phase A bystander ($bystander_a_pid) did not start"

echo "phase A: taskkill /F /IM $IMAGE_NAME (the old code's shape)" >>"$LOG"
taskkill //F //IM "$IMAGE_NAME" >>"$LOG" 2>&1 || true
sleep 1

if is_pid_alive "$victim_a_pid"; then
  fail "precondition broken: phase A victim ($victim_a_pid) survived the bare taskkill"
fi
if is_pid_alive "$bystander_a_pid"; then
  fail "precondition broken: bare taskkill /IM did not reproduce the bug -- bystander ($bystander_a_pid) should have died too"
fi
echo "confirmed: bare 'taskkill /F /IM $IMAGE_NAME' killed the uninvolved bystander -- this is the defect being fixed" >>"$LOG"

### Phase B: the fix. Only the process actually living under the fake
### Git-Bash root's usr\bin is ever matched or killed.
fake_root_b="$TMP_ROOT/phaseB-fakegitbash"
mkdir -p "$fake_root_b/usr/bin"
victim_b_pidfile="$TMP_ROOT/victimB.pid"
victim_b_stop="$TMP_ROOT/victimB.stop"
victim_b_pid="$(spawn_stub "$fake_root_b/usr/bin" "$victim_b_pidfile" "$victim_b_stop")"
LIVE_PIDS+=("$victim_b_pid")

bystander_b_dir="$TMP_ROOT/phaseB-bystander"
bystander_b_pidfile="$TMP_ROOT/bystanderB.pid"
bystander_b_stop="$TMP_ROOT/bystanderB.stop"
bystander_b_pid="$(spawn_stub "$bystander_b_dir" "$bystander_b_pidfile" "$bystander_b_stop")"
LIVE_PIDS+=("$bystander_b_pid")

is_pid_alive "$victim_b_pid" || fail "phase B victim ($victim_b_pid) did not start"
is_pid_alive "$bystander_b_pid" || fail "phase B bystander ($bystander_b_pid) did not start"

scope_script_w="$(cygpath -w "$SCRIPT_DIR/../winfsp-rebaseall-kill-scope.ps1")"
fake_root_b_w="$(cygpath -w "$fake_root_b")"

list_out="$TMP_ROOT/list.out"
set +e
powershell -NoProfile -ExecutionPolicy Bypass -File "$scope_script_w" -GitBashRoot "$fake_root_b_w" >"$list_out" 2>>"$LOG"
list_rc=$?
set -e
cat "$list_out" >>"$LOG"
[ "$list_rc" -eq 10 ] || fail "list-only run: expected exit 10 (matches found, not killed), got $list_rc"
grep -qE "PID[[:space:]]+$victim_b_pid([^0-9]|\$)" "$list_out" || fail "list-only run did not report the victim PID ($victim_b_pid)"
grep -qE "PID[[:space:]]+$bystander_b_pid([^0-9]|\$)" "$list_out" && fail "list-only run wrongly reported the bystander PID ($bystander_b_pid) -- it never lived under the fake Git-Bash root"

is_pid_alive "$victim_b_pid" || fail "list-only run must not kill anything, but victim ($victim_b_pid) is gone"
is_pid_alive "$bystander_b_pid" || fail "bystander ($bystander_b_pid) disappeared during the list-only run"

set +e
powershell -NoProfile -ExecutionPolicy Bypass -File "$scope_script_w" -GitBashRoot "$fake_root_b_w" -Force >>"$LOG" 2>&1
force_rc=$?
set -e
[ "$force_rc" -eq 0 ] || fail "-Force run: expected exit 0, got $force_rc"

sleep 1
if is_pid_alive "$victim_b_pid"; then
  fail "-Force run did not kill the victim ($victim_b_pid)"
fi
if ! is_pid_alive "$bystander_b_pid"; then
  fail "-Force run killed the bystander ($bystander_b_pid), which never lived under the fake Git-Bash root"
fi

echo "PASS: winfsp-rebaseall-kill-scope"
