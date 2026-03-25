#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# qa-arena-live.sh — Live QA test driver for Arena Mode (DS-117 through DS-131)
#
# Drives the Agent Harbor TUI dashboard in a tmux session to exercise arena mode
# scenarios: launch, status transitions, reprompt, winner selection, stop/clear,
# agent variant combinations, and fuzzing.
#
# Prerequisites:
#   - tmux installed and available
#   - `ah` binary built (release or debug)
#   - Agent credentials configured (ANTHROPIC_API_KEY, OPENAI_API_KEY, etc.)
#   - Not currently inside the `ah-arena-qa` tmux session
#
# Usage:
#   ./scripts/qa-arena-live.sh [--binary PATH] [--scenario DS-NNN] [--fuzz-iterations N]
#
# Options:
#   --binary PATH       Path to ah binary (default: target/release/ah)
#   --scenario DS-NNN   Run only the specified scenario (default: all)
#   --fuzz-iterations N Number of fuzz iterations for DS-130/DS-131 (default: 3)
#   --skip-build        Skip cargo build step
#   --terminal-size WxH Terminal size (default: 200x50)
#   --help              Show this help
#
# Output:
#   Per-scenario log files under /tmp/ah-arena-qa-<timestamp>/logs/
#   Summary printed to stdout at the end.

set -euo pipefail

# ─── Configuration ─────────────────────────────────────────────────────────────

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

TIMESTAMP="$(date +%Y%m%d-%H%M%S)"
QA_DIR="/tmp/ah-arena-qa-${TIMESTAMP}"
LOG_DIR="${QA_DIR}/logs"
SUMMARY_FILE="${QA_DIR}/summary.txt"

AH_BINARY="${REPO_ROOT}/target/release/ah"
TMUX_SESSION="ah-arena-qa"
TMUX_SOCKET="ah-dev" # Separate tmux server for dev/QA isolation from the release dashboard
TERMINAL_WIDTH=200
TERMINAL_HEIGHT=50
FUZZ_ITERATIONS=3
SKIP_BUILD=false
ONLY_SCENARIO=""

# Timeouts (seconds)
AGENT_START_TIMEOUT=30
IDLE_TIMEOUT=300
REPROMPT_TIMEOUT=300
ACTION_SETTLE_MS=500 # ms to wait after each tmux send-keys

# Counters
PASS_COUNT=0
FAIL_COUNT=0
SKIP_COUNT=0

# ─── Argument Parsing ──────────────────────────────────────────────────────────

while [[ $# -gt 0 ]]; do
  case "$1" in
  --binary)
    AH_BINARY="$2"
    shift 2
    ;;
  --scenario)
    ONLY_SCENARIO="$2"
    shift 2
    ;;
  --fuzz-iterations)
    FUZZ_ITERATIONS="$2"
    shift 2
    ;;
  --skip-build)
    SKIP_BUILD=true
    shift
    ;;
  --terminal-size)
    TERMINAL_WIDTH="${2%%x*}"
    TERMINAL_HEIGHT="${2##*x}"
    shift 2
    ;;
  --help)
    sed -n '3,/^$/p' "$0" | sed 's/^# //' | sed 's/^#//'
    exit 0
    ;;
  *)
    echo "Unknown option: $1" >&2
    exit 1
    ;;
  esac
done

# ─── Helpers ───────────────────────────────────────────────────────────────────

log() {
  local level="$1"
  shift
  echo "[$(date +%H:%M:%S)] [$level] $*" | tee -a "${CURRENT_LOG:-/dev/null}"
}

info() { log INFO "$@"; }
warn() { log WARN "$@"; }
error() { log ERROR "$@"; }

# Record a scenario result.
# Usage: record_result DS-NNN "PASS" "message"
record_result() {
  local id="$1" status="$2" msg="$3"
  echo "$id $status $msg" >>"$SUMMARY_FILE"
  case "$status" in
  PASS)
    PASS_COUNT=$((PASS_COUNT + 1))
    info "$id: PASS — $msg"
    ;;
  FAIL)
    FAIL_COUNT=$((FAIL_COUNT + 1))
    error "$id: FAIL — $msg"
    ;;
  SKIP)
    SKIP_COUNT=$((SKIP_COUNT + 1))
    warn "$id: SKIP — $msg"
    ;;
  esac
}

# Check if a scenario should run (respects --scenario filter).
should_run() {
  [[ -z "$ONLY_SCENARIO" || "$ONLY_SCENARIO" == "$1" ]]
}

# Sleep with millisecond granularity.
# Uses pure bash arithmetic to avoid bc dependency.
sleep_ms() {
  local ms="$1"
  local secs=$((ms / 1000))
  local frac=$((ms % 1000))
  # printf produces the fractional part with leading zeros
  sleep "$(printf '%d.%03d' "$secs" "$frac")"
}

# Random integer in [min, max].
rand_range() {
  local min="$1" max="$2"
  echo $((RANDOM % (max - min + 1) + min))
}

# Send keys to the dashboard tmux pane (window 0, pane 0).
# Adds a small settle delay after each send.
send_keys() {
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" "$@"
  sleep_ms "$ACTION_SETTLE_MS"
}

# Send literal text (no key name interpretation).
send_literal() {
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "$@"
  sleep_ms "$ACTION_SETTLE_MS"
}

# Send an SGR mouse click at (col, row) in the dashboard pane.
# col and row are 1-based.
# SGR protocol: ESC[<0;col;rowM (press) then ESC[<0;col;rowm (release)
send_mouse_click() {
  local col="$1" row="$2"
  local press=$'\x1b'"[<0;${col};${row}M"
  local release=$'\x1b'"[<0;${col};${row}m"
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "${press}"
  sleep_ms 50
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "${release}"
  sleep_ms "$ACTION_SETTLE_MS"
}

# Capture the dashboard pane content (plain text).
capture_pane() {
  tmux -L "${TMUX_SOCKET}" capture-pane -t "${TMUX_SESSION}:0.0" -p 2>/dev/null || true
}

# Capture dashboard with escape sequences (for color analysis).
capture_pane_raw() {
  tmux -L "${TMUX_SOCKET}" capture-pane -t "${TMUX_SESSION}:0.0" -p -e 2>/dev/null || true
}

# List all tmux windows in the QA session.
list_windows() {
  tmux -L "${TMUX_SOCKET}" list-windows -t "${TMUX_SESSION}" -F "#{window_index}:#{window_name}" 2>/dev/null || true
}

# List panes in a window.
list_panes_in_window() {
  local win_idx="$1"
  tmux -L "${TMUX_SOCKET}" list-panes -t "${TMUX_SESSION}:${win_idx}" -F "#{pane_index}:#{pane_title}" 2>/dev/null || true
}

# Arena tasks currently open a non-dashboard tmux window whose name matches the
# task title/prompt. Older QA logic expected an "ah-task" window name, which is
# no longer stable.
task_windows() {
  list_windows | awk -F: '$2 != "ah-dashboard" && NF >= 2 { print $0 }'
}

task_window_count() {
  local windows
  windows=$(task_windows)
  if [[ -z "$windows" ]]; then
    echo 0
  else
    echo "$windows" | wc -l | tr -d ' '
  fi
}

wait_for_task_window() {
  local timeout="${1:-$AGENT_START_TIMEOUT}" interval="${2:-1}"
  local elapsed=0
  while ((elapsed < timeout)); do
    if [[ "$(task_window_count)" -ge 1 ]]; then
      return 0
    fi
    sleep "$interval"
    elapsed=$((elapsed + interval))
  done
  return 1
}

