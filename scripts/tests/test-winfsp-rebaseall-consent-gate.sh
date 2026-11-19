#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Regression test for scripts/winfsp-rebaseall.bat's consent gate: when a
# process has the target Git-Bash install's DLLs loaded, the script must
# list it and REFUSE to kill it without explicit confirmation (interactive
# "y", or the `/y` flag) -- never silently, since the match can legitimately
# belong to another concurrent session on a shared host
# (agent-harbor-pm issues/2026-10-29-winfsp-rebaseall-taskkills-msys-
# processes-host-wide.md).
#
# While wiring this up, a SEPARATE, pre-existing cmd.exe defect was found
# and fixed in the same commit: `endlocal ^& exit /b N` on one line, inside
# a parenthesized `if (...)` block, does NOT terminate the script on this
# host's cmd.exe -- it silently falls through to the next statement, with
# every variable the aborting branch needed already cleared by the
# `endlocal` that already ran. Without that fix, phase 1 below would
# actually exit 0 ("OK: rebaseall completed"), having killed the victim and
# invoked dash anyway -- the exact opposite of what "refuse without
# confirmation" means. Reproduced in isolation with a 9-line throwaway batch
# file (`if (...) ( echo one-liner & endlocal ^& exit /b 3 )`, called
# non-interactively): it printed the abort message, then the line AFTER the
# closing `)`, then exited 0. Splitting `endlocal` and `exit /b` onto
# separate lines (what every exit point in winfsp-rebaseall.bat now uses)
# fixed the isolated repro and is asserted end-to-end below.
#
# Windows only (no-op PASS elsewhere, matching
# scripts/tests/test-windows-search-path.sh and
# test-winfsp-rebaseall-kill-scope.sh).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
LOG_DIR="$REPO_ROOT/target/test-logs"
mkdir -p "$LOG_DIR"
LOG="$LOG_DIR/winfsp-rebaseall-consent-gate-$$.log"
: >"$LOG"

fail() {
  echo "FAIL: $1" >&2
  echo "winfsp-rebaseall-consent-gate test log: $LOG ($(wc -c <"$LOG" | tr -d ' ') bytes)" >&2
  exit 1
}

case "$(uname -s 2>/dev/null || echo unknown)" in
MINGW* | MSYS* | CYGWIN* | Windows_NT) : ;;
*)
  echo "PASS: winfsp-rebaseall-consent-gate (skipped off Windows)"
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
TIMEOUT_EXE="$(cygpath -u "$SYSTEMROOT")/System32/timeout.exe"
[ -x "$PWSH" ] || fail "Windows PowerShell not found at $PWSH"
[ -x "$TIMEOUT_EXE" ] || fail "timeout.exe not found at $TIMEOUT_EXE"

BAT_W="$(cygpath -w "$SCRIPT_DIR/../winfsp-rebaseall.bat")"
IMAGE_NAME="ah-test-winfsp-bash.exe"

# spawn_stub <usr_bin_dir> <pidfile> <stopflag>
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
  tasklist //FI "PID eq $1" //NH 2>>"$LOG" | grep -qi "$IMAGE_NAME"
}

### Phase 1: no confirmation given (stdin redirected from /dev/null, no /y)
### -- the script must refuse, kill nothing, and never reach dash/rebaseall.
root1="$TMP_ROOT/phase1-fakegitbash"
mkdir -p "$root1/usr/bin"
cp "$TIMEOUT_EXE" "$root1/usr/bin/dash.exe" # never invoked in this phase
pidfile1="$TMP_ROOT/victim1.pid"
stop1="$TMP_ROOT/victim1.stop"
victim1_pid="$(spawn_stub "$root1/usr/bin" "$pidfile1" "$stop1")"
LIVE_PIDS+=("$victim1_pid")
is_pid_alive "$victim1_pid" || fail "phase 1 victim ($victim1_pid) did not start"

root1_w="$(cygpath -w "$root1")"
out1="$TMP_ROOT/phase1.out"
export GIT_BASH_INSTALL_ROOT="$root1_w"
set +e
cmd.exe //c "$BAT_W" <"/dev/null" >"$out1" 2>>"$LOG"
rc1=$?
set -e
cat "$out1" >>"$LOG"

[ "$rc1" -eq 3 ] || fail "non-interactive run: expected exit 3 (refused), got $rc1"
grep -qi "killed pid" "$out1" && fail "non-interactive run killed something -- the consent gate did not refuse"
grep -qi "running rebaseall" "$out1" && fail "non-interactive run reached the dash/rebaseall step despite refusing"
is_pid_alive "$victim1_pid" || fail "non-interactive run killed the victim ($victim1_pid) without confirmation"

### Phase 2: /y given -- the script must kill the matched process (and only
### it) and proceed past the gate. The real `dash`/`rebaseall` mechanics are
### out of scope for this test (covered by specs/AgentHarborFS/Cygwin-Binary-
### Rebasing.md); `timeout.exe` stands in for `dash.exe` purely so the
### script's own `"%DASH%" -c "..."` calls resolve to a real, fast,
# deterministic executable instead of hanging or invoking a real rebase.
root2="$TMP_ROOT/phase2-fakegitbash"
mkdir -p "$root2/usr/bin"
cp "$TIMEOUT_EXE" "$root2/usr/bin/dash.exe"
pidfile2="$TMP_ROOT/victim2.pid"
stop2="$TMP_ROOT/victim2.stop"
victim2_pid="$(spawn_stub "$root2/usr/bin" "$pidfile2" "$stop2")"
LIVE_PIDS+=("$victim2_pid")
is_pid_alive "$victim2_pid" || fail "phase 2 victim ($victim2_pid) did not start"

root2_w="$(cygpath -w "$root2")"
out2="$TMP_ROOT/phase2.out"
export GIT_BASH_INSTALL_ROOT="$root2_w"
set +e
cmd.exe //c "$BAT_W /y" <"/dev/null" >"$out2" 2>>"$LOG"
rc2=$?
set -e
cat "$out2" >>"$LOG"

grep -qi "killed pid $victim2_pid" "$out2" || fail "/y run did not report killing the victim ($victim2_pid); output: $(cat "$out2")"
if is_pid_alive "$victim2_pid"; then
  fail "/y run did not actually kill the victim ($victim2_pid)"
fi
# timeout.exe (the dash stand-in) does not implement a real rebase, so the
# script is expected to reach and report its own FAIL path (rc 1) here --
# that is this test asserting "the gate let a confirmed kill proceed",
# not "a real rebase succeeded".
[ "$rc2" -eq 1 ] || fail "/y run: expected exit 1 (dash stand-in fails rebaseall deterministically), got $rc2"

echo "PASS: winfsp-rebaseall-consent-gate"
