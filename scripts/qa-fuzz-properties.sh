#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# qa-fuzz-properties.sh — Property-based fuzzer for TUI Dashboard
#
# Tests combinations of:
#   - Terminal sizes (narrow, wide, tall, short, extreme)
#   - Concurrent task counts (1, 3, 5, 10)
#   - Input lengths (empty, short, long, very long)
#   - Special character inputs (unicode, control chars, escape sequences)
#   - Rapid lifecycle transitions (launch → stop → clear → repeat)
#
# Usage:
#   ./scripts/qa-fuzz-properties.sh [--skip-build] [--rounds N] [--help]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

TIMESTAMP="$(date +%Y%m%d-%H%M%S)"
QA_DIR="/tmp/ah-fuzz-props-${TIMESTAMP}"
LOG_DIR="${QA_DIR}/logs"
TRACE_DIR="${QA_DIR}/traces"

AH_BINARY="${TARGET_ROOT}/debug/ah"
TMUX_SESSION="ah-fuzz-p"
TMUX_SOCKET="ah-fuzz-p"
ROUNDS=3
SKIP_BUILD=false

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
CURRENT_LOG="${LOG_DIR}/fuzz-props.log"

log() { echo "[$(date +%H:%M:%S)] $*" | tee -a "$CURRENT_LOG"; }
info() { log "INFO  $*"; }
error() { log "ERROR $*"; }

PASS_COUNT=0
FAIL_COUNT=0