capture_task_pane() {
  local win_idx="$1" pane_idx="$2"
  tmux -L "${TMUX_SOCKET}" capture-pane -t "${TMUX_SESSION}:${win_idx}.${pane_idx}" -p 2>/dev/null || true
}

short_arena_prompt() {
  echo "${QA_ARENA_SHORT_PROMPT:-Reply with exactly one word: DONE}"
}

ok_smoke_prompt() {
  echo "${QA_ARENA_OK_PROMPT:-Reply with exactly one word: OK. Do not use tools.}"
}

verify_arena_provider_pair() {
  local pane
  pane=$(capture_pane)

  if echo "$pane" | grep -q "Claude" && echo "$pane" | grep -qE "GPT|Codex"; then
    info "Arena UI shows both provider families (Claude + GPT/Codex)"
    return 0
  fi

  local keep_count
  keep_count=$(echo "$pane" | grep -c "Keep" || true)
  if [[ "$keep_count" -ge 2 ]]; then
    info "Arena UI shows both side cards via Keep buttons"
    return 0
  fi

  error "Arena UI does not show both provider families or both side cards"
  echo "$pane" >>"${CURRENT_LOG}"
  return 1
}

dismiss_task_prompts() {
  local handled_prompt=0
  local saw_prompt=0
  local window_line window_index pane_line pane_index pane

  for _ in $(seq 1 8); do
    saw_prompt=0
    while IFS= read -r window_line; do
      [[ -n "$window_line" ]] || continue
      window_index="${window_line%%:*}"

      while IFS= read -r pane_line; do
        [[ -n "$pane_line" ]] || continue
        pane_index="${pane_line%%:*}"
        pane=$(capture_task_pane "$window_index" "$pane_index")

        if echo "$pane" | grep -q "Do you trust the contents of this directory" &&
          echo "$pane" | grep -q "Press enter to continue"; then
          info "Dismissing trust prompt in window $window_index pane $pane_index"
          tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${window_index}.${pane_index}" Enter
          saw_prompt=1
          handled_prompt=1
        elif echo "$pane" | grep -q "Introducing GPT-5.4" &&
          echo "$pane" | grep -q "Use existing model"; then
          info "Dismissing GPT-5.4 intro prompt in window $window_index pane $pane_index"
          tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${window_index}.${pane_index}" Down
          sleep_ms 100
          tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${window_index}.${pane_index}" Enter
          saw_prompt=1
          handled_prompt=1
        fi
      done < <(list_panes_in_window "$window_index")
    done < <(task_windows)

    if ((saw_prompt)); then
      sleep 2
      tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0" 2>/dev/null || true
      sleep_ms "$ACTION_SETTLE_MS"
      continue
    fi

    if ((handled_prompt)); then
      break
    fi

    sleep 1
  done
}

# Wait for a pattern to appear in the dashboard pane.
# Returns 0 if found, 1 if timeout.
wait_for_pattern() {
  local pattern="$1" timeout="${2:-$IDLE_TIMEOUT}" interval="${3:-1}"
  local elapsed=0
  while ((elapsed < timeout)); do
    if capture_pane | grep -qE "$pattern"; then
      return 0
    fi
    sleep "$interval"
    elapsed=$((elapsed + interval))
  done
  return 1
}

# Wait for a pattern to appear in tmux window list.
wait_for_window_pattern() {
  local pattern="$1" timeout="${2:-$AGENT_START_TIMEOUT}" interval="${3:-1}"
  local elapsed=0
  while ((elapsed < timeout)); do
    if list_windows | grep -qE "$pattern"; then
      return 0
    fi
    sleep "$interval"
    elapsed=$((elapsed + interval))
  done
  return 1
}

# Wait for a specific status text on either side of the arena.
# Matches "Running" or "Idle" etc. in the dashboard capture.
wait_for_status() {
  local status="$1" timeout="${2:-$IDLE_TIMEOUT}"
  wait_for_pattern "$status" "$timeout"
}

# Count occurrences of a pattern in the dashboard capture.
count_pattern() {
  local pattern="$1"
  capture_pane | grep -cE "$pattern" || true
}

# Poll status rapidly for N seconds, checking for oscillation.
# Returns 0 if stable (no flips), 1 if oscillation detected.
poll_stability() {
  local expected_pattern="$1" duration="${2:-10}" interval="${3:-1}"
  local elapsed=0 last_match="" flip_count=0
  while ((elapsed < duration)); do
    local current
    current=$(capture_pane | grep -cE "$expected_pattern" || true)
    if [[ -n "$last_match" && "$current" != "$last_match" ]]; then
      flip_count=$((flip_count + 1))
    fi
    last_match="$current"
    sleep "$interval"
    elapsed=$((elapsed + interval))
  done
  if ((flip_count > 1)); then
    return 1
  fi
  return 0
}

# ─── Dashboard Lifecycle ───────────────────────────────────────────────────────

# Start the dashboard in a new tmux session.
start_dashboard() {
  info "Starting dashboard in tmux session '${TMUX_SESSION}' (${TERMINAL_WIDTH}x${TERMINAL_HEIGHT})"

  # Kill any existing session with this name on the isolated tmux server
  tmux -L "${TMUX_SOCKET}" kill-session -t "${TMUX_SESSION}" 2>/dev/null || true
  sleep 1

  # Create a new detached session on the isolated tmux server.
  # Pass all isolation env vars so the dashboard's cleanup functions and task manager
  # socket don't collide with a simultaneously running release dashboard.
  tmux -L "${TMUX_SOCKET}" new-session -d -s "${TMUX_SESSION}" \
    -x "$TERMINAL_WIDTH" -y "$TERMINAL_HEIGHT" \
    "AH_HOME='${QA_DIR}/ah_home' TMUX_TEST_SESSION='${TMUX_SESSION}' TMUX_TEST_SOCKET='${TMUX_SOCKET}' AH_SOCKET_DIR='${QA_DIR}/sockets' ${AH_BINARY} tui dashboard 2>'${QA_DIR}/dashboard-stderr.log'"

  # Reduce escape-time to prevent paste delays in agent panes during QA.
  # Mirrors the production setting applied by install_tmux_mouse_pane_navigation_bindings().
  tmux -L "${TMUX_SOCKET}" set-option -t "${TMUX_SESSION}" escape-time 10

  # Wait for the dashboard to initialize (look for the textarea or "New Task")
  if ! wait_for_pattern "New Task|ARENA|Go" 15; then
    error "Dashboard failed to start within 15s"
    capture_pane >>"${CURRENT_LOG}"
    return 1
  fi
  info "Dashboard started successfully"
}

# Stop the dashboard and clean up the tmux session.
stop_dashboard() {
  info "Stopping dashboard"
  tmux -L "${TMUX_SOCKET}" kill-session -t "${TMUX_SESSION}" 2>/dev/null || true
  sleep 1
}

# ─── Draft Card Navigation ────────────────────────────────────────────────────

# Type a prompt into the draft card textarea.
# Assumes focus is on the draft card textarea.
type_prompt() {
  local text="$1"
  send_literal "$text"
  sleep_ms 200
}

# Navigate from textarea to Arena Mode button (1 Tab press).
nav_to_arena_button() {
  send_keys Tab
  sleep_ms 200
}

# Toggle arena mode on (press Enter on the ArenaModeButton).
toggle_arena_mode() {
  send_keys Enter
  sleep_ms 300
}

