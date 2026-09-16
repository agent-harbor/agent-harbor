# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Shared helpers for the built-in `just bench` benchmarks (Nim bootstrap,
# LLVM subset, Chromium). Source this file from any benchmark script:
#
#     . "$(dirname "$0")/lib-ah-snapshot.sh"
#
# The helpers split the benchmark into named phases, emit machine-parseable
# AH_BENCH_PHASE_* markers on stdout for the harness, and (when running
# inside an `ah agent sandbox --fs-snapshots agentharborfs` session with
# AH_BENCH_TAKE_SNAPSHOTS=1) take an AgentHarborFS snapshot at the end of each
# phase. Outside a sandbox the snapshot call is a silent no-op so the
# same script runs vanilla too.

# --- Configuration ---------------------------------------------------------
#
# AH_BENCH_TAKE_SNAPSHOTS  When "1", ah_snapshot calls into `ah agent fs
#                         snapshot --label <name>` after each phase. Any
#                         other value (or unset) skips the call. The bench
#                         harness sets this when running the "snapshot-taken"
#                         arm of the matrix.
#
# AH_BENCH_PHASE_PREFIX   Optional prefix prepended to phase labels so the
#                         harness can distinguish phases between scripts
#                         when results are aggregated.
#
# AH_BENCH_SNAPSHOT_LOG   When set to a path, snapshot create/skip events
#                         are appended there with timestamps. Useful for
#                         debugging which snapshots were actually taken.

: "${AH_BENCH_TAKE_SNAPSHOTS:=0}"
: "${AH_BENCH_PHASE_PREFIX:=}"
: "${AH_BENCH_SNAPSHOT_LOG:=}"

_ah_bench_phase_name=""
_ah_bench_phase_start_ns=""

_ah_bench_now_ns() {
  # `date +%s%N` works on GNU coreutils (Linux, MSYS2/Git Bash, Cygwin)
  # but BSD date (macOS) lacks %N. Fall back to python3 — present on
  # every supported platform.
  local out
  out=$(date +%s%N 2>/dev/null)
  if [ -n "$out" ] && [ "${out%N}" = "$out" ]; then
    printf '%s\n' "$out"
    return
  fi
  python3 -c 'import time; print(time.time_ns())'
}

_ah_bench_log_snapshot() {
  [ -z "$AH_BENCH_SNAPSHOT_LOG" ] && return 0
  printf '%s %s\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')" "$*" >>"$AH_BENCH_SNAPSHOT_LOG" 2>/dev/null || true
}

# Cumulative working-tree disk usage in bytes, or empty string on failure.
# Used to emit per-phase AH_BENCH_PHASE_DISK markers so the harness can
# show "what did this phase actually write to disk" alongside the timing.
# The visible working-tree size is a *logical* upper bound on the
# AgentHarborFS overlay's CoW cost: when running under sandbox-agentharborfs the
# real backstore delta is ≤ this number (CoW shares unchanged blocks
# with the parent snapshot). The agentharborfs-proto currently exposes no
# per-snapshot byte counter, so we report the logical size and let
# the user interpret accordingly.
_ah_bench_disk_bytes() {
  local out
  # Prefer the POSIX du -sb path. macOS' BSD du lacks -b; the python
  # fallback is portable enough and runs in <100 ms even for the
  # built-in benchmark working sets (~hundreds of MB).
  if out=$(du -sb . 2>/dev/null | cut -f1); then
    if [ -n "$out" ] && [ "$out" -ge 0 ] 2>/dev/null; then
      printf '%s\n' "$out"
      return 0
    fi
  fi
  python3 -c '
import os, sys
total = 0
for root, _dirs, files in os.walk(".", followlinks=False):
    for f in files:
        try:
            total += os.stat(os.path.join(root, f), follow_symlinks=False).st_size
        except OSError:
            pass
print(total)
' 2>/dev/null || true
}

# ── Unmeasured cache pre-population ──────────────────────────────────────
#
# `--cache-modes warm-overlay` needs a host-side build cache to exist BEFORE
# the measured work starts, so the sandbox can be handed it as `--overlay
# <dir>` (the "Overlay-backed cache" class in
# specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md §5.2: reads fall
# through to the host cache, writes copy up into the session upper and are
# discarded at teardown).
#
# Filling that cache is SETUP, not the thing under test. Bracket it with these
# helpers and the harness subtracts the elapsed time from the measured
# `command`, so a `cold` cell and a `warm-overlay` cell stay directly
# comparable — both report only the build itself, and the warm cell's win
# shows up as a smaller build time rather than being cancelled out by the cost
# of creating the cache.
#
# Deliberately NOT a phase: phases are the measurement, and nesting setup
# inside one would corrupt exactly the number this exists to protect.
#
#   ah_prepopulate_begin
#   ... work that fills "$AH_BENCH_CACHE_DIR" ...
#   ah_prepopulate_end
_ah_bench_prepopulate_start_ns=""

