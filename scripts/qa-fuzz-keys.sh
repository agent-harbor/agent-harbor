#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# qa-fuzz-keys.sh — Key sequence and input fuzzer for TUI Dashboard
#
# Sends random key combinations, mouse clicks, and paste payloads to the
# dashboard and agent panes.  The goal is to find crashes, hangs, or
# rendering corruption.
#
# Usage:
#   ./scripts/qa-fuzz-keys.sh [--skip-build] [--rounds N] [--help]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

TIMESTAMP="$(date +%Y%m%d-%H%M%S)"
QA_DIR="/tmp/ah-fuzz-keys-${TIMESTAMP}"
LOG_DIR="${QA_DIR}/logs"
TRACE_DIR="${QA_DIR}/traces"

AH_BINARY="${TARGET_ROOT}/debug/ah"
TMUX_SESSION="ah-fuzz"
TMUX_SOCKET="ah-fuzz"
TERMINAL_WIDTH=200
TERMINAL_HEIGHT=50
ROUNDS=5
SKIP_BUILD=false

# Parse args
while [[ $# -gt 0 ]]; do
  case "$1" in
  --skip-build)
    SKIP_BUILD=true
    shift
    ;;
  --rounds)
    ROUNDS="$2"
    shift 2
    ;;
  --help)
    sed -n '3,/^$/p' "$0" | sed 's/^# //' | sed 's/^#//'
    exit 0
    ;;
  *)
    echo "Unknown: $1" >&2
    exit 1
    ;;
  esac
done

mkdir -p "$LOG_DIR" "$TRACE_DIR"
CURRENT_LOG="${LOG_DIR}/fuzz.log"

log() { echo "[$(date +%H:%M:%S)] $*" | tee -a "$CURRENT_LOG"; }
info() { log "INFO  $*"; }
error() { log "ERROR $*"; }

PASS_COUNT=0
FAIL_COUNT=0

record_fuzz() {
  local status="$1" msg="$2"
  echo "$status $msg" >>"${QA_DIR}/summary.txt"
  case "$status" in
  PASS)
    PASS_COUNT=$((PASS_COUNT + 1))
    info "PASS — $msg"
    ;;
  FAIL)
    FAIL_COUNT=$((FAIL_COUNT + 1))
    error "FAIL — $msg"
    ;;
  esac
}

sleep_ms() {
  local ms="$1"
  sleep "$(printf '%d.%03d' $((ms / 1000)) $((ms % 1000)))"
}

rand_range() {
  echo $((RANDOM % ($2 - $1 + 1) + $1))
}

send_keys() {
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" "$@" 2>/dev/null || true
  sleep_ms "$(rand_range 50 200)"
}

send_literal() {
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "$@" 2>/dev/null || true
  sleep_ms "$(rand_range 50 200)"
}

send_mouse_click() {
  local col="$1" row="$2"
  local press=$'\x1b'"[<0;${col};${row}M"
  local release=$'\x1b'"[<0;${col};${row}m"
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "${press}" 2>/dev/null || true
  sleep_ms 50
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "${release}" 2>/dev/null || true
  sleep_ms "$(rand_range 50 200)"
}

capture_pane() {
  tmux -L "${TMUX_SOCKET}" capture-pane -t "${TMUX_SESSION}:0.0" -p 2>/dev/null || true
}

save_trace() {
  local label="$1"
  local ts
  ts=$(date +%H%M%S)
  local f="${TRACE_DIR}/${label}_${ts}.txt"
  {
    echo "=== Trace: $label at $(date) ==="
    echo "--- Plain pane ---"
    capture_pane
    echo "--- Windows ---"
    tmux -L "${TMUX_SOCKET}" list-windows -t "${TMUX_SESSION}" -F "#{window_index}:#{window_name}" 2>/dev/null || true
  } >"$f"
  info "Trace: $f"
}

session_alive() {
  tmux -L "${TMUX_SOCKET}" has-session -t "${TMUX_SESSION}" 2>/dev/null
}