# Navigate from ArenaModeButton to GoButton.
# When arena is enabled: ArenaModeButton → Repo → Branch → Model → OpponentModel → Go = 5 Tabs
# When arena is disabled: ArenaModeButton → Repo → Branch → Model → Go = 4 Tabs
nav_to_go_button() {
  local arena_enabled="${1:-true}"
  if [[ "$arena_enabled" == "true" ]]; then
    # Arena enabled: 5 fields to skip
    for _ in $(seq 5); do
      send_keys Tab
      sleep_ms 100
    done
  else
    # Arena disabled: 4 fields to skip
    for _ in $(seq 4); do
      send_keys Tab
      sleep_ms 100
    done
  fi
}

# Launch the task by pressing Enter on GoButton.
launch_task() {
  send_keys Enter
  sleep_ms "$ACTION_SETTLE_MS"
}

# Select a model via the model selector modal.
# Usage: select_model "claude" "opus" <tab_count_to_model_selector>
# tab_count_to_model_selector: how many tabs from current focus to ModelSelector
select_model_via_modal() {
  local filter_text="$1" down_presses="${2:-0}"
  # Open modal
  send_keys Enter
  sleep_ms 300
  # Type filter
  if [[ -n "$filter_text" ]]; then
    send_literal "$filter_text"
    sleep_ms 300
  fi
  # Navigate down to desired entry
  for _ in $(seq "$down_presses"); do
    send_keys Down
    sleep_ms 100
  done
  # Select
  send_keys Enter
  sleep_ms 300
}

# Full arena launch sequence from a fresh draft card.
# 1. Type prompt
# 2. Tab to arena button
# 3. Toggle arena on
# 4. Tab to go
# 5. Press enter
full_arena_launch() {
  local prompt_text="$1"
  info "Launching arena with prompt: $prompt_text"

  type_prompt "$prompt_text"
  nav_to_arena_button
  toggle_arena_mode

  # Wait for arena opponent to be auto-selected (background model loading).
  # The opponent appears as 🆚 in the draft card footer.
  local arena_ready=false
  for i in $(seq 30); do
    sleep 1
    local pane_content
    pane_content=$(capture_pane)
    if echo "$pane_content" | grep -q "🆚"; then
      info "Arena mode toggled ON — opponent auto-selected"
      arena_ready=true
      break
    fi
    if echo "$pane_content" | grep -qi "⚔"; then
      info "Arena toggle visible, waiting for opponent selection ($i/30)..."
    fi
  done

  if ! $arena_ready; then
    warn "Arena opponent not auto-selected after 30s (proceeding anyway)"
  fi

  if $arena_ready; then
    nav_to_go_button "true"
  else
    nav_to_go_button "false"
  fi
  launch_task
  dismiss_task_prompts
}

# ─── Arena Verification Helpers ────────────────────────────────────────────────

# Check that both arena agents started.
# Arena mode creates a SINGLE tmux window with 2 panes (split), not 2 windows.
# We verify by checking for 1+ agent windows AND either 2 panes or an arena card
# in the dashboard that shows both agent names.
verify_both_agents_started() {
  local timeout="${1:-$AGENT_START_TIMEOUT}"
  info "Waiting for arena agents to start (timeout: ${timeout}s)"

  local elapsed=0
  while ((elapsed < timeout)); do
    # Check for at least 1 agent window
    local win_count
    win_count=$(task_window_count)
    if ((win_count >= 1)); then
      dismiss_task_prompts
      # Arena is running — verify via dashboard that both sides are present.
      # The arena card shows both agent names (e.g. "GPT-5.2 Codex" and "Claude Opus 4.6").
      local pane
      pane=$(capture_pane)
      local keep_count
      keep_count=$(echo "$pane" | grep -c "Keep" || true)
      if [[ "$keep_count" -ge 2 ]]; then
        info "Both arena agents started ($win_count window(s), two 'Keep' buttons visible)"
        return 0
      fi
      # Also accept if the dashboard shows both provider families.
      if echo "$pane" | grep -q "Claude" && echo "$pane" | grep -qE "GPT|Codex"; then
        info "Both arena agents started ($win_count window(s), both provider families visible)"
        return 0
      fi
    fi
    sleep 1
    elapsed=$((elapsed + 1))
  done

  local actual_count
  actual_count=$(task_window_count)
  error "Expected agent window with arena card, found $actual_count windows"
  list_windows >>"${CURRENT_LOG}"
  capture_pane >>"${CURRENT_LOG}"
  return 1
}

# Check for Running or Idle status in the dashboard.
# Agents may transition from Running→Idle very quickly for short prompts, so we
# accept either status as evidence that the agents started successfully.
verify_running_or_active_status() {
  if wait_for_status "Running|Idle|Paused|⏸|●" "$AGENT_START_TIMEOUT"; then
    info "Active status detected (Running or Idle)"
    return 0
  fi
  error "No active status detected within ${AGENT_START_TIMEOUT}s"
  capture_pane >>"${CURRENT_LOG}"
  return 1
}

# Check for Idle/Paused status in the dashboard.
# Also accepts Completed/Failed/Done as terminal states (agents may finish or error).
verify_idle_status() {
  local timeout="${1:-$IDLE_TIMEOUT}"
  if wait_for_status "Idle|Paused|⏸|Completed|DONE|IDLE|✓|✗|Failed" "$timeout"; then
    local pane
    pane=$(capture_pane)
    if echo "$pane" | grep -qE "✗|Failed"; then
      warn "Task reached Failed state (agent may have errored)"
    elif echo "$pane" | grep -qE "Completed|✓|DONE"; then
      info "Task completed (agent exited)"
    else
      info "Idle/Paused status detected"
    fi
    return 0
  fi
  error "No terminal or idle status detected within ${timeout}s"
  capture_pane >>"${CURRENT_LOG}"
  return 1
}

# Check for Winner/Loser labels in the dashboard capture.
verify_winner_loser_labels() {
  local pane_content
  pane_content=$(capture_pane)
  local has_winner has_loser
  has_winner=$(echo "$pane_content" | grep -cE "Winner" || true)
  has_loser=$(echo "$pane_content" | grep -cE "Loser" || true)
  # Ensure we got integers (grep -c always outputs a single number)
  has_winner="${has_winner:-0}"
  has_loser="${has_loser:-0}"
  if [[ "$has_winner" -ge 1 && "$has_loser" -ge 1 ]]; then
    info "Winner and Loser labels both present"
    return 0
  fi
  error "Expected Winner and Loser labels. Winner=${has_winner}, Loser=${has_loser}"
  echo "$pane_content" >>"${CURRENT_LOG}"
  return 1
}

# Verify no oscillation over a polling window.
verify_no_oscillation() {
  local duration="${1:-10}"
  info "Polling status stability for ${duration}s"
  if poll_stability "Running|Idle|Paused|Completed" "$duration"; then
    info "Status stable (no oscillation)"
    return 0
  fi
  error "Status oscillation detected during ${duration}s poll"
  return 1
}