ah_prepopulate_begin() {
  if [ -n "$_ah_bench_prepopulate_start_ns" ]; then
    printf '
=== prepopulate: already active — ignoring nested begin ===
' >&2
    return 0
  fi
  _ah_bench_prepopulate_start_ns=$(_ah_bench_now_ns)
  printf '
=== prepopulate: begin (NOT measured) ===
' >&2
}

ah_prepopulate_end() {
  if [ -z "$_ah_bench_prepopulate_start_ns" ]; then
    return 0
  fi
  local now elapsed_ms elapsed_s
  now=$(_ah_bench_now_ns)
  elapsed_ms=$(((now - _ah_bench_prepopulate_start_ns) / 1000000))
  elapsed_s=$(python3 -c "print(f'{${elapsed_ms}/1000:.3f}')" 2>/dev/null || echo "$elapsed_ms")
  _ah_bench_prepopulate_start_ns=""
  printf 'AH_BENCH_PREPOPULATE_END elapsed=%s elapsed_ms=%s
' "$elapsed_s" "$elapsed_ms"
  printf '=== prepopulate: end (%s s, excluded from measurement) ===
' "$elapsed_s" >&2
}

# ah_phase_begin <name>
# Records the start time of a phase and emits the AH_BENCH_PHASE_START marker.
#
# Defensive: if a phase is already active when we're called, do NOT reset
# `_ah_bench_phase_start_ns`. The bench-chromium.sh run on Windows has been
# observed to produce a spurious second AH_BENCH_PHASE_START emit during
# fetch (suspected Cygwin pipe / EXIT-trap interaction across the fetch.bat
# child process). Resetting start_ns there would clamp the phase's elapsed
# time to a few seconds and mask the real fetch cost. Preserving the
# original start_ns keeps the timing honest even under that anomaly. If
# the second call IS for a different phase, we close the open one first so
# the harness sees a clean END/START pair instead of a stray ER marker.
ah_phase_begin() {
  local label="${AH_BENCH_PHASE_PREFIX}${1}"
  if [ -n "$_ah_bench_phase_name" ]; then
    if [ "$_ah_bench_phase_name" = "$label" ]; then
      printf 'AH_BENCH_PHASE_START=%s\n' "$label"
      printf '\n=== phase: %s (already active — re-emit only) ===\n' "$label" >&2
      return 0
    fi
    ah_phase_end || true
  fi
  _ah_bench_phase_name="$label"
  _ah_bench_phase_start_ns=$(_ah_bench_now_ns)
  printf 'AH_BENCH_PHASE_START=%s\n' "$label"
  printf '\n=== phase: %s ===\n' "$label" >&2
}

# ah_phase_end
# Emits AH_BENCH_PHASE_END=<name> elapsed=<seconds> and, when enabled, takes
# an AgentHarborFS snapshot. Idempotent if no phase is currently active.
ah_phase_end() {
  if [ -z "$_ah_bench_phase_name" ]; then
    return 0
  fi
  local now elapsed_ms elapsed_s name
  now=$(_ah_bench_now_ns)
  name="$_ah_bench_phase_name"
  # Compute elapsed ms in shell (avoid float arithmetic).
  elapsed_ms=$(((now - _ah_bench_phase_start_ns) / 1000000))
  elapsed_s=$(python3 -c "print(f'{${elapsed_ms}/1000:.3f}')" 2>/dev/null || echo "$elapsed_ms ms")
  printf 'AH_BENCH_PHASE_END=%s elapsed=%s elapsed_ms=%s\n' "$name" "$elapsed_s" "$elapsed_ms"

  # Emit cumulative working-tree size at the end of each phase. The
  # harness parses this into a per-phase disk map so the report can
  # show how much each phase added to the on-disk state. We measure
  # AFTER the END marker so a slow du doesn't get counted toward the
  # phase's elapsed time. Suppressible via AH_BENCH_PHASE_DISK=0 in
  # case du is unacceptably slow on a particular working set (e.g.
  # Chromium's 30 GB src/ tree).
  if [ "${AH_BENCH_PHASE_DISK:-1}" = "1" ]; then
    local _disk_bytes
    _disk_bytes=$(_ah_bench_disk_bytes)
    if [ -n "$_disk_bytes" ]; then
      printf 'AH_BENCH_PHASE_DISK=%s wt_bytes=%s\n' "$name" "$_disk_bytes"
    fi
  fi

  _ah_bench_phase_name=""
  _ah_bench_phase_start_ns=""
  ah_snapshot "$name"
}