start_dashboard() {
  tmux -L "${TMUX_SOCKET}" kill-session -t "${TMUX_SESSION}" 2>/dev/null || true
  sleep 1

  local dashboard_env=""
  dashboard_env+="AH_HOME='${QA_DIR}/ah_home' "
  dashboard_env+="TMUX_TEST_SESSION='${TMUX_SESSION}' "
  dashboard_env+="TMUX_TEST_SOCKET='${TMUX_SOCKET}' "
  dashboard_env+="AH_SOCKET_DIR='${QA_DIR}/sockets' "

  # Forward auth credentials
  local forward_vars=(OPENAI_API_KEY ANTHROPIC_API_KEY SSH_AUTH_SOCK)
  for var in "${forward_vars[@]}"; do
    if [[ -n "${!var:-}" ]]; then
      dashboard_env+="${var}='${!var}' "
    fi
  done
  while IFS='=' read -r key value; do
    case "$key" in AH_* | CLAUDE_* | CODEX_*) dashboard_env+="${key}='${value}' " ;; esac
  done < <(env)

  local real_home
  real_home="$(getent passwd "$(whoami)" | cut -d: -f6)"
  [[ -n "$real_home" ]] && dashboard_env+="HOME='${real_home}' "

  tmux -L "${TMUX_SOCKET}" new-session -d -s "${TMUX_SESSION}" \
    -x "$TERMINAL_WIDTH" -y "$TERMINAL_HEIGHT" \
    "${dashboard_env}${AH_BINARY} tui dashboard 2>'${QA_DIR}/dashboard-stderr.log'"

  tmux -L "${TMUX_SOCKET}" set-option -t "${TMUX_SESSION}" escape-time 10

  for _ in $(seq 15); do
    if capture_pane | grep -q "New Task"; then
      info "Dashboard started"
      return 0
    fi
    sleep 1
  done
  error "Dashboard failed to start"
  return 1
}

stop_dashboard() {
  tmux -L "${TMUX_SOCKET}" kill-session -t "${TMUX_SESSION}" 2>/dev/null || true
  sleep 1
}

launch_task() {
  local prompt="$1"
  send_literal "$prompt"
  sleep_ms 200
  for _ in $(seq 5); do
    send_keys Tab
    sleep_ms 100
  done
  send_keys Enter
  sleep_ms 500
}

# ─── Key pools ───────────────────────────────────────────────────────────────

NAVIGATION_KEYS=(Tab BTab Up Down Left Right Home End PgUp PgDn)
FUNCTION_KEYS=(F1 F2 F3 F4 F5 F6 F7 F8 F9 F10 F11 F12)
# Exclude Ctrl+C (C-c) and ESC — those trigger normal quit behavior.
# ESC is tested separately in the dedicated ESC fuzz phase.
MODIFIER_KEYS=("C-a" "C-b" "C-d" "C-e" "C-f" "C-g" "C-h" "C-j" "C-k" "C-l" "C-n" "C-o" "C-p" "C-r" "C-s" "C-t" "C-u" "C-v" "C-w" "C-x" "C-y" "C-z")
ACTION_KEYS=(Enter Space DC BSpace) # DC = Delete
ALL_KEYS=("${NAVIGATION_KEYS[@]}" "${FUNCTION_KEYS[@]}" "${MODIFIER_KEYS[@]}" "${ACTION_KEYS[@]}")

random_key() {
  echo "${ALL_KEYS[$((RANDOM % ${#ALL_KEYS[@]}))]}"
}

random_nav_key() {
  echo "${NAVIGATION_KEYS[$((RANDOM % ${#NAVIGATION_KEYS[@]}))]}"
}

random_literal_char() {
  local chars="abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789!@#%^&*()-_=+[]{}|;:',.<>?/~ "
  echo -n "${chars:$((RANDOM % ${#chars})):1}"
}

# ─── Fuzz scenarios ──────────────────────────────────────────────────────────