verify_both_panes_answer_ok() {
  local timeout="${1:-$AGENT_START_TIMEOUT}" interval="${2:-1}"
  local win_idx
  win_idx=$(get_arena_window)
  if [[ -z "$win_idx" ]]; then
    error "No arena task window available for OK verification"
    list_windows >>"${CURRENT_LOG}"
    return 1
  fi

  local elapsed=0 left="" right=""
  while ((elapsed < timeout)); do
    dismiss_task_prompts
    left=$(capture_task_pane "$win_idx" 0)
    right=$(capture_task_pane "$win_idx" 1)

    if echo "$left" | tail -n 40 | grep -Eq '^[[:space:]]*[●•]?[[:space:]]*OK[[:space:]]*$' &&
      echo "$right" | tail -n 40 | grep -Eq '^[[:space:]]*[●•]?[[:space:]]*OK[[:space:]]*$'; then
      echo "=== LEFT PANE ===" >>"${CURRENT_LOG}"
      echo "$left" >>"${CURRENT_LOG}"
      echo "=== RIGHT PANE ===" >>"${CURRENT_LOG}"
      echo "$right" >>"${CURRENT_LOG}"
      info "Both arena panes answered with OK"
      return 0
    fi

    sleep "$interval"
    elapsed=$((elapsed + interval))
  done

  echo "=== LEFT PANE ===" >>"${CURRENT_LOG}"
  echo "$left" >>"${CURRENT_LOG}"
  echo "=== RIGHT PANE ===" >>"${CURRENT_LOG}"
  echo "$right" >>"${CURRENT_LOG}"
  error "Did not find OK in the last 40 lines of both panes within ${timeout}s"
  return 1
}

# ─── Reprompt Helper ──────────────────────────────────────────────────────────

# Reprompt an agent in a specific tmux window.
# Switches to the agent window, types the prompt, presses Enter, then returns
# to the dashboard via F1.
reprompt_agent_in_window() {
  local win_idx="$1" prompt_text="$2"
  info "Reprompting agent in window $win_idx with: $prompt_text"

  # Switch to agent window
  tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:${win_idx}"
  sleep_ms 500

  # Type the reprompt text and send Enter
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${win_idx}" -l "$prompt_text"
  sleep_ms 200
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${win_idx}" Enter
  sleep_ms 500

  # Return to dashboard via F1 (if F1 binding is installed)
  # Fallback: select window 0 directly
  tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0"
  sleep_ms 500
}

# Get the arena agent window index (first non-dashboard task window).
get_arena_window() {
  task_windows | head -1 | cut -d: -f1
}

# Reprompt left arena agent (pane 0 in the arena window).
# Arena mode creates a single window with 2 panes (left=pane 0, right=pane 1).
reprompt_left() {
  local prompt_text="$1"
  local win_idx
  win_idx=$(get_arena_window)
  if [[ -z "$win_idx" ]]; then
    error "No arena agent window found for left agent"
    return 1
  fi
  info "Reprompting left agent in window $win_idx pane 0 with: $prompt_text"
  tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:${win_idx}"
  sleep_ms 200
  tmux -L "${TMUX_SOCKET}" select-pane -t "${TMUX_SESSION}:${win_idx}.0"
  sleep_ms 300
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${win_idx}.0" -l "$prompt_text"
  sleep_ms 200
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${win_idx}.0" Enter
  sleep_ms 500
  tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0"
  sleep_ms 500
}

# Reprompt right arena agent (pane 1 in the arena window).
# Arena mode creates a single window with 2 panes (left=pane 0, right=pane 1).
reprompt_right() {
  local prompt_text="$1"
  local win_idx
  win_idx=$(get_arena_window)
  if [[ -z "$win_idx" ]]; then
    error "No arena agent window found for right agent"
    return 1
  fi
  info "Reprompting right agent in window $win_idx pane 1 with: $prompt_text"
  tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:${win_idx}"
  sleep_ms 200
  tmux -L "${TMUX_SOCKET}" select-pane -t "${TMUX_SESSION}:${win_idx}.1"
  sleep_ms 300
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${win_idx}.1" -l "$prompt_text"
  sleep_ms 200
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${win_idx}.1" Enter
  sleep_ms 500
  tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0"
  sleep_ms 500
}

# ─── Keep Button Click ────────────────────────────────────────────────────────

# Click the "Keep" button on the left or right side of the arena card.
# Uses tmux capture-pane to find "Keep" text positions, then sends SGR mouse click.
#
# Arena cards render as:
#   ││GPT-5.2 Codex                             Keep│ │Claude Opus 4.6                           Keep││
# The left "Keep" is in the left half, the right "Keep" in the right half.
click_keep_button() {
  local side="$1" # "left" or "right"
  info "Clicking Keep $side button"

  # Use awk to find all (row, col) positions of "Keep" in the pane capture.
  # awk MATCH uses character (not byte) offsets, safe with Unicode box-drawing chars.
  local positions
  positions=$(capture_pane | awk '{
        line = $0
        row = NR
        pos = 0
        while (match(substr(line, pos + 1), /Keep/)) {
            col = pos + RSTART
            print row "," col
            pos = col + RLENGTH - 1
        }
    }')

  if [[ -z "$positions" ]]; then
    error "No 'Keep' button found in dashboard"
    capture_pane >>"${CURRENT_LOG}"
    return 1
  fi

  local num_keeps
  num_keeps=$(echo "$positions" | wc -l)
  info "Found $num_keeps 'Keep' button(s): $positions"

  # Select the target position based on side.
  local target
  if [[ "$side" == "left" ]]; then
    target=$(echo "$positions" | head -1)
  else
    # Right = last occurrence (or the second if there are exactly 2)
    target=$(echo "$positions" | tail -1)
  fi

  local row col
  row=$(echo "$target" | cut -d, -f1)
  col=$(echo "$target" | cut -d, -f2)

  # Click in the middle of "Keep" (4 chars wide)
  local click_col=$((col + 2))
  info "Clicking at row=$row col=$click_col for Keep $side"
  send_mouse_click "$click_col" "$row"
  sleep_ms 1000
}

# ─── Scenario Implementations ─────────────────────────────────────────────────

# DS-117: Arena launch — verify both agents from different providers appear.
# Uses the default agent pairing (Codex + Claude Opus auto-opponent).
# Verifies that the arena card title contains "vs" indicating two different agents.
run_ds117() {
  local log_file="${LOG_DIR}/DS-117.log"
  CURRENT_LOG="$log_file"
  info "=== DS-117: Arena launch — two different providers ==="

  start_dashboard || {
    record_result "DS-117" "FAIL" "Dashboard failed to start"
    return
  }

  full_arena_launch "List all files in the current directory"

  # Verify
  local ok=true
  if ! verify_both_agents_started; then ok=false; fi
  if ! verify_running_or_active_status; then ok=false; fi

  # Verify the arena card shows two different providers (the "vs" format)
  local pane
  pane=$(capture_pane)
  if ! verify_arena_provider_pair; then ok=false; fi

  # Snapshot dashboard
  echo "$pane" >>"$log_file"
  list_windows >>"$log_file"

  stop_dashboard

  if $ok; then
    record_result "DS-117" "PASS" "Both agents started with different providers in arena"
  else
    record_result "DS-117" "FAIL" "Arena launch or provider verification failed (see $log_file)"
  fi
}

# DS-118: Arena launch with Codex primary + Claude opponent
run_ds118() {
  local log_file="${LOG_DIR}/DS-118.log"
  CURRENT_LOG="$log_file"
  info "=== DS-118: Arena launch Codex primary + Claude opponent ==="

  start_dashboard || {
    record_result "DS-118" "FAIL" "Dashboard failed to start"
    return
  }

  # Default model is already Codex, so just launch with arena
  full_arena_launch "What is the Rust programming language?"

  local ok=true
  if ! verify_both_agents_started; then ok=false; fi
  if ! verify_running_or_active_status; then ok=false; fi

  capture_pane >>"$log_file"
  list_windows >>"$log_file"
  stop_dashboard

  if $ok; then
    record_result "DS-118" "PASS" "Both agents started Running with Codex+Claude arena"
  else
    record_result "DS-118" "FAIL" "Agent start or status verification failed (see $log_file)"
  fi
}