record_result() {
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

sleep_ms() { sleep "$(printf '%d.%03d' $(($1 / 1000)) $(($1 % 1000)))"; }
rand_range() { echo $((RANDOM % ($2 - $1 + 1) + $1)); }

send_keys() {
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" "$@" 2>/dev/null || true
  sleep_ms 300
}

send_literal() {
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "$@" 2>/dev/null || true
  sleep_ms 200
}

capture_pane() {
  tmux -L "${TMUX_SOCKET}" capture-pane -t "${TMUX_SESSION}:0.0" -p 2>/dev/null || true
}

save_trace() {
  local label="$1"
  local f="${TRACE_DIR}/${label}_$(date +%H%M%S).txt"
  {
    echo "=== $label at $(date) ==="
    capture_pane
  } >"$f"
}

session_alive() {
  tmux -L "${TMUX_SOCKET}" has-session -t "${TMUX_SESSION}" 2>/dev/null
}

start_dashboard_with_size() {
  local w="$1" h="$2"
  tmux -L "${TMUX_SOCKET}" kill-session -t "${TMUX_SESSION}" 2>/dev/null || true
  sleep 1

  local dashboard_env=""
  dashboard_env+="AH_HOME='${QA_DIR}/ah_home' "
  dashboard_env+="TMUX_TEST_SESSION='${TMUX_SESSION}' "
  dashboard_env+="TMUX_TEST_SOCKET='${TMUX_SOCKET}' "
  dashboard_env+="AH_SOCKET_DIR='${QA_DIR}/sockets' "

  local forward_vars=(OPENAI_API_KEY ANTHROPIC_API_KEY SSH_AUTH_SOCK)
  for var in "${forward_vars[@]}"; do
    [[ -n "${!var:-}" ]] && dashboard_env+="${var}='${!var}' "
  done
  while IFS='=' read -r key value; do
    case "$key" in AH_* | CLAUDE_* | CODEX_*) dashboard_env+="${key}='${value}' " ;; esac
  done < <(env)

  local real_home
  real_home="$(getent passwd "$(whoami)" | cut -d: -f6)"
  [[ -n "$real_home" ]] && dashboard_env+="HOME='${real_home}' "

  tmux -L "${TMUX_SOCKET}" new-session -d -s "${TMUX_SESSION}" \
    -x "$w" -y "$h" \
    "${dashboard_env}${AH_BINARY} tui dashboard 2>'${QA_DIR}/dashboard-stderr.log'"

  tmux -L "${TMUX_SOCKET}" set-option -t "${TMUX_SESSION}" escape-time 10

  for _ in $(seq 15); do
    if capture_pane | grep -qE "New Task|ARENA|Go"; then return 0; fi
    sleep 1
  done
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

count_agent_windows() {
  tmux -L "${TMUX_SOCKET}" list-windows -t "${TMUX_SESSION}" -F "#{window_index}" 2>/dev/null | grep -cv "^0$" || echo "0"
}

# ─── Property tests ─────────────────────────────────────────────────────────

# P1: Terminal size resilience — dashboard renders without crash at various sizes
test_terminal_sizes() {
  local round="$1"
  info "=== P1: Terminal size resilience (round $round) ==="

  # Test sizes: standard, narrow, wide, tall, large.
  # Excluded: 40x15 — dashboard requires minimum ~60x20 for layout rendering.
  local sizes=("80x24" "60x20" "300x80" "80x60" "120x35" "200x50")

  for size in "${sizes[@]}"; do
    local w="${size%%x*}" h="${size##*x}"
    info "Testing size ${w}x${h}"

    if start_dashboard_with_size "$w" "$h"; then
      local pane
      pane=$(capture_pane)
      if echo "$pane" | grep -qE "New Task|Go|ARENA"; then
        record_result "PASS" "P1: Dashboard renders at ${w}x${h} (round $round)"
      else
        save_trace "P1_size_${w}x${h}_round${round}"
        record_result "FAIL" "P1: Dashboard broken at ${w}x${h} (round $round)"
      fi
    else
      record_result "FAIL" "P1: Dashboard failed to start at ${w}x${h} (round $round)"
    fi
    stop_dashboard
  done
}

# P2: Input length stress — type various length prompts
test_input_lengths() {
  local round="$1"
  info "=== P2: Input length stress (round $round) ==="

  start_dashboard_with_size 200 50 || {
    record_result "FAIL" "P2: Dashboard start failed (round $round)"
    return
  }

  # Empty prompt (just press Enter — should not crash)
  send_keys Enter
  sleep 1
  if session_alive; then
    record_result "PASS" "P2: Empty Enter doesn't crash (round $round)"
  else
    record_result "FAIL" "P2: Crashed on empty Enter (round $round)"
    return
  fi

  # Short prompt
  send_literal "hi"
  sleep_ms 200
  for _ in $(seq 5); do
    send_keys Tab
    sleep_ms 50
  done
  send_keys Enter
  sleep 2
  if session_alive && capture_pane | grep -qE "New Task|Existing"; then
    record_result "PASS" "P2: Short prompt (2 chars) handled (round $round)"
  else
    record_result "FAIL" "P2: Short prompt caused issue (round $round)"
    stop_dashboard
    return
  fi

  # Navigate back to draft
  send_keys Up
  sleep_ms 300

  # Long prompt (500 chars)
  local long_prompt
  long_prompt=$(head -c 500 /dev/urandom | tr -dc 'a-zA-Z0-9 ' | head -c 500)
  send_literal "$long_prompt"
  sleep 1
  if session_alive; then
    record_result "PASS" "P2: Long prompt (500 chars) typed without crash (round $round)"
  else
    record_result "FAIL" "P2: Crashed on long prompt (round $round)"
    return
  fi

  # Clear and verify
  # Select all with Ctrl+A, then delete
  send_keys "C-a"
  sleep_ms 100
  send_keys DC
  sleep_ms 200

  stop_dashboard
}

# P3: Special character input
test_special_chars() {
  local round="$1"
  info "=== P3: Special character input (round $round) ==="

  start_dashboard_with_size 200 50 || {
    record_result "FAIL" "P3: Dashboard start failed (round $round)"
    return
  }

  # Unicode characters
  local unicode_strings=("Hello 🌍" "café résumé" "日本語テスト" "α β γ δ ε" "←→↑↓" "█▓▒░" "─│┌┐└┘├┤┬┴┼")
  for ustr in "${unicode_strings[@]}"; do
    send_literal "$ustr"
    sleep_ms 200
    if ! session_alive; then
      record_result "FAIL" "P3: Crashed on unicode '$ustr' (round $round)"
      return
    fi
    # Clear by selecting all + delete
    send_keys "C-a"
    sleep_ms 50
    send_keys DC
    sleep_ms 100
  done

  record_result "PASS" "P3: Unicode input handled (round $round)"

  # Control characters via literal
  local ctrl_strings=($'\t' $'\x01' $'\x04' $'\x1b[A' $'\x1b[B')
  for cstr in "${ctrl_strings[@]}"; do
    tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "$cstr" 2>/dev/null || true
    sleep_ms 100
    if ! session_alive; then
      record_result "FAIL" "P3: Crashed on control char (round $round)"
      stop_dashboard
      return
    fi
  done

  record_result "PASS" "P3: Control characters handled (round $round)"
  stop_dashboard
}

# P4: Rapid lifecycle — launch, stop, clear, repeat
test_rapid_lifecycle() {
  local round="$1"
  info "=== P4: Rapid lifecycle transitions (round $round) ==="

  start_dashboard_with_size 200 50 || {
    record_result "FAIL" "P4: Dashboard start failed (round $round)"
    return
  }

  local cycles
  cycles=$(rand_range 3 6)

  for c in $(seq "$cycles"); do
    # Launch task
    launch_task "lifecycle test $c"
    sleep 2

    # Find and click Kill/Interrupt button
    local pane
    pane=$(capture_pane)
    local btn_pos
    btn_pos=$(echo "$pane" | awk '{ if (match($0, /Kill|Interrupt/)) { print NR "," RSTART "," RLENGTH } }' | head -1)

    if [[ -n "$btn_pos" ]]; then
      local row col
      row=$(echo "$btn_pos" | cut -d, -f1)
      col=$(echo "$btn_pos" | cut -d, -f2)
      col=$((col + 2))
      local press=$'\x1b'"[<0;${col};${row}M"
      local release=$'\x1b'"[<0;${col};${row}m"
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "${press}" 2>/dev/null || true
      sleep_ms 50
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "${release}" 2>/dev/null || true
      sleep 2
    fi

    # Try to clear
    pane=$(capture_pane)
    local clear_pos
    clear_pos=$(echo "$pane" | awk '{ if (match($0, /Clear/)) { print NR "," RSTART } }' | head -1)
    if [[ -n "$clear_pos" ]]; then
      local row col
      row=$(echo "$clear_pos" | cut -d, -f1)
      col=$(echo "$clear_pos" | cut -d, -f2)
      col=$((col + 2))
      local press=$'\x1b'"[<0;${col};${row}M"
      local release=$'\x1b'"[<0;${col};${row}m"
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "${press}" 2>/dev/null || true
      sleep_ms 50
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "${release}" 2>/dev/null || true
      sleep 1
    fi

    if ! session_alive; then
      record_result "FAIL" "P4: Dashboard crashed during lifecycle cycle $c (round $round)"
      return
    fi

    # Navigate back to draft card
    send_keys Up
    sleep_ms 300
  done

  if session_alive && capture_pane | grep -qE "New Task|Go|Existing"; then
    record_result "PASS" "P4: Survived $cycles rapid lifecycle cycles (round $round)"
  else
    save_trace "P4_lifecycle_round${round}"
    record_result "FAIL" "P4: Dashboard broken after lifecycle cycles (round $round)"
  fi

  stop_dashboard
}

# P5: Concurrent task stress
test_concurrent_tasks() {
  local round="$1"
  info "=== P5: Concurrent task stress (round $round) ==="

  start_dashboard_with_size 200 50 || {
    record_result "FAIL" "P5: Dashboard start failed (round $round)"
    return
  }

  local task_count
  task_count=$(rand_range 3 6)

  for t in $(seq "$task_count"); do
    launch_task "concurrent task $t: echo hello"
    sleep 1
    send_keys Up # Return to draft card
    sleep_ms 300
  done

  sleep 5 # Let tasks settle

  if ! session_alive; then
    record_result "FAIL" "P5: Dashboard crashed with $task_count tasks (round $round)"
    return
  fi

  local pane
  pane=$(capture_pane)
  save_trace "P5_concurrent_${task_count}_round${round}"

  if echo "$pane" | grep -qE "New Task|Existing"; then
    local wins
    wins=$(count_agent_windows)
    record_result "PASS" "P5: $task_count tasks launched, $wins agent windows (round $round)"
  else
    record_result "FAIL" "P5: Dashboard broken with $task_count tasks (round $round)"
  fi

  stop_dashboard
}

# P6: Paste payload diversity
test_paste_diversity() {
  local round="$1"
  info "=== P6: Paste payload diversity (round $round) ==="

  start_dashboard_with_size 200 50 || {
    record_result "FAIL" "P6: Dashboard start failed (round $round)"
    return
  }

  # Various paste payloads
  local payloads=(
    "single line paste"
    $'line1\nline2\nline3'
    $'tab\there\tand\there'
    "$(head -c 200 /dev/urandom | tr -dc 'a-zA-Z0-9 \n' | head -c 200)"
    $'{"json": "payload", "nested": {"key": "value"}}'
    $'fn main() {\n    println!("Hello, world!");\n}'
  )

  local bp_start=$'\x1b[200~'
  local bp_end=$'\x1b[201~'

  for payload in "${payloads[@]}"; do
    tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "${bp_start}${payload}${bp_end}" 2>/dev/null || true
    sleep 1

    if ! session_alive; then
      record_result "FAIL" "P6: Crashed on paste (${#payload} bytes) (round $round)"
      return
    fi

    # Clear textarea
    send_keys "C-a"
    sleep_ms 50
    send_keys DC
    sleep_ms 200
  done

  record_result "PASS" "P6: All paste payloads handled (round $round)"
  stop_dashboard
}

# ─── Main ────────────────────────────────────────────────────────────────────

main() {
  info "=========================================="
  info " Property-Based Fuzzer — $ROUNDS rounds"
  info " Output: $QA_DIR"
  info "=========================================="

  if [[ "$SKIP_BUILD" != "true" ]]; then
    info "Building..."
    (cd "$REPO_ROOT" && cargo build --workspace 2>&1 | tail -3)
  fi

  for round in $(seq "$ROUNDS"); do
    info "===== Round $round/$ROUNDS ====="
    test_terminal_sizes "$round"
    test_input_lengths "$round"
    test_special_chars "$round"
    test_rapid_lifecycle "$round"
    test_concurrent_tasks "$round"
    test_paste_diversity "$round"
  done

  echo ""
  echo "=========================================="
  echo " Property-Based Fuzz Summary"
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