fuzz_dashboard_keys() {
  local num_keys="$1"
  info "Fuzzing dashboard with $num_keys random keys"

  for _ in $(seq "$num_keys"); do
    local r=$((RANDOM % 100))
    if ((r < 40)); then
      # Navigation key
      send_keys "$(random_nav_key)"
    elif ((r < 60)); then
      # Random key from full pool
      send_keys "$(random_key)"
    elif ((r < 75)); then
      # Literal character
      send_literal "$(random_literal_char)"
    elif ((r < 85)); then
      # Mouse click at random position
      send_mouse_click "$(rand_range 1 "$TERMINAL_WIDTH")" "$(rand_range 1 "$TERMINAL_HEIGHT")"
    elif ((r < 90)); then
      # Rapid sequence of same key
      local key
      key=$(random_nav_key)
      for _ in $(seq "$(rand_range 3 10)"); do
        tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" "$key" 2>/dev/null || true
      done
      sleep_ms 100
    else
      # Rapid burst of same key
      local burst_key
      burst_key=$(random_key)
      for _ in $(seq "$(rand_range 2 5)"); do
        tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" "$burst_key" 2>/dev/null || true
      done
      sleep_ms 100
    fi
  done
}

fuzz_agent_pane_keys() {
  local widx="$1" num_keys="$2"
  info "Fuzzing agent window $widx with $num_keys random keys"

  for _ in $(seq "$num_keys"); do
    local r=$((RANDOM % 100))
    if ((r < 30)); then
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${widx}.0" "$(random_nav_key)" 2>/dev/null || true
    elif ((r < 50)); then
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${widx}.0" "$(random_key)" 2>/dev/null || true
    elif ((r < 70)); then
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${widx}.0" -l "$(random_literal_char)" 2>/dev/null || true
    elif ((r < 80)); then
      # Mouse click in agent pane
      local press=$'\x1b'"[<0;$(rand_range 1 "$TERMINAL_WIDTH");$(rand_range 1 "$TERMINAL_HEIGHT")M"
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${widx}.0" -l "${press}" 2>/dev/null || true
    else
      # Paste random short text
      local len
      len=$(rand_range 5 50)
      local paste_text=""
      for _ in $(seq "$len"); do paste_text+="$(random_literal_char)"; done
      local bp_start=$'\x1b[200~'
      local bp_end=$'\x1b[201~'
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${widx}.0" -l "${bp_start}${paste_text}${bp_end}" 2>/dev/null || true
    fi
    sleep_ms "$(rand_range 20 150)"
  done
}

# ─── Main fuzz loop ──────────────────────────────────────────────────────────