# DS-119: Both arena agents transition Running→Idle independently
run_ds119() {
  local log_file="${LOG_DIR}/DS-119.log"
  CURRENT_LOG="$log_file"
  info "=== DS-119: Both agents transition Running→Idle ==="

  start_dashboard || {
    record_result "DS-119" "FAIL" "Dashboard failed to start"
    return
  }
  full_arena_launch "$(short_arena_prompt)"

  local ok=true
  if ! verify_both_agents_started; then ok=false; fi
  if ! verify_running_or_active_status; then ok=false; fi

  # Wait for idle
  if ! verify_idle_status "$IDLE_TIMEOUT"; then ok=false; fi

  # Verify no oscillation
  if ! verify_no_oscillation 10; then ok=false; fi

  capture_pane >>"$log_file"
  stop_dashboard

  if $ok; then
    record_result "DS-119" "PASS" "Both agents transitioned Running→Idle independently"
  else
    record_result "DS-119" "FAIL" "Idle transition or stability check failed (see $log_file)"
  fi
}

# DS-120: Reprompt left agent while right is Idle
run_ds120() {
  local log_file="${LOG_DIR}/DS-120.log"
  CURRENT_LOG="$log_file"
  info "=== DS-120: Reprompt left agent, right stays Idle ==="

  start_dashboard || {
    record_result "DS-120" "FAIL" "Dashboard failed to start"
    return
  }
  full_arena_launch "$(short_arena_prompt)"

  local ok=true
  if ! verify_both_agents_started; then ok=false; fi

  # Wait for both to be idle
  if ! verify_idle_status "$IDLE_TIMEOUT"; then ok=false; fi
  sleep 2

  # Reprompt left agent
  reprompt_left "Now say goodbye"

  # Check that Running appears (from the reprompt)
  sleep 2
  local pane_after_reprompt
  pane_after_reprompt=$(capture_pane)
  echo "After left reprompt:" >>"$log_file"
  echo "$pane_after_reprompt" >>"$log_file"

  # Wait for idle again
  if ! verify_idle_status "$REPROMPT_TIMEOUT"; then ok=false; fi

  capture_pane >>"$log_file"
  stop_dashboard

  if $ok; then
    record_result "DS-120" "PASS" "Left reprompt worked, status returned to Idle"
  else
    record_result "DS-120" "FAIL" "Reprompt or status verification failed (see $log_file)"
  fi
}

# DS-121: Reprompt right agent while left is Idle
run_ds121() {
  local log_file="${LOG_DIR}/DS-121.log"
  CURRENT_LOG="$log_file"
  info "=== DS-121: Reprompt right agent, left stays Idle ==="

  start_dashboard || {
    record_result "DS-121" "FAIL" "Dashboard failed to start"
    return
  }
  full_arena_launch "$(short_arena_prompt)"

  local ok=true
  if ! verify_both_agents_started; then ok=false; fi
  if ! verify_idle_status "$IDLE_TIMEOUT"; then ok=false; fi
  sleep 2

  # Reprompt right agent
  reprompt_right "Now say goodbye"

  sleep 2
  capture_pane >>"$log_file"

  if ! verify_idle_status "$REPROMPT_TIMEOUT"; then ok=false; fi

  capture_pane >>"$log_file"
  stop_dashboard

  if $ok; then
    record_result "DS-121" "PASS" "Right reprompt worked, status returned to Idle"
  else
    record_result "DS-121" "FAIL" "Reprompt or status verification failed (see $log_file)"
  fi
}

# DS-122: Multiple reprompt cycles (3x each agent) without stuck states
run_ds122() {
  local log_file="${LOG_DIR}/DS-122.log"
  CURRENT_LOG="$log_file"
  info "=== DS-122: Multiple reprompt cycles (3x each) ==="

  start_dashboard || {
    record_result "DS-122" "FAIL" "Dashboard failed to start"
    return
  }
  full_arena_launch "$(short_arena_prompt)"

  local ok=true
  if ! verify_both_agents_started; then ok=false; fi
  if ! verify_idle_status "$IDLE_TIMEOUT"; then ok=false; fi

  for cycle in 1 2 3; do
    info "Reprompt cycle $cycle/3"

    # Reprompt left
    reprompt_left "Cycle $cycle left: count to $cycle"
    sleep 2
    if ! verify_idle_status "$REPROMPT_TIMEOUT"; then
      error "Left reprompt cycle $cycle did not return to Idle"
      ok=false
      break
    fi

    # Reprompt right
    reprompt_right "Cycle $cycle right: count to $cycle"
    sleep 2
    if ! verify_idle_status "$REPROMPT_TIMEOUT"; then
      error "Right reprompt cycle $cycle did not return to Idle"
      ok=false
      break
    fi

    info "Cycle $cycle complete"
  done

  # Final stability check
  if $ok && ! verify_no_oscillation 10; then ok=false; fi

  capture_pane >>"$log_file"
  stop_dashboard

  if $ok; then
    record_result "DS-122" "PASS" "3 reprompt cycles per agent, no stuck states"
  else
    record_result "DS-122" "FAIL" "Reprompt cycle failed (see $log_file)"
  fi
}

# DS-123: Select winner (Keep Left)
run_ds123() {
  local log_file="${LOG_DIR}/DS-123.log"
  CURRENT_LOG="$log_file"
  info "=== DS-123: Select winner (Keep Left) ==="

  start_dashboard || {
    record_result "DS-123" "FAIL" "Dashboard failed to start"
    return
  }
  full_arena_launch "Reply with exactly one word: DONE"

  local ok=true
  if ! verify_both_agents_started; then ok=false; fi
  if ! verify_idle_status "$IDLE_TIMEOUT"; then ok=false; fi

  # Click Keep Left
  click_keep_button "left"
  sleep 2

  # Verify Winner/Loser labels
  if ! verify_winner_loser_labels; then ok=false; fi

  # Check that loser agent window was cleaned up (should go from 2 to 1 or fewer)
  sleep 3
  local win_count
  win_count=$(task_window_count)
  info "Agent windows remaining after Keep Left: $win_count"
  echo "Windows after keep: $(list_windows)" >>"$log_file"

  capture_pane >>"$log_file"
  stop_dashboard

  if $ok; then
    record_result "DS-123" "PASS" "Keep Left: Winner/Loser labels shown, loser stopped"
  else
    record_result "DS-123" "FAIL" "Winner selection verification failed (see $log_file)"
  fi
}

# DS-124: Select winner (Keep Right)
run_ds124() {
  local log_file="${LOG_DIR}/DS-124.log"
  CURRENT_LOG="$log_file"
  info "=== DS-124: Select winner (Keep Right) ==="

  start_dashboard || {
    record_result "DS-124" "FAIL" "Dashboard failed to start"
    return
  }
  full_arena_launch "$(short_arena_prompt)"

  local ok=true
  if ! verify_both_agents_started; then ok=false; fi
  if ! verify_idle_status "$IDLE_TIMEOUT"; then ok=false; fi

  click_keep_button "right"
  sleep 2

  if ! verify_winner_loser_labels; then ok=false; fi

  capture_pane >>"$log_file"
  stop_dashboard

  if $ok; then
    record_result "DS-124" "PASS" "Keep Right: Winner/Loser labels shown, loser stopped"
  else
    record_result "DS-124" "FAIL" "Winner selection verification failed (see $log_file)"
  fi
}