# ah_snapshot <label>
# Takes an AgentHarborFS snapshot if AH_BENCH_TAKE_SNAPSHOTS=1 and `ah` is on PATH.
# Errors are swallowed so a benchmark run never fails just because the
# snapshot couldn't be taken (e.g. running outside a sandbox).
ah_snapshot() {
  local label="${1:-unnamed}"
  if [ "${AH_BENCH_TAKE_SNAPSHOTS}" != "1" ]; then
    _ah_bench_log_snapshot "skip (AH_BENCH_TAKE_SNAPSHOTS!=1): $label"
    return 0
  fi
  if ! command -v ah >/dev/null 2>&1; then
    _ah_bench_log_snapshot "skip (ah not on PATH): $label"
    return 0
  fi
  # Capture both streams: snapshot failures are interesting for debugging
  # but must not abort the benchmark.
  local rc
  local snap_tmp="${TMPDIR:-/tmp}"
  local snap_out="$snap_tmp/ah-bench-snap.out"
  local snap_err="$snap_tmp/ah-bench-snap.err"
  if ah agent fs snapshot --label "$label" >"$snap_out" 2>"$snap_err"; then
    rc=0
  else
    rc=$?
  fi
  if [ "$rc" -eq 0 ]; then
    _ah_bench_log_snapshot "ok: $label"
    # Forward the provider's snapshot-usage line to stdout so the bench
    # harness can attribute per-phase disk cost per backend (much better
    # than the working-tree `du -sb` upper bound for ZFS/btrfs/AgentHarborFS).
    # The line format is:
    #   snapshot-usage:id=<id> used=<bytes|-> referenced=<bytes|-> captures_content=<0|1>
    # The harness parses it into per-phase snap_bytes maps. Captures-
    # content=0 marks metadata-only snapshots (the AgentHarborFS interpose
    # *transport*, not the kernel-mount/WinFsp one) where
    # any positive byte count would be misleading. We rewrite the leading
    # token to AH_BENCH_PHASE_SNAP_USAGE=<phase> so the harness can scope
    # the figure to the phase that just ended without needing to track
    # which snapshot ID belonged to which phase.
    local usage_line
    usage_line=$(grep '^snapshot-usage:' "$snap_out" 2>/dev/null | head -1)
    if [ -n "$usage_line" ]; then
      local trailing="${usage_line#snapshot-usage:}"
      printf 'AH_BENCH_PHASE_SNAP_USAGE=%s %s\n' "$label" "$trailing"
    fi
  else
    _ah_bench_log_snapshot "fail rc=$rc: $label :: $(head -c 200 "$snap_err" 2>/dev/null | tr -d '\n')"
  fi
  # Always succeed so the script keeps going even when snapshot creation
  # failed for some environmental reason.
  return 0
}

# ah_phase_step <name> <command...>
# Convenience wrapper around begin/end so single-command phases stay terse.
ah_phase_step() {
  local name="$1"
  shift
  ah_phase_begin "$name"
  "$@"
  local rc=$?
  ah_phase_end
  return $rc
}

# When the script exits early, make sure we don't leave a half-printed
# phase header dangling without an END marker — the harness expects each
# START to be paired with an END.
#
# The END marker alone is DANGEROUSLY ambiguous, though: a phase that
# died half-way through gets an END with a perfectly plausible elapsed
# time, so the harness report — and anyone reading it — sees "all phases
# completed" for a run that actually aborted mid-phase.  That misreading
# cost a full debugging cycle on the Nim bootstrap bench: `koch tools`
# failed, the trap emitted `AH_BENCH_PHASE_END=koch-tools elapsed=212.557`,
# and the failure was attributed to the *next* command in the script.
# So whenever the trap fires with a phase still open, shout about it on
# stderr with the real exit status.
_ah_bench_emit_end_on_exit() {
  local rc=$?
  if [ -n "$_ah_bench_phase_name" ]; then
    printf '\n=== ABORTED: phase %s was still active when the script exited (status %s) — its AH_BENCH_PHASE_END below is a trap artifact, NOT a completed phase ===\n' \
      "$_ah_bench_phase_name" "$rc" >&2
  fi
  ah_phase_end || true
  return $rc
}
trap _ah_bench_emit_end_on_exit EXIT