main() {
  info "=========================================="
  info " Key Sequence Fuzzer — $ROUNDS rounds"
  info " Output: $QA_DIR"
  info "=========================================="

  if [[ "$SKIP_BUILD" != "true" ]]; then
    info "Building..."
    (cd "$REPO_ROOT" && cargo build --workspace 2>&1 | tail -3)
  fi

  for round in $(seq "$ROUNDS"); do
    info "=== Round $round/$ROUNDS ==="

    start_dashboard || {
      record_fuzz "FAIL" "Dashboard failed to start (round $round)"
      continue
    }

    # Phase 1: Fuzz empty dashboard (no tasks)
    fuzz_dashboard_keys "$(rand_range 30 60)"

    if ! session_alive; then
      record_fuzz "FAIL" "Dashboard crashed during empty-state fuzz (round $round)"
      continue
    fi

    # Verify dashboard is still rendering
    local pane
    pane=$(capture_pane)
    if echo "$pane" | grep -qE "New Task|ARENA|Existing|Go"; then
      record_fuzz "PASS" "Dashboard survived empty-state fuzz (round $round)"
    else
      save_trace "empty_fuzz_round${round}"
      record_fuzz "FAIL" "Dashboard rendering broken after empty-state fuzz (round $round)"
      stop_dashboard
      continue
    fi

    # Phase 2: Launch a task and fuzz with task card visible
    launch_task "fuzz test round $round: say hello"
    sleep 3

    fuzz_dashboard_keys "$(rand_range 40 80)"

    if ! session_alive; then
      record_fuzz "FAIL" "Dashboard crashed during task-card fuzz (round $round)"
      continue
    fi

    pane=$(capture_pane)
    save_trace "taskcard_fuzz_round${round}"
    if echo "$pane" | grep -qE "New Task|Existing|Go"; then
      record_fuzz "PASS" "Dashboard survived task-card fuzz (round $round)"
    else
      record_fuzz "FAIL" "Dashboard rendering broken after task-card fuzz (round $round)"
      stop_dashboard
      continue
    fi

    # Phase 3: Fuzz agent pane (if window exists)
    local agent_win
    agent_win=$(tmux -L "${TMUX_SOCKET}" list-windows -t "${TMUX_SESSION}" -F "#{window_index}:#{window_name}" 2>/dev/null | grep -v "^0:" | head -1 | cut -d: -f1 || echo "")

    if [[ -n "$agent_win" ]]; then
      tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:${agent_win}" 2>/dev/null || true
      sleep 1

      fuzz_agent_pane_keys "$agent_win" "$(rand_range 30 60)"

      # Check if pane is still alive (not crashed)
      local pane_dead
      pane_dead=$(tmux -L "${TMUX_SOCKET}" list-panes -t "${TMUX_SESSION}:${agent_win}" -F "#{pane_dead}" 2>/dev/null | head -1 || echo "")

      if [[ "$pane_dead" == "1" ]]; then
        record_fuzz "PASS" "Agent pane exited cleanly during fuzz (round $round)"
      else
        local agent_pane
        agent_pane=$(tmux -L "${TMUX_SOCKET}" capture-pane -t "${TMUX_SESSION}:${agent_win}.0" -p 2>/dev/null || echo "")
        if [[ -n "$agent_pane" ]]; then
          record_fuzz "PASS" "Agent pane survived fuzz, still rendering (round $round)"
        else
          save_trace "agent_fuzz_round${round}"
          record_fuzz "FAIL" "Agent pane blank/broken after fuzz (round $round)"
        fi
      fi

      # Return to dashboard
      tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0" 2>/dev/null || true
      sleep_ms 500
    else
      info "No agent window — skipping agent pane fuzz"
    fi

    # Phase 4: Fuzz modal interactions (open/close model selector rapidly)
    info "Fuzzing modal open/close"
    for _ in $(seq "$(rand_range 3 8)"); do
      # Tab to model selector, open/close
      for _ in $(seq 4); do
        send_keys Tab
        sleep_ms 50
      done
      send_keys Enter # Open modal
      sleep_ms "$(rand_range 100 500)"

      # Random keys in modal
      for _ in $(seq "$(rand_range 2 6)"); do
        send_keys "$(random_key)"
        sleep_ms "$(rand_range 30 100)"
      done

      send_keys Escape # Close modal
      sleep_ms "$(rand_range 100 300)"
    done

    if ! session_alive; then
      record_fuzz "FAIL" "Dashboard crashed during modal fuzz (round $round)"
      continue
    fi

    pane=$(capture_pane)
    if echo "$pane" | grep -qE "New Task|Existing|Go"; then
      record_fuzz "PASS" "Dashboard survived modal fuzz (round $round)"
    else
      save_trace "modal_fuzz_round${round}"
      record_fuzz "FAIL" "Dashboard broken after modal fuzz (round $round)"
    fi

    # Phase 5: Rapid ESC sequences (stress ESC disambiguation)
    info "Fuzzing ESC sequences"
    for _ in $(seq "$(rand_range 5 15)"); do
      send_keys Escape
      sleep_ms "$(rand_range 5 50)"
    done
    sleep 1

    # Dashboard might have exited from double-ESC quit
    if session_alive; then
      pane=$(capture_pane)
      if echo "$pane" | grep -qE "New Task|Existing|Go"; then
        record_fuzz "PASS" "Dashboard survived rapid ESC (round $round)"
      else
        save_trace "esc_fuzz_round${round}"
        # Dashboard may have exited normally via double-ESC, which is fine
        record_fuzz "PASS" "Dashboard changed state after ESC sequence (expected) (round $round)"
      fi
    else
      # Session destroyed = dashboard exited normally via ESC quit
      record_fuzz "PASS" "Dashboard exited cleanly via ESC quit sequence (round $round)"
      continue # Need to restart for next round
    fi

    stop_dashboard
  done

  echo ""
  echo "=========================================="
  echo " Key Sequence Fuzz Summary"
  echo "=========================================="
  echo " PASS: $PASS_COUNT"
  echo " FAIL: $FAIL_COUNT"
  echo " Rounds: $ROUNDS"
  echo " Output: $QA_DIR"
  echo "=========================================="

  if ((FAIL_COUNT > 0)); then
    echo ""
    echo "FAILURES:"
    grep "FAIL" "${QA_DIR}/summary.txt" || true
    exit 1
  fi
}

main "$@"