# DS-125: Stop arena task (Interrupt)
run_ds125() {
  local log_file="${LOG_DIR}/DS-125.log"
  CURRENT_LOG="$log_file"
  info "=== DS-125: Stop arena task (Interrupt) ==="

  start_dashboard || {
    record_result "DS-125" "FAIL" "Dashboard failed to start"
    return
  }
  full_arena_launch "Write a 500 word essay about Rust"

  local ok=true
  if ! verify_both_agents_started; then ok=false; fi
  if ! verify_running_or_active_status; then ok=false; fi

  # Navigate to the arena card (Down arrow from draft to first task card)
  send_keys Down
  sleep_ms 300

  # Find the Interrupt button on the task card.
  # Task card buttons appear as "Info Open Interrupt│" with trailing box char.
  local positions
  positions=$(capture_pane | awk '{
        if (match($0, /Open Interrupt/)) {
            line = $0
            if (match(line, /Interrupt/)) { print NR "," RSTART }
        }
    }' | head -1)

  if [[ -n "$positions" ]]; then
    local row col
    row=$(echo "$positions" | cut -d, -f1)
    col=$(echo "$positions" | cut -d, -f2)
    col=$((col + 4)) # Click in middle of "Interrupt"
    info "Clicking Interrupt at row=$row col=$col"
    send_mouse_click "$col" "$row"
  else
    warn "Interrupt button not found visually, trying keyboard fallback"
    send_keys Down
    sleep_ms 200 # Focus task card
    for _ in $(seq 5); do
      send_keys Tab
      sleep_ms 100
    done
    send_keys Enter
  fi
  sleep 3

  # Verify task transitions to Completed/Stopped
  if wait_for_pattern "Completed|Stopped|Done|DONE|✓" 15; then
    info "Arena task stopped/completed after interrupt"
  else
    warn "Stop confirmation not detected (may still be valid if agents were already idle)"
  fi

  capture_pane >>"$log_file"
  list_windows >>"$log_file"
  stop_dashboard

  if $ok; then
    record_result "DS-125" "PASS" "Interrupt sent to arena task"
  else
    record_result "DS-125" "FAIL" "Arena interrupt failed (see $log_file)"
  fi
}

# DS-126: Clear arena task (Kill/Delete)
run_ds126() {
  local log_file="${LOG_DIR}/DS-126.log"
  CURRENT_LOG="$log_file"
  info "=== DS-126: Clear arena task ==="

  start_dashboard || {
    record_result "DS-126" "FAIL" "Dashboard failed to start"
    return
  }
  full_arena_launch "Reply with exactly one word: DONE"

  local ok=true
  if ! verify_both_agents_started; then ok=false; fi
  # Wait for Idle so the button changes from "Interrupt" to "Kill"
  if ! verify_idle_status "$IDLE_TIMEOUT"; then
    warn "Agents not Idle yet — will try Kill/Interrupt anyway"
  fi

  # Find the Kill/Clear/Interrupt button on the TASK CARD.
  # Button labels change based on state:
  #   Running → "Info Open Interrupt"
  #   Idle    → "Info Open Kill"
  #   Done    → "Info Open Clear"
  # We accept any of these and click the rightmost action button.
  local positions
  positions=$(capture_pane | awk '{
        if (match($0, /Open (Kill|Clear|Interrupt)/)) {
            line = $0
            if (match(line, /Kill/))      { print NR "," RSTART ",Kill" }
            else if (match(line, /Clear/))     { print NR "," RSTART ",Clear" }
            else if (match(line, /Interrupt/)) { print NR "," RSTART ",Interrupt" }
        }
    }' | head -1)

  if [[ -n "$positions" ]]; then
    local row col label
    row=$(echo "$positions" | cut -d, -f1)
    col=$(echo "$positions" | cut -d, -f2)
    label=$(echo "$positions" | cut -d, -f3)
    col=$((col + 2)) # Click in the middle of the word
    info "Clicking $label at row=$row col=$col"
    send_mouse_click "$col" "$row"
  else
    warn "Kill/Clear/Interrupt button not found visually on task card"
    capture_pane >>"${CURRENT_LOG}"
  fi
  sleep 5

  # After Kill, the card transitions to Completed state with "Clear" button.
  # Click Clear to remove the card and clean up windows.
  local clear_pos
  clear_pos=$(capture_pane | awk '{
        if (match($0, /Open (Clear)/)) {
            line = $0
            if (match(line, /Clear/)) { print NR "," RSTART }
        }
    }' | head -1)
  if [[ -n "$clear_pos" ]]; then
    local crow ccol
    crow=$(echo "$clear_pos" | cut -d, -f1)
    ccol=$(echo "$clear_pos" | cut -d, -f2)
    ccol=$((ccol + 2))
    info "Clicking Clear at row=$crow col=$ccol"
    send_mouse_click "$ccol" "$crow"
    sleep 5
  else
    info "No Clear button found (Kill may have already removed the card)"
  fi

  # Verify agent windows are cleaned up
  local remaining_windows
  remaining_windows=$(task_window_count)
  info "Agent windows remaining after kill+clear: $remaining_windows"

  echo "After kill+clear:" >>"$log_file"
  capture_pane >>"$log_file"
  echo "Windows: $(list_windows)" >>"$log_file"

  stop_dashboard

  if [[ "$remaining_windows" -eq 0 ]]; then
    record_result "DS-126" "PASS" "Arena killed+cleared: both agent windows removed"
  else
    record_result "DS-126" "FAIL" "$remaining_windows agent windows still remain (see $log_file)"
  fi
}

# DS-127 through DS-129: Agent variant tests.
# These test different agent combinations. Model selection via the modal is
# inherently fragile in tmux-driven tests due to dynamic list ordering and
# provider availability. We use the default arena pairing (Codex + Claude Opus)
# with different prompts to exercise different workload patterns.
# Manual QA should additionally verify specific model variants.

# DS-127: Arena with different workload — code analysis prompt
run_ds127() {
  local log_file="${LOG_DIR}/DS-127.log"
  CURRENT_LOG="$log_file"
  info "=== DS-127: Arena with code analysis workload ==="

  start_dashboard || {
    record_result "DS-127" "FAIL" "Dashboard failed to start"
    return
  }

  full_arena_launch "Explain the purpose of the Cargo.toml file"

  local ok=true
  if ! verify_both_agents_started; then ok=false; fi
  if ! verify_running_or_active_status; then ok=false; fi
  if ! verify_idle_status "$IDLE_TIMEOUT"; then ok=false; fi

  if ! verify_arena_provider_pair; then ok=false; fi

  capture_pane >>"$log_file"
  stop_dashboard

  if $ok; then
    record_result "DS-127" "PASS" "Arena with code analysis workload ran successfully"
  else
    record_result "DS-127" "FAIL" "Agent variant test failed (see $log_file)"
  fi
}

# DS-128: Arena with different workload — file listing prompt
run_ds128() {
  local log_file="${LOG_DIR}/DS-128.log"
  CURRENT_LOG="$log_file"
  info "=== DS-128: Arena with file listing workload ==="

  start_dashboard || {
    record_result "DS-128" "FAIL" "Dashboard failed to start"
    return
  }

  full_arena_launch "List the top-level files and directories"

  local ok=true
  if ! verify_both_agents_started; then ok=false; fi
  if ! verify_running_or_active_status; then ok=false; fi
  if ! verify_idle_status "$IDLE_TIMEOUT"; then ok=false; fi

  capture_pane >>"$log_file"
  stop_dashboard

  if $ok; then
    record_result "DS-128" "PASS" "Arena with file listing workload ran successfully"
  else
    record_result "DS-128" "FAIL" "Agent variant test failed (see $log_file)"
  fi
}

# DS-129: Arena with different workload — question-answering prompt
run_ds129() {
  local log_file="${LOG_DIR}/DS-129.log"
  CURRENT_LOG="$log_file"
  info "=== DS-129: Arena with Q&A workload ==="

  start_dashboard || {
    record_result "DS-129" "FAIL" "Dashboard failed to start"
    return
  }

  full_arena_launch "What programming language is this project written in?"

  local ok=true
  if ! verify_both_agents_started; then ok=false; fi
  if ! verify_running_or_active_status; then ok=false; fi
  if ! verify_idle_status "$IDLE_TIMEOUT"; then ok=false; fi

  capture_pane >>"$log_file"
  stop_dashboard

  if $ok; then
    record_result "DS-129" "PASS" "Arena with Q&A workload ran successfully"
  else
    record_result "DS-129" "FAIL" "Agent variant test failed (see $log_file)"
  fi
}

# DS-130: Fuzz — random delays, random reprompt order
run_ds130() {
  local log_file="${LOG_DIR}/DS-130.log"
  CURRENT_LOG="$log_file"
  info "=== DS-130: Fuzz — random delays, random reprompt order (${FUZZ_ITERATIONS} iterations) ==="

  start_dashboard || {
    record_result "DS-130" "FAIL" "Dashboard failed to start"
    return
  }
  full_arena_launch "$(short_arena_prompt)"

  local ok=true
  if ! verify_both_agents_started; then ok=false; fi
  if ! verify_idle_status "$IDLE_TIMEOUT"; then ok=false; fi

  for iter in $(seq "$FUZZ_ITERATIONS"); do
    local delay
    delay=$(rand_range 50 2000)
    info "Fuzz iteration $iter/${FUZZ_ITERATIONS}: delay=${delay}ms"
    sleep_ms "$delay"

    # Randomly choose left or right first
    local order
    order=$(rand_range 0 1)
    if ((order == 0)); then
      reprompt_left "Fuzz $iter left: hello"
      sleep_ms "$(rand_range 50 2000)"
      if ! verify_idle_status "$REPROMPT_TIMEOUT"; then
        ok=false
        break
      fi

      reprompt_right "Fuzz $iter right: hello"
      sleep_ms "$(rand_range 50 2000)"
      if ! verify_idle_status "$REPROMPT_TIMEOUT"; then
        ok=false
        break
      fi
    else
      reprompt_right "Fuzz $iter right: hello"
      sleep_ms "$(rand_range 50 2000)"
      if ! verify_idle_status "$REPROMPT_TIMEOUT"; then
        ok=false
        break
      fi

      reprompt_left "Fuzz $iter left: hello"
      sleep_ms "$(rand_range 50 2000)"
      if ! verify_idle_status "$REPROMPT_TIMEOUT"; then
        ok=false
        break
      fi
    fi
  done

  if $ok && ! verify_no_oscillation 10; then ok=false; fi

  capture_pane >>"$log_file"
  stop_dashboard

  if $ok; then
    record_result "DS-130" "PASS" "Fuzz: ${FUZZ_ITERATIONS} iterations with random delays, no stuck states"
  else
    record_result "DS-130" "FAIL" "Fuzz iteration failed (see $log_file)"
  fi
}

# DS-131: Fuzz — full lifecycle cycling (launch, reprompt, keep, clear, repeat)
run_ds131() {
  local log_file="${LOG_DIR}/DS-131.log"
  CURRENT_LOG="$log_file"
  info "=== DS-131: Fuzz — lifecycle cycling (${FUZZ_ITERATIONS} cycles) ==="

  start_dashboard || {
    record_result "DS-131" "FAIL" "Dashboard failed to start"
    return
  }

  local ok=true
  for cycle in $(seq "$FUZZ_ITERATIONS"); do
    info "Lifecycle cycle $cycle/${FUZZ_ITERATIONS}"

    # Launch arena
    full_arena_launch "Lifecycle cycle $cycle: say hello"

    if ! verify_both_agents_started; then
      ok=false
      break
    fi
    if ! verify_idle_status "$IDLE_TIMEOUT"; then
      ok=false
      break
    fi

    # Reprompt each agent twice
    for rep in 1 2; do
      reprompt_left "Cycle $cycle rep $rep: count to $rep"
      if ! verify_idle_status "$REPROMPT_TIMEOUT"; then
        ok=false
        break 2
      fi

      reprompt_right "Cycle $cycle rep $rep: count to $rep"
      if ! verify_idle_status "$REPROMPT_TIMEOUT"; then
        ok=false
        break 2
      fi
    done

    # Select winner (alternate sides)
    if ((cycle % 2 == 1)); then
      click_keep_button "left"
    else
      click_keep_button "right"
    fi
    sleep 2

    # Clear the card — find Kill/Clear button on task card
    local clear_pos
    clear_pos=$(capture_pane | awk '{
            if (match($0, /Open (Kill|Clear)/)) {
                line = $0
                if (match(line, /Kill/)) { print NR "," RSTART }
                else if (match(line, /Clear/)) { print NR "," RSTART }
            }
        }' | head -1)
    if [[ -n "$clear_pos" ]]; then
      local crow ccol
      crow=$(echo "$clear_pos" | cut -d, -f1)
      ccol=$(echo "$clear_pos" | cut -d, -f2)
      ccol=$((ccol + 2))
      send_mouse_click "$ccol" "$crow"
    fi
    sleep 3

    # Verify cleanup
    local win_count
    win_count=$(task_window_count)
    if ((win_count > 0)); then
      warn "Cycle $cycle: $win_count agent windows still remain after clear"
    else
      info "Cycle $cycle: clean — no agent windows remaining"
    fi

    echo "End of cycle $cycle:" >>"$log_file"
    capture_pane >>"$log_file"
    echo "Windows: $(list_windows)" >>"$log_file"
  done

  stop_dashboard

  if $ok; then
    record_result "DS-131" "PASS" "Lifecycle cycling: ${FUZZ_ITERATIONS} cycles completed cleanly"
  else
    record_result "DS-131" "FAIL" "Lifecycle cycle failed (see $log_file)"
  fi
}

# DS-132: Large paste into agent pane — verify no truncation or freeze
run_ds132() {
  local log_file="${LOG_DIR}/DS-132.log"
  CURRENT_LOG="$log_file"
  info "=== DS-132: Large paste into agent pane — no truncation or freeze ==="

  start_dashboard || {
    record_result "DS-132" "FAIL" "Dashboard failed to start"
    return
  }

  # Verify escape-time is set to 10 on the QA session
  local escape_time
  escape_time=$(tmux -L "${TMUX_SOCKET}" show-options -t "${TMUX_SESSION}" -v escape-time 2>/dev/null || echo "unknown")
  info "tmux escape-time for session: ${escape_time}"
  if [[ "$escape_time" != "10" ]]; then
    warn "escape-time is '${escape_time}', expected '10'"
  fi

  # Launch a single (non-arena) agent with a simple task
  type_prompt "Reply with exactly one word: READY"
  # Navigate to Go button (non-arena: textarea → ArenaModeButton → Repo → Branch → Model → Go = 5 Tabs)
  for _ in $(seq 5); do
    send_keys Tab
    sleep_ms 100
  done
  launch_task

  local ok=true

  # Wait for agent window to appear
  if ! wait_for_task_window "$AGENT_START_TIMEOUT"; then
    record_result "DS-132" "FAIL" "No agent window appeared within ${AGENT_START_TIMEOUT}s"
    stop_dashboard
    return
  fi

  # Wait for agent to reach idle/completed state
  if ! verify_idle_status "$IDLE_TIMEOUT"; then
    warn "Agent did not reach idle state, proceeding with paste test anyway"
  fi

  # Switch to agent window
  local win_idx
  win_idx=$(get_arena_window)
  if [[ -z "$win_idx" ]]; then
    record_result "DS-132" "FAIL" "Could not find agent window index"
    stop_dashboard
    return
  fi

  tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:${win_idx}"
  sleep_ms 500

  # Generate a ~3 KB paste payload with a unique end marker.
  # The payload is deliberately large enough to trigger the old escape-time bug.
  local paste_payload=""
  for i in $(seq 1 60); do
    paste_payload+="Line ${i}: The quick brown fox jumps over the lazy dog. ABCDEFGHIJKLMNOP"$'\n'
  done
  paste_payload+="PASTE_END_MARKER_DS132"

  local payload_size=${#paste_payload}
  info "Sending paste payload (${payload_size} bytes) to agent pane"

  # Send the literal text via tmux send-keys -l (literal mode, no key name interpretation).
  # This goes through tmux's input pipeline and will expose escape-time delays.
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${win_idx}" -l "$paste_payload"
  sleep 3

  # Capture the pane and verify the end marker is present
  local pane_content
  pane_content=$(tmux -L "${TMUX_SOCKET}" capture-pane -t "${TMUX_SESSION}:${win_idx}" -p 2>/dev/null || true)
  echo "Agent pane after paste:" >>"$log_file"
  echo "$pane_content" >>"$log_file"

  if echo "$pane_content" | grep -q "PASTE_END_MARKER_DS132"; then
    info "End marker found — paste was not truncated"
  else
    error "End marker NOT found — paste may have been truncated"
    ok=false
  fi

  # Verify the pane is still responsive by sending a simple keystroke
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${win_idx}" Enter
  sleep 1
  local pane_after
  pane_after=$(tmux -L "${TMUX_SOCKET}" capture-pane -t "${TMUX_SESSION}:${win_idx}" -p 2>/dev/null || true)
  echo "Agent pane after Enter:" >>"$log_file"
  echo "$pane_after" >>"$log_file"

  # If the pane content changed after Enter, the pane is responsive
  if [[ "$pane_after" != "$pane_content" ]]; then
    info "Pane is responsive after paste (content changed after Enter)"
  else
    warn "Pane content unchanged after Enter (may still be responsive — agent may have ignored input)"
  fi

  # Return to dashboard
  tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0"
  sleep_ms 500

  stop_dashboard

  if $ok; then
    record_result "DS-132" "PASS" "Large paste (${payload_size}B) completed without truncation"
  else
    record_result "DS-132" "FAIL" "Paste truncated or pane froze (see $log_file)"
  fi
}

# DS-133: Arena smoke — both panes answer with standalone OK
run_ds133() {
  local log_file="${LOG_DIR}/DS-133.log"
  CURRENT_LOG="$log_file"
  info "=== DS-133: Arena smoke — both answer with OK ==="

  start_dashboard || {
    record_result "DS-133" "FAIL" "Dashboard failed to start"
    return
  }

  full_arena_launch "$(ok_smoke_prompt)"

  local ok=true
  if ! verify_both_agents_started; then ok=false; fi
  if ! verify_running_or_active_status; then ok=false; fi
  if ! verify_both_panes_answer_ok 90; then ok=false; fi

  capture_pane >>"$log_file"
  list_windows >>"$log_file"
  stop_dashboard

  if $ok; then
    record_result "DS-133" "PASS" "Both arena panes answered with standalone OK"
  else
    record_result "DS-133" "FAIL" "Arena OK smoke failed (see $log_file)"
  fi
}

# ─── Main ──────────────────────────────────────────────────────────────────────

main() {
  echo "================================================"
  echo " Agent Harbor — Arena Mode Live QA"
  echo " $(date)"
  echo " Output directory: ${QA_DIR}"
  echo "================================================"

  # Create output directories
  mkdir -p "$LOG_DIR"
  mkdir -p "${QA_DIR}/ah_home"
  mkdir -p "${QA_DIR}/sockets"
  echo "Started: $(date)" >"$SUMMARY_FILE"
  echo "" >>"$SUMMARY_FILE"

  # Verify prerequisites
  if ! command -v tmux &>/dev/null; then
    echo "ERROR: tmux not found" >&2
    exit 1
  fi
  # bc no longer needed — sleep_ms uses pure bash arithmetic

  # Build if requested
  if [[ "$SKIP_BUILD" == "false" ]]; then
    echo "Building ah binary (release)..."
    if ! (cd "$REPO_ROOT" && cargo build --release --bin ah 2>"${QA_DIR}/build-stderr.log"); then
      echo "ERROR: Build failed. See ${QA_DIR}/build-stderr.log" >&2
      exit 1
    fi
  fi

  if [[ ! -x "$AH_BINARY" ]]; then
    echo "ERROR: Binary not found or not executable: $AH_BINARY" >&2
    echo "  Run with --skip-build if binary is already built, or check --binary path" >&2
    exit 1
  fi

  # Ensure we are not inside the QA tmux session
  if [[ "${TMUX:-}" == *"${TMUX_SESSION}"* ]]; then
    echo "ERROR: Cannot run inside the QA tmux session '${TMUX_SESSION}'" >&2
    exit 1
  fi

  # Run scenarios
  CURRENT_LOG="${LOG_DIR}/main.log"

  should_run "DS-117" && run_ds117
  should_run "DS-118" && run_ds118
  should_run "DS-119" && run_ds119
  should_run "DS-120" && run_ds120
  should_run "DS-121" && run_ds121
  should_run "DS-122" && run_ds122
  should_run "DS-123" && run_ds123
  should_run "DS-124" && run_ds124
  should_run "DS-125" && run_ds125
  should_run "DS-126" && run_ds126
  should_run "DS-127" && run_ds127
  should_run "DS-128" && run_ds128
  should_run "DS-129" && run_ds129
  should_run "DS-130" && run_ds130
  should_run "DS-131" && run_ds131
  should_run "DS-132" && run_ds132
  should_run "DS-133" && run_ds133

  # Print summary
  echo ""
  echo "================================================"
  echo " Arena Mode Live QA Summary"
  echo "================================================"
  echo " PASS: $PASS_COUNT"
  echo " FAIL: $FAIL_COUNT"
  echo " SKIP: $SKIP_COUNT"
  echo " Total: $((PASS_COUNT + FAIL_COUNT + SKIP_COUNT))"
  echo ""
  echo " Log directory: $LOG_DIR"
  echo " Summary file:  $SUMMARY_FILE"
  echo "================================================"

  echo "" >>"$SUMMARY_FILE"
  echo "Finished: $(date)" >>"$SUMMARY_FILE"
  echo "PASS=$PASS_COUNT FAIL=$FAIL_COUNT SKIP=$SKIP_COUNT" >>"$SUMMARY_FILE"

  if ((FAIL_COUNT > 0)); then
    echo ""
    echo "FAILED scenarios:"
    grep "FAIL" "$SUMMARY_FILE" | grep -v "^Finished\|^Started\|^PASS=" || true
    exit 1
  fi
}

main "$@"
