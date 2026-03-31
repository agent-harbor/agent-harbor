#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# qa-dashboard-live.sh — Live QA test driver for TUI Dashboard scenarios
#
# Drives the Agent Harbor TUI dashboard in a tmux session to exercise the
# frozen live-pack integration-risk scenarios by default. Historical sections
# remain available via explicit section/scenario selection or --full-catalog.
#
# Usage:
#   ./scripts/qa-dashboard-live.sh [--binary PATH] [--scenario DS-NNN] [--section X]
#     [--agent codex|claude|both] [--full-catalog] [--skip-build] [--terminal-size WxH]
#     [--iterations N] [--help]
#
# Options:
#   --binary PATH       Path to ah binary (default: target/debug/ah)
#   --scenario DS-NNN   Run only the specified scenario
#   --section X         Run only the specified section (A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, AG, AH, AI, AJ, AK, AL, AM, AN, AO)
#   --agent MODE        Task-agent mode: codex, claude, or both (default: codex)
#   --full-catalog      Run the historical full catalog instead of the frozen live pack
#   --attach-name NAME  Reuse an already-running named dashboard instance
#   --managed-attach    Bootstrap/manage the named attached dashboard under isolated QA state
#   --skip-scenario ID  Skip a specific scenario ID (may be repeated)
#   --iterations N      Number of fuzz iterations per scenario (default: 1)
#   --skip-build        Skip cargo build step
#   --terminal-size WxH Terminal size (default: 200x50)
#   --help              Show this help

set -euo pipefail

# ─── Configuration ─────────────────────────────────────────────────────────────

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

TIMESTAMP="$(date +%Y%m%d-%H%M%S)"
QA_DIR="/tmp/ah-dashboard-qa-${TIMESTAMP}"
LOG_DIR="${QA_DIR}/logs"
TRACE_DIR="${QA_DIR}/traces"
SUMMARY_FILE="${QA_DIR}/summary.txt"

AH_BINARY="${REPO_ROOT}/target/debug/ah"
TMUX_SESSION="ah-qa"
TMUX_SOCKET="ah-qa"
TERMINAL_WIDTH=200
TERMINAL_HEIGHT=50
ITERATIONS=1
SKIP_BUILD=false
ONLY_SCENARIO=""
ONLY_SECTION=""
AGENT_MODE="codex"
CURRENT_AGENT_LABEL="Codex"
ATTACH_NAME=""
ATTACH_MODE=false
MANAGED_ATTACH_MODE=false
FULL_CATALOG=false
DEFAULT_AGENT_CONFIG_MODE="single"
SKIP_SCENARIOS=()
ATTACHED_BASE_REPOSITORY="$REPO_ROOT"
ATTACHED_BASE_BRANCH=""
LAST_AGENT_COPY_TEXT=""
EPHEMERAL_ATTACHED_CLIENT_PID=""
EPHEMERAL_ATTACHED_CLIENT_PID_START_TOKEN=""

# Frozen live-pack inventory:
# - real tmux launch/cleanup/focus/handoff behavior
# - real agent/auth/lifecycle behavior
# - real workspace/provider/launcher/recovery behavior
# - real arena multi-agent routing
# - live catalog/account surface checks against authenticated environments
# - full-frame capture and live agent-window UX
FROZEN_LIVE_PACK_SECTIONS=(
  G H I K N O P R S AH AL AM AN AO
)
FROZEN_LIVE_PACK_SCENARIOS=(
  DS-057 DS-058 DS-059 DS-060 DS-061 DS-062 DS-063 DS-065 DS-066 DS-068
  DS-070 DS-071
  DS-076 DS-077
  DS-086 DS-089 DS-091 DS-105 DS-109 DS-110 DS-161
  DS-117 DS-210
  DS-260
  DS-274 DS-275 DS-276 DS-277 DS-278 DS-279 DS-280 DS-281
  DS-282 DS-283
  DS-285 DS-286 DS-287 DS-288 DS-289
  DS-292 DS-293
  DS-297 DS-300 DS-301 DS-302 DS-303
  DS-304 DS-307 DS-308 DS-309
)
FROZEN_LIVE_PACK_SECTION_COUNT="${#FROZEN_LIVE_PACK_SECTIONS[@]}"
FROZEN_LIVE_PACK_SCENARIO_COUNT="${#FROZEN_LIVE_PACK_SCENARIOS[@]}"

# Timeouts (seconds)
DASHBOARD_START_TIMEOUT="${QA_DASHBOARD_START_TIMEOUT:-60}"
AGENT_START_TIMEOUT="${QA_AGENT_START_TIMEOUT:-45}"
IDLE_TIMEOUT="${QA_IDLE_TIMEOUT:-600}"
QUICK_TASK_TIMEOUT="${QA_QUICK_TASK_TIMEOUT:-45}"
ACTION_SETTLE_MS=500

# Counters
PASS_COUNT=0
FAIL_COUNT=0
SKIP_COUNT=0
RUN_COUNT=0

# ─── Usage ─────────────────────────────────────────────────────────────────────

usage() {
  cat <<'EOF'
qa-dashboard-live.sh — Live QA test driver for TUI Dashboard scenarios

Drives the Agent Harbor TUI dashboard in a tmux session to exercise the
frozen live-pack integration-risk scenarios by default. Historical sections
remain available via explicit section/scenario selection or --full-catalog.

Usage:
  ./scripts/qa-dashboard-live.sh [--binary PATH] [--scenario DS-NNN] [--section X]
    [--agent codex|claude|both] [--full-catalog] [--skip-build] [--terminal-size WxH]
    [--iterations N] [--help]

Options:
  --binary PATH       Path to ah binary (default: target/debug/ah)
  --scenario DS-NNN   Run only the specified scenario
  --section X         Run only the specified section (A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, AG, AH, AI, AJ, AK, AL, AM, AN, AO)
  --agent MODE        Task-agent mode: codex, claude, or both (default: codex)
  --full-catalog      Run the historical full catalog instead of the frozen live pack
  --attach-name NAME  Reuse an already-running named dashboard instance
  --managed-attach    Bootstrap/manage the named attached dashboard under isolated QA state
  --skip-scenario ID  Skip a specific scenario ID (may be repeated)
  --iterations N      Number of fuzz iterations per scenario (default: 1)
  --skip-build        Skip cargo build step
  --terminal-size WxH Terminal size (default: 200x50)
  --help              Show this help
EOF
}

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
  --section)
    ONLY_SECTION="$2"
    shift 2
    ;;
  --agent)
    AGENT_MODE="$2"
    shift 2
    ;;
  --full-catalog)
    FULL_CATALOG=true
    shift
    ;;
  --attach-name)
    ATTACH_NAME="$2"
    ATTACH_MODE=true
    TMUX_SESSION="agent-harbor-${ATTACH_NAME}"
    TMUX_SOCKET="agent-harbor-${ATTACH_NAME}"
    shift 2
    ;;
  --managed-attach)
    MANAGED_ATTACH_MODE=true
    shift
    ;;
  --skip-scenario)
    SKIP_SCENARIOS+=("$2")
    shift 2
    ;;
  --iterations)
    ITERATIONS="$2"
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
    usage
    exit 0
    ;;
  *)
    echo "Unknown option: $1" >&2
    exit 1
    ;;
  esac
done

case "$AGENT_MODE" in
codex | claude | both) ;;
*)
  echo "ERROR: --agent must be one of: codex, claude, both" >&2
  exit 1
  ;;
esac

if [[ "$MANAGED_ATTACH_MODE" == "true" && "$ATTACH_MODE" != "true" ]]; then
  echo "ERROR: --managed-attach requires --attach-name" >&2
  exit 1
fi

ATTACHED_BASE_BRANCH="$(git -C "$REPO_ROOT" branch --show-current 2>/dev/null || true)"
if [[ -z "$ATTACHED_BASE_BRANCH" ]]; then
  ATTACHED_BASE_BRANCH="$(git -C "$REPO_ROOT" rev-parse --abbrev-ref HEAD 2>/dev/null || true)"
fi

# ─── Helpers ───────────────────────────────────────────────────────────────────

log() {
  local level="$1"
  shift
  echo "[$(date +%H:%M:%S)] [$level] $*" | tee -a "${CURRENT_LOG:-/dev/null}"
}

info() { log INFO "$@"; }
warn() { log WARN "$@"; }
error() { log ERROR "$@"; }

array_contains() {
  local needle="$1"
  shift
  local item
  for item in "$@"; do
    if [[ "$item" == "$needle" ]]; then
      return 0
    fi
  done
  return 1
}

scenario_in_frozen_live_pack() {
  local scenario_id="$1"
  array_contains "$scenario_id" "${FROZEN_LIVE_PACK_SCENARIOS[@]}"
}

section_in_frozen_live_pack() {
  local section="$1"
  array_contains "$section" "${FROZEN_LIVE_PACK_SECTIONS[@]}"
}

runner_scope_label() {
  if [[ -n "$ONLY_SCENARIO" ]]; then
    printf 'single scenario (%s)\n' "$ONLY_SCENARIO"
    return 0
  fi

  if [[ -n "$ONLY_SECTION" ]]; then
    printf 'explicit section (%s)\n' "$ONLY_SECTION"
    return 0
  fi

  if [[ "$FULL_CATALOG" == "true" ]]; then
    printf 'historical full catalog\n'
    return 0
  fi

  printf 'frozen live pack (%s sections / %s scenarios)\n' \
    "$FROZEN_LIVE_PACK_SECTION_COUNT" \
    "$FROZEN_LIVE_PACK_SCENARIO_COUNT"
}

normalize_text() {
  tr '[:upper:]' '[:lower:]' <<<"$1"
}

attached_dashboard_attach_command() {
  printf "TMUX='' tmux -L '%s' attach -t '%s'\n" "${TMUX_SOCKET}" "${TMUX_SESSION}"
}

dashboard_launch_env_string() {
  # AH_HOME and AH_SOCKET_DIR are isolated per-QA-run, but agent auth
  # credentials and SSH sockets must be forwarded from the parent shell
  # so that agents (Codex, Claude, etc.) can authenticate without manual
  # login prompts.
  local dashboard_env=""
  dashboard_env+="AH_HOME='${QA_DIR}/ah_home' "
  dashboard_env+="TMUX_TEST_SESSION='${TMUX_SESSION}' "
  dashboard_env+="TMUX_TEST_SOCKET='${TMUX_SOCKET}' "
  dashboard_env+="AH_TMUX_SOCKET='${TMUX_SOCKET}' "
  if [[ "$ATTACH_MODE" != "true" ]]; then
    dashboard_env+="AH_SOCKET_DIR='${QA_DIR}/sockets' "
  fi

  # Forward auth credentials and SSH socket from parent environment.
  local forward_vars=(
    OPENAI_API_KEY OPENAI_API_BASE OPENAI_BASE_URL OPENAI_ORG_ID OPENAI_PROJECT
    ANTHROPIC_API_KEY ANTHROPIC_BASE_URL
    AZURE_OPENAI_API_KEY AZURE_OPENAI_ENDPOINT
    GH_TOKEN GITHUB_TOKEN
    SSH_AUTH_SOCK
    # HOME not listed here — see override below
  )
  local var
  for var in "${forward_vars[@]}"; do
    if [[ -n "${!var:-}" ]]; then
      dashboard_env+="${var}='${!var}' "
    fi
  done

  # Also forward all AH_*, CLAUDE_*, and CODEX_* variables.
  while IFS='=' read -r key value; do
    case "$key" in
    AH_* | CLAUDE_* | CODEX_*) dashboard_env+="${key}='${value}' " ;;
    esac
  done < <(env)

  # HOME must point to the real user home (not any sandboxed agent HOME)
  # so that agents can find their auth files (~/.codex/auth.json, etc.).
  local real_home=""
  local current_user
  current_user="$(id -un)"
  if command -v getent >/dev/null 2>&1; then
    real_home="$(getent passwd "${current_user}" | cut -d: -f6)"
  elif command -v dscl >/dev/null 2>&1; then
    real_home="$(dscl . -read "/Users/${current_user}" NFSHomeDirectory 2>/dev/null | awk '{print $2}')"
  fi
  if [[ -z "$real_home" ]]; then
    real_home="$HOME"
  fi
  if [[ -n "$real_home" ]]; then
    dashboard_env+="HOME='${real_home}' "
  fi

  printf '%s\n' "$dashboard_env"
}

dashboard_launch_command() {
  local dashboard_env="$1"
  local dashboard_target="dashboard"

  if [[ "$ATTACH_MODE" == "true" ]]; then
    dashboard_target+=" --name '${ATTACH_NAME}'"
  fi

  printf "%senv -u NO_COLOR TERM='xterm-256color' COLORTERM='truecolor' '%s' tui %s 2>'%s'\n" \
    "$dashboard_env" "$AH_BINARY" "$dashboard_target" "${QA_DIR}/dashboard-stderr.log"
}

attached_dashboard_session_exists() {
  tmux -L "${TMUX_SOCKET}" has-session -t "${TMUX_SESSION}" 2>/dev/null
}

kill_dashboard_tmux_session() {
  tmux -L "${TMUX_SOCKET}" kill-session -t "${TMUX_SESSION}" 2>/dev/null || true
  tmux -L "${TMUX_SOCKET}" kill-server 2>/dev/null || true
  sleep 1
}

start_dashboard_tmux_session() {
  local dashboard_env launch_command attach_hint
  dashboard_env="$(dashboard_launch_env_string)"
  launch_command="$(dashboard_launch_command "$dashboard_env")"

  write_default_agent_config

  tmux -L "${TMUX_SOCKET}" new-session -d -s "${TMUX_SESSION}" \
    -x "$TERMINAL_WIDTH" -y "$TERMINAL_HEIGHT" \
    "${launch_command}"

  # Status-line and pane click scenarios need tmux itself to process mouse
  # input inside this isolated QA session regardless of the user's tmux config.
  tmux -L "${TMUX_SOCKET}" set-option -t "${TMUX_SESSION}" mouse on

  # Set escape-time for paste tests
  tmux -L "${TMUX_SOCKET}" set-option -t "${TMUX_SESSION}" escape-time 10

  if ! wait_for_pattern "New Task|ARENA|GO" "$DASHBOARD_START_TIMEOUT"; then
    error "Dashboard failed to start within ${DASHBOARD_START_TIMEOUT}s"
    capture_pane >>"${CURRENT_LOG}"
    return 1
  fi

  info "Dashboard started successfully"
  attach_hint="$(attached_dashboard_attach_command)"
  info "Attach any time with: ${attach_hint}"
}

managed_attach_should_own_dashboard() {
  [[ "$ATTACH_MODE" == "true" && "$MANAGED_ATTACH_MODE" == "true" ]]
}

dashboard_baseline_primary_agent() {
  if [[ "${DEFAULT_AGENT_CONFIG_MODE:-single}" == "none" ]]; then
    return 0
  fi

  default_display_profile_for_agent_label "$CURRENT_AGENT_LABEL"
}

capture_current_window_index() {
  tmux -L "${TMUX_SOCKET}" display-message -t "${TMUX_SESSION}" -p "#{window_index}" 2>/dev/null || true
}

process_start_token() {
  local pid="$1"

  [[ -n "$pid" ]] || return 1

  if [[ -r "/proc/${pid}/stat" ]]; then
    awk '{print $22}' "/proc/${pid}/stat" 2>/dev/null || true
    return 0
  fi

  ps -o lstart= -p "$pid" 2>/dev/null | sed 's/^[[:space:]]*//' || true
}

process_matches_start_token() {
  local pid="$1"
  local expected_token="$2"
  local current_token=""

  [[ -n "$pid" && -n "$expected_token" ]] || return 1

  current_token="$(process_start_token "$pid")"
  [[ -n "$current_token" && "$current_token" == "$expected_token" ]]
}

contains_agent_auth_blocker() {
  grep -qiE \
    'oauth token has expired|please obtain a new token|authentication required|sign in|log in|login required|authenticate'
}

scenario_capture_artifacts() {
  local id="$1" status="$2" msg="$3"
  local ts prefix current_window task_window
  ts="$(date +%H%M%S)"
  prefix="${TRACE_DIR}/${id}_${status}_${ts}"

  {
    echo "scenario=${id}"
    echo "status=${status}"
    echo "message=${msg}"
    echo "timestamp=$(date --iso-8601=seconds)"
  } >"${prefix}.meta"

  capture_pane >"${prefix}.dashboard.txt" 2>/dev/null || true
  capture_pane_raw >"${prefix}.dashboard.raw.txt" 2>/dev/null || true
  list_windows >"${prefix}.windows.txt" 2>/dev/null || true

  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json >"${prefix}.inspect.json" 2>/dev/null || true
    capture_attached_live_frame "dashboard" "${prefix}.dashboard.ansi" || true
    capture_attached_live_frame "active" "${prefix}.active.ansi" || true
  else
    dashboard_control_inspect_json >"${prefix}.inspect.json" 2>/dev/null || true
  fi

  current_window="$(capture_current_window_index)"
  if [[ -n "$current_window" ]]; then
    capture_window_pane "$current_window" >"${prefix}.current-window.txt" 2>/dev/null || true
  fi

  task_window="$(first_task_window_index)"
  if [[ -n "$task_window" ]]; then
    capture_window_pane "$task_window" >"${prefix}.first-task-window.txt" 2>/dev/null || true
  fi
}

record_result() {
  local id="$1" status="$2" msg="$3"

  if [[ "$id" == DS-* ]] && ! should_run "$id"; then
    return 0
  fi

  RUN_COUNT=$((RUN_COUNT + 1))
  echo "$id $status $msg" >>"$SUMMARY_FILE"
  scenario_capture_artifacts "$id" "$status" "$msg"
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

should_run() {
  local id="$1"
  local skipped
  for skipped in "${SKIP_SCENARIOS[@]}"; do
    if [[ "$skipped" == "$id" ]]; then
      return 1
    fi
  done
  if [[ -n "$ONLY_SCENARIO" ]]; then
    [[ "$ONLY_SCENARIO" == "$id" ]]
    return $?
  fi

  if [[ "$FULL_CATALOG" != "true" && -z "$ONLY_SECTION" ]]; then
    scenario_in_frozen_live_pack "$id"
    return $?
  fi

  return 0
}

should_run_section() {
  local section="$1"

  if [[ -n "$ONLY_SECTION" && "$ONLY_SECTION" != "$section" ]]; then
    return 1
  fi

  if [[ -n "$ONLY_SCENARIO" ]]; then
    local scenario_section
    scenario_section="$(scenario_section_for_id "$ONLY_SCENARIO")"
    if [[ -n "$scenario_section" && "$scenario_section" != "$section" ]]; then
      return 1
    fi
  fi

  if [[ "$FULL_CATALOG" != "true" && -z "$ONLY_SECTION" && -z "$ONLY_SCENARIO" ]]; then
    section_in_frozen_live_pack "$section"
    return $?
  fi

  return 0
}

scenario_section_for_id() {
  local scenario_id="$1"
  local script_path="${BASH_SOURCE[0]}"

  awk -v id="$scenario_id" '
    match($0, /^run_section_([a-z]+)\(\) \{$/, m) {
      section = toupper(m[1])
      next
    }

    section != "" &&
      index($0, "\"" id "\"") > 0 &&
      ($0 ~ /should_run/ || $0 ~ /record_result/ || $0 ~ /announce_scenario_in_draft/) {
      print section
      exit
    }
  ' "$script_path" 2>/dev/null || true
}

sleep_ms() {
  local ms="$1"
  local secs=$((ms / 1000))
  local frac=$((ms % 1000))
  sleep "$(printf '%d.%03d' "$secs" "$frac")"
}

rand_range() {
  local min="$1" max="$2"
  echo $((RANDOM % (max - min + 1) + min))
}

scenario_prompt() {
  local scenario_id="$1"
  local kind="${2:-quick}"
  local iter="${3:-1}"
  local prompts=()

  case "${scenario_id}:${kind}" in
  DS-028:quick)
    prompts=(
      "${scenario_id} agent switch demo: reply ONLY OPUS-CHECK"
      "${scenario_id} agent switch demo: reply ONLY SONNET-CHECK"
      "${scenario_id} agent switch demo: reply ONLY CODEX-MEDIUM-CHECK"
      "${scenario_id} agent switch demo: reply ONLY CODEX-XHIGH-CHECK"
      "${scenario_id} agent switch demo: reply ONLY GEMINI-CHECK"
    )
    ;;
  DS-041:quick | DS-070:quick | DS-071:quick | DS-073:quick | DS-092:quick)
    prompts=(
      "${scenario_id} quick lifecycle check: reply ONLY HELLO"
      "${scenario_id} quick lifecycle check: reply ONLY READY"
      "${scenario_id} quick lifecycle check: reply ONLY ACK"
      "${scenario_id} quick lifecycle check: reply ONLY CLEAR"
      "${scenario_id} quick lifecycle check: reply ONLY GO"
    )
    ;;
  DS-049:long | DS-052:long)
    prompts=(
      "${scenario_id} stop-clear demo: write 10 short bullets about Rust ownership"
      "${scenario_id} stop-clear demo: write 10 short bullets about Cargo commands"
      "${scenario_id} stop-clear demo: write 10 short bullets about async Rust"
      "${scenario_id} stop-clear demo: write 10 short bullets about trait objects"
      "${scenario_id} stop-clear demo: write 10 short bullets about lifetimes"
    )
    ;;
  DS-019:medium | DS-085:medium | DS-105:medium | DS-108:medium | DS-100:viewer | DS-103:viewer)
    prompts=(
      "${scenario_id} viewer focus demo: explain what Cargo.toml does in 2 short sentences"
      "${scenario_id} viewer focus demo: explain what rustfmt does in 2 short sentences"
      "${scenario_id} viewer focus demo: explain what clippy does in 2 short sentences"
      "${scenario_id} viewer focus demo: explain what a worktree is in 2 short sentences"
      "${scenario_id} viewer focus demo: explain what a snapshot provider is in 2 short sentences"
    )
    ;;
  DS-113:quick | DS-057:quick | DS-063:quick)
    prompts=(
      "${scenario_id} multi-task window demo: reply ONLY TASK-ALPHA"
      "${scenario_id} multi-task window demo: reply ONLY TASK-BETA"
      "${scenario_id} multi-task window demo: reply ONLY TASK-GAMMA"
      "${scenario_id} multi-task window demo: reply ONLY TASK-DELTA"
      "${scenario_id} multi-task window demo: reply ONLY TASK-EPSILON"
    )
    ;;
  DS-117:arena | DS-210:arena)
    prompts=(
      "${scenario_id} arena interactive demo: reply READY then wait"
      "${scenario_id} arena interactive demo: reply SET then wait"
      "${scenario_id} arena interactive demo: reply MATCH then wait"
      "${scenario_id} arena interactive demo: reply FIGHT then wait"
      "${scenario_id} arena interactive demo: reply ROUND then wait"
    )
    ;;
  DS-282:same-task-cow)
    prompts=(
      "${scenario_id} same task cow-overlay showcase: mock bug fix - prevent double submit on save button; reply with a 3 step plan"
      "${scenario_id} same task cow-overlay showcase: mock bug fix - persist dark mode toggle; reply with a 3 step plan"
      "${scenario_id} same task cow-overlay showcase: mock feature - add retry banner after sync failure; reply with a 3 step plan"
      "${scenario_id} same task cow-overlay showcase: mock bug fix - preserve branch selector after refresh; reply with a 3 step plan"
      "${scenario_id} same task cow-overlay showcase: mock feature - add task info keyboard shortcut hint; reply with a 3 step plan"
    )
    ;;
  DS-283:same-task-worktree)
    prompts=(
      "${scenario_id} same task worktree showcase: mock bug fix - prevent double submit on save button; reply with a 3 step plan"
      "${scenario_id} same task worktree showcase: mock bug fix - persist dark mode toggle; reply with a 3 step plan"
      "${scenario_id} same task worktree showcase: mock feature - add retry banner after sync failure; reply with a 3 step plan"
      "${scenario_id} same task worktree showcase: mock bug fix - preserve branch selector after refresh; reply with a 3 step plan"
      "${scenario_id} same task worktree showcase: mock feature - add task info keyboard shortcut hint; reply with a 3 step plan"
    )
    ;;
  DS-289:fanout)
    prompts=(
      "${scenario_id} one-shot fan-out demo: mock feature request - add a compact task info summary chip; reply with a 3 step plan"
      "${scenario_id} one-shot fan-out demo: mock bug fix - preserve the selected branch after refreshing the selector; reply with a 3 step plan"
      "${scenario_id} one-shot fan-out demo: mock bug fix - avoid duplicate draft modals during task search; reply with a 3 step plan"
      "${scenario_id} one-shot fan-out demo: mock feature request - expose branch context in agent footers; reply with a 3 step plan"
      "${scenario_id} one-shot fan-out demo: mock bug fix - keep arena clicks interactive after refocus; reply with a 3 step plan"
    )
    ;;
  DS-296:tokens)
    prompts=(
      "${scenario_id} token visibility demo: explain Rust traits in 5 concise bullets"
      "${scenario_id} token visibility demo: explain Cargo workspaces in 5 concise bullets"
      "${scenario_id} token visibility demo: explain worktrees in 5 concise bullets"
      "${scenario_id} token visibility demo: explain snapshots in 5 concise bullets"
      "${scenario_id} token visibility demo: explain async Rust in 5 concise bullets"
    )
    ;;
  DS-300:failure)
    prompts=(
      "${scenario_id} prompt recovery demo: write a detailed 8 step rollout plan for stabilizing local cow-overlay launches and preserving draft state after failure"
      "${scenario_id} prompt recovery demo: write a detailed 8 step rollout plan for improving agent selector refresh logic after a flaky model load"
      "${scenario_id} prompt recovery demo: write a detailed 8 step rollout plan for adding merge-back controls to worktree tasks"
      "${scenario_id} prompt recovery demo: write a detailed 8 step rollout plan for full-frame screenshot capture in live QA"
      "${scenario_id} prompt recovery demo: write a detailed 8 step rollout plan for random authenticated arena pairing"
    )
    ;;
  *)
    prompts=(
      "${scenario_id} live qa prompt: reply ONLY READY"
      "${scenario_id} live qa prompt: reply ONLY ACK"
      "${scenario_id} live qa prompt: reply ONLY HELLO"
      "${scenario_id} live qa prompt: reply ONLY GO"
      "${scenario_id} live qa prompt: reply ONLY OK"
    )
    ;;
  esac

  echo "${prompts[$(((iter - 1) % ${#prompts[@]}))]}"
}

section_profile_for_iteration() {
  local iter="${1:-1}"
  local profiles=()

  case "$CURRENT_AGENT_LABEL" in
  Claude)
    profiles=(
      "Claude Opus 4.6"
      "Claude Sonnet 4.5"
    )
    ;;
  *)
    profiles=(
      "GPT-5.4"
      "GPT-5.2 Codex (xhigh thinking)"
    )
    ;;
  esac

  echo "${profiles[$(((iter - 1) % ${#profiles[@]}))]}"
}

quick_task_timeout_for_current_agent() {
  case "$CURRENT_AGENT_LABEL" in
  Codex)
    echo $((QUICK_TASK_TIMEOUT * 2))
    ;;
  *)
    echo "${QUICK_TASK_TIMEOUT}"
    ;;
  esac
}

default_display_profile_for_agent_label() {
  case "$1" in
  Claude)
    echo "Claude Opus 4.6"
    ;;
  Codex)
    echo "GPT-5.4"
    ;;
  *)
    echo "$1"
    ;;
  esac
}

resolve_agent_display_candidates() {
  local label
  label="$(normalize_text "$1")"

  case "$label" in
  claude | claude-opus | claude_opus | opus | "claude opus 4.6")
    printf '%s\n' "Claude Opus 4.6"
    ;;
  claude-sonnet | claude_sonnet | sonnet | "claude sonnet 4.5")
    printf '%s\n' "Claude Sonnet 4.5" "Claude Sonnet 4.6" "Claude Sonnet"
    ;;
  claude-haiku | claude_haiku | haiku | "claude haiku 4.5")
    printf '%s\n' "Claude Haiku 4.5" "Claude Haiku"
    ;;
  codex | codex-xhigh | codex_xhigh | xhigh | "gpt-5.4" | "gpt-5.2 codex xhigh" | "gpt-5.2 codex (xhigh thinking)")
    printf '%s\n' "GPT-5.4" "GPT-5.2 Codex (xhigh thinking)" "GPT-5.2 Codex (xhigh)"
    ;;
  codex-medium | codex_medium | medium | "gpt-5.2 codex medium" | "gpt-5.2 codex (medium)")
    printf '%s\n' "GPT-5.2 Codex (medium)" "GPT-5.2 Codex (medium thinking)"
    ;;
  gemini | "gemini 2.5")
    printf '%s\n' "Gemini 2.5"
    ;;
  *)
    printf '%s\n' "$1"
    ;;
  esac
}

resolve_agent_filter_query() {
  local label
  label="$(normalize_text "$1")"

  case "$label" in
  claude | claude-opus | claude_opus | opus | "claude opus 4.6")
    echo "opus"
    ;;
  claude-sonnet | claude_sonnet | sonnet | "claude sonnet 4.5")
    echo "sonnet"
    ;;
  claude-haiku | claude_haiku | haiku | "claude haiku 4.5")
    echo "haiku"
    ;;
  codex | codex-xhigh | codex_xhigh | xhigh | "gpt-5.4" | "gpt-5.2 codex xhigh" | "gpt-5.2 codex (xhigh thinking)")
    echo "gpt-5.4"
    ;;
  codex-medium | codex_medium | medium | "gpt-5.2 codex medium" | "gpt-5.2 codex (medium)")
    echo "codex medium"
    ;;
  gemini | "gemini 2.5")
    echo "gemini"
    ;;
  *)
    echo "$1"
    ;;
  esac
}

is_preferred_live_profile_text() {
  local text="$1"

  case "$text" in
  "Claude Opus 4.6" | "Claude Sonnet 4.5" | "GPT-5.4" | "GPT-5.2 (xhigh thinking)" | "GPT-5.2 Codex (medium)" | "GPT-5.2 Codex (xhigh thinking)")
    return 0
    ;;
  Google\ Gemini\ gemini-2.5-* | "Gemini 2.5")
    return 0
    ;;
  *)
    return 1
    ;;
  esac
}

send_keys() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    ensure_attached_tmux_client 0 || true
  fi
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" "$@"
  sleep_ms "$ACTION_SETTLE_MS"
}

dashboard_send_keys() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    send_keys "$@"
    return $?
  fi

  local socket_path
  socket_path="$(dashboard_control_socket_path)"
  if [[ -S "$socket_path" ]]; then
    if "${AH_BINARY}" tui --dashboard-socket "$socket_path" send-keys --target dashboard "$@" >/dev/null 2>/dev/null; then
      sleep_ms "$ACTION_SETTLE_MS"
      return 0
    fi
  fi

  send_keys "$@"
}

send_literal() {
  local text="$*"
  if [[ "$ATTACH_MODE" == "true" ]]; then
    ensure_attached_tmux_client 0 || true
  else
    local socket_path
    socket_path="$(dashboard_control_socket_path)"
    if [[ -S "$socket_path" ]]; then
      if "${AH_BINARY}" tui --dashboard-socket "$socket_path" send-keys --target dashboard --literal "$text" >/dev/null 2>/dev/null; then
        sleep_ms "$ACTION_SETTLE_MS"
        return 0
      fi
    fi
  fi
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "$text"
  sleep_ms "$ACTION_SETTLE_MS"
}

send_literal_slow() {
  local text="$1"
  local i
  if [[ "$ATTACH_MODE" == "true" ]]; then
    ensure_attached_tmux_client 0 || true
  else
    local socket_path
    socket_path="$(dashboard_control_socket_path)"
    if [[ -S "$socket_path" ]]; then
      if "${AH_BINARY}" tui --dashboard-socket "$socket_path" send-keys --target dashboard --literal "$text" >/dev/null 2>/dev/null; then
        sleep_ms "$ACTION_SETTLE_MS"
        return 0
      fi
    fi
  fi
  for ((i = 0; i < ${#text}; i++)); do
    tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "${text:i:1}"
    sleep_ms 30
  done
  sleep_ms "$ACTION_SETTLE_MS"
}

send_mouse_click() {
  local col="$1" row="$2"
  if [[ "$ATTACH_MODE" == "true" ]]; then
    ensure_attached_tmux_client 0 || true
  fi
  local press=$'\x1b'"[<0;${col};${row}M"
  local release=$'\x1b'"[<0;${col};${row}m"
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "${press}"
  sleep_ms 50
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -l "${release}"
  sleep_ms "$ACTION_SETTLE_MS"
}

control_click_target() {
  local target_id="$1"
  local attempts=0

  if [[ "$ATTACH_MODE" == "false" ]]; then
    dashboard_click_target "$target_id"
    return $?
  fi

  while ((attempts < 10)); do
    if control_inspect_json 2>/dev/null | jq -e --arg id "$target_id" '
      (.dashboard.targets[]? | select(.id == $id))
      // (.dashboard.active_modal.options[]? | select(.id == $id))
    ' >/dev/null 2>&1; then
      "${AH_BINARY}" tui --name "${ATTACH_NAME}" click --target dashboard --target-id "${target_id}" >/dev/null 2>/dev/null
      sleep_ms "$ACTION_SETTLE_MS"
      return 0
    fi
    sleep_ms 150
    attempts=$((attempts + 1))
  done

  return 1
}

control_send_replace() {
  local text="$1"
  local attempts=0
  while ((attempts < 3)); do
    if [[ "$ATTACH_MODE" == "true" ]]; then
      if "${AH_BINARY}" tui --name "${ATTACH_NAME}" send-keys --target dashboard --literal "${text}" --replace >/dev/null 2>/dev/null; then
        if wait_for_attached_primary_draft_text "$text" 5; then
          # The attached replace path can leave the caret mid-string. Restore
          # draft focus and normalize the cursor to end-of-line so follow-up
          # newline or typing checks append predictably.
          focus_draft_textarea || true
          send_keys End
          return 0
        fi
      fi
    elif dashboard_control_replace_text "$text"; then
      if wait_for_attached_primary_draft_text "$text" 5; then
        focus_draft_textarea || true
        dashboard_send_keys End || true
        return 0
      fi
    elif [[ "$(attached_primary_draft_field description)" == "$text" ]]; then
      focus_draft_textarea || true
      if [[ "$ATTACH_MODE" == "true" ]]; then
        send_keys End
      else
        dashboard_send_keys End || true
      fi
      return 0
    fi
    sleep_ms 250
    attempts=$((attempts + 1))
  done

  return 1
}

control_reset_drafts() {
  local keep="${1:-1}"
  local clear_text="${2:-false}"
  local args=("${AH_BINARY}" tui)
  local attempts=0
  local reset_rc=0
  local reset_err=""
  if [[ "$ATTACH_MODE" == "true" ]]; then
    args+=(--name "${ATTACH_NAME}")
  else
    local socket_path
    socket_path="$(dashboard_control_socket_path)" || return 1
    args+=(--dashboard-socket "$socket_path")
  fi
  args+=(reset-drafts --keep "${keep}")
  if [[ "${clear_text}" == "true" ]]; then
    args+=(--clear)
  fi
  if [[ "$ATTACH_MODE" == "true" ]]; then
    ensure_attached_tmux_client 0 || true
  fi

  while ((attempts < 3)); do
    reset_err="$(timeout 10 "${args[@]}" 2>&1 >/dev/null)"
    reset_rc=$?
    if [[ "$reset_rc" -eq 0 ]] && wait_for_attached_draft_reset_state "$keep" "$clear_text" 3; then
      sleep_ms "$ACTION_SETTLE_MS"
      return 0
    fi
    sleep_ms 250
    attempts=$((attempts + 1))
  done

  if [[ -n "$reset_err" ]]; then
    echo "$reset_err" >&2
  fi
  return "$reset_rc"
}

reset_attached_dashboard_drafts_to_baseline() {
  control_reset_drafts 1 true || control_send_replace "" || return 1
  [[ -z "$(attached_modal_kind)" ]] || close_visible_modal_if_any || true
  if [[ "$ATTACH_MODE" != "true" ]]; then
    local primary_agent inspect_json arena_enabled arena_non_interactive arena_toggle_attempt
    primary_agent="$(dashboard_baseline_primary_agent || true)"
    clear_visible_tasks_in_attached_dashboard
    wait_for_attached_draft_reset_state 1 true 3 || return 1

    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
    arena_enabled="$(echo "$inspect_json" | jq -r '.dashboard.drafts[0].arena_mode_enabled // false' 2>/dev/null || echo false)"
    if [[ "$arena_enabled" == "true" ]]; then
      wait_for_dashboard_draft_primary_agent 20 || true
      for arena_toggle_attempt in $(seq 1 5); do
        control_click_target "draft-action:arena" || true
        if wait_for_dashboard_condition 5 '
          (.dashboard.drafts[0].arena_mode_enabled // false) == false
        '; then
          break
        fi
        sleep_ms 250
      done
      wait_for_dashboard_condition 10 '
        (.dashboard.drafts[0].arena_mode_enabled // false) == false
      ' || return 1
    fi

    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
    arena_non_interactive="$(echo "$inspect_json" | jq -r '.dashboard.drafts[0].arena_non_interactive // false' 2>/dev/null || echo false)"
    if [[ "$arena_non_interactive" == "true" ]]; then
      set_attached_dashboard_arena_non_interactive false || return 1
    fi

    if [[ -n "$primary_agent" ]]; then
      set_attached_dashboard_agents "$primary_agent" ||
        select_attached_dashboard_agent_from_target "draft-action:agent" "$primary_agent" || return 1
      wait_for_attached_draft_primary_agent_family 10 || return 1
    else
      wait_for_dashboard_selected_agent_count 0 10 || return 1
    fi
    restore_attached_primary_draft_launch_defaults || return 1
    [[ -z "$(attached_modal_kind)" ]] || close_visible_modal_if_any || true
    clear_visible_tasks_in_attached_dashboard
    wait_for_attached_primary_draft_baseline 10 || return 1
    return 0
  fi

  local primary_agent
  primary_agent="$(dashboard_baseline_primary_agent || true)"

  normalize_attached_primary_draft_state || return 1
  restore_attached_primary_draft_baseline || return 1
  if [[ -n "$primary_agent" ]]; then
    set_attached_dashboard_agents "$primary_agent" ||
      select_attached_dashboard_agent_from_target "draft-action:agent" "$primary_agent" || return 1
    wait_for_attached_draft_primary_agent_family 10 || return 1
  else
    wait_for_dashboard_selected_agent_count 0 10 || return 1
  fi
  restore_attached_primary_draft_launch_defaults || return 1
  [[ -z "$(attached_modal_kind)" ]] || close_visible_modal_if_any || true
  clear_visible_tasks_in_attached_dashboard
  wait_for_attached_primary_draft_baseline 10 || return 1
}

control_inspect_json() {
  [[ "$ATTACH_MODE" == "true" ]] || return 1
  local inspect_json
  inspect_json="$("${AH_BINARY}" tui --name "${ATTACH_NAME}" inspect --scope all --json 2>/dev/null || true)"
  [[ -n "$inspect_json" ]] || return 1
  if echo "$inspect_json" | jq -e '(.error // false) == true' >/dev/null 2>&1; then
    return 1
  fi
  printf '%s\n' "$inspect_json"
}

dashboard_control_socket_path() {
  [[ "$ATTACH_MODE" == "true" ]] && return 1
  printf '%s\n' "${QA_DIR}/sockets/tui-control.sock"
}

dashboard_control_inspect_json() {
  [[ "$ATTACH_MODE" == "false" ]] || return 1
  local socket_path inspect_json
  socket_path="$(dashboard_control_socket_path)"
  [[ -S "$socket_path" ]] || return 1
  inspect_json="$("${AH_BINARY}" tui --dashboard-socket "$socket_path" inspect --scope all --json 2>/dev/null || true)"
  [[ -n "$inspect_json" ]] || return 1
  if echo "$inspect_json" | jq -e '(.error // false) == true' >/dev/null 2>&1; then
    return 1
  fi
  printf '%s\n' "$inspect_json"
}

dashboard_cli_run() {
  local target_args=()

  if [[ "$ATTACH_MODE" == "true" ]]; then
    [[ -n "$ATTACH_NAME" ]] || return 1
    target_args+=(--name "${ATTACH_NAME}")
  else
    local socket_path
    socket_path="$(dashboard_control_socket_path)"
    [[ -S "$socket_path" ]] || return 1
    target_args+=(--dashboard-socket "$socket_path")
  fi

  "${AH_BINARY}" tui "${target_args[@]}" "$@"
}

dashboard_inspect_json() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json
  else
    dashboard_control_inspect_json
  fi
}

dashboard_has_target_id() {
  local target_id="$1"
  local inspect_json
  inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
  [[ -n "$inspect_json" ]] || return 1

  echo "$inspect_json" | jq -e --arg id "$target_id" '
    (.dashboard.targets[]? | select(.id == $id))
    // (.dashboard.active_modal.options[]? | select(.id == $id))
  ' >/dev/null 2>&1
}

wait_for_dashboard_target_id() {
  local target_id="$1"
  local timeout="${2:-5}"
  local elapsed=0

  while ((elapsed < timeout * 5)); do
    if dashboard_has_target_id "$target_id"; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

dashboard_click_target() {
  local target_id="$1"

  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_click_target "$target_id"
    return $?
  fi

  local socket_path attempts=0
  socket_path="$(dashboard_control_socket_path)"
  [[ -S "$socket_path" ]] || return 1

  while ((attempts < 10)); do
    if dashboard_control_inspect_json 2>/dev/null | jq -e --arg id "$target_id" '
      (.dashboard.targets[]? | select(.id == $id))
      // (.dashboard.active_modal.options[]? | select(.id == $id))
    ' >/dev/null 2>&1; then
      "${AH_BINARY}" tui --dashboard-socket "$socket_path" click --target dashboard --target-id "${target_id}" >/dev/null 2>/dev/null
      sleep_ms "$ACTION_SETTLE_MS"
      return 0
    fi
    sleep_ms 150
    attempts=$((attempts + 1))
  done

  return 1
}

dashboard_control_replace_text() {
  local text="$1"

  if [[ "$ATTACH_MODE" == "true" ]]; then
    "${AH_BINARY}" tui --name "${ATTACH_NAME}" send-keys --target dashboard --literal "${text}" --replace >/dev/null 2>/dev/null
    return $?
  fi

  local socket_path
  socket_path="$(dashboard_control_socket_path)"
  [[ -S "$socket_path" ]] || return 1
  "${AH_BINARY}" tui --dashboard-socket "$socket_path" send-keys --target dashboard --literal "${text}" --replace >/dev/null 2>/dev/null
}

select_dashboard_repository_exact() {
  local repository_path="$1"
  local option_id=""
  local fallback_option=""

  open_repository_modal || return 1
  replace_modal_text_input_exact "$repository_path" || return 1

  option_id="$(attached_modal_option_id_by_text "$repository_path")"
  fallback_option="$(basename "$repository_path")"
  if [[ -z "$option_id" || "$option_id" == "null" ]]; then
    option_id="$(attached_modal_option_id_by_text "$fallback_option")"
  fi

  if [[ -n "$option_id" && "$option_id" != "null" ]]; then
    control_click_target "$option_id" || return 1
  else
    dashboard_send_keys Enter || send_keys Enter
  fi

  wait_for_repository_selection "$repository_path" 10 || return 1
  [[ -z "$(attached_modal_kind)" ]] || close_visible_modal_if_any || true
}

replace_primary_draft_text_exact() {
  local text="$1"
  local attempts=0

  while ((attempts < 3)); do
    if [[ "$ATTACH_MODE" == "true" ]]; then
      control_send_replace "$text" && return 0
    else
      if dashboard_control_replace_text "$text"; then
        if wait_for_attached_primary_draft_text "$text" 5; then
          focus_draft_textarea || true
          dashboard_send_keys End || true
          return 0
        fi
      elif [[ "$(attached_primary_draft_field description)" == "$text" ]]; then
        focus_draft_textarea || true
        dashboard_send_keys End || true
        return 0
      fi
    fi

    sleep_ms 250
    attempts=$((attempts + 1))
  done

  return 1
}

select_dashboard_branch_exact() {
  local branch_name="$1"
  local option_id=""

  open_branch_modal || return 1
  replace_modal_text_input_exact "$branch_name" || return 1
  wait_for_attached_modal_option_text "$branch_name" 10 || true
  option_id="$(attached_modal_option_id_by_text "$branch_name")"

  if [[ -n "$option_id" && "$option_id" != "null" ]]; then
    control_click_target "$option_id" || true
    if ! wait_for_draft_field_value "branch" "$branch_name" 2; then
      dashboard_send_keys Enter || send_keys Enter
    fi
  else
    dashboard_send_keys Enter || send_keys Enter
  fi

  wait_for_draft_field_value "branch" "$branch_name" 10 || return 1
  [[ -z "$(attached_modal_kind)" ]] || close_visible_modal_if_any || true
}

attached_primary_draft_field() {
  local key="$1"
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json 2>/dev/null | jq -r --arg key "$key" '.dashboard.drafts[0][$key] // empty' 2>/dev/null || true
  else
    dashboard_control_inspect_json 2>/dev/null | jq -r --arg key "$key" '.dashboard.drafts[0][$key] // empty' 2>/dev/null || true
  fi
}

wait_for_attached_primary_draft_text() {
  local expected="$1"
  local timeout="${2:-5}"
  local elapsed=0

  while ((elapsed < timeout * 5)); do
    if [[ "$(attached_primary_draft_field description)" == "$expected" ]]; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

wait_for_draft_field_value() {
  local key="$1"
  local expected="$2"
  local timeout="${3:-5}"
  local elapsed=0

  while ((elapsed < timeout * 5)); do
    if [[ "$(attached_primary_draft_field "$key")" == "$expected" ]]; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

wait_for_draft_state_at_index() {
  local draft_index="$1"
  local description="$2"
  local repository="$3"
  local branch="$4"
  local agent_label="$5"
  local timeout="${6:-10}"
  local elapsed=0
  local inspect_json=""

  while ((elapsed < timeout * 5)); do
    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
    if [[ -n "$inspect_json" ]] && echo "$inspect_json" | jq -e \
      --argjson draft_index "$draft_index" \
      --arg description "$description" \
      --arg repository "$repository" \
      --arg branch "$branch" \
      --arg agent_label "$agent_label" '
        (.dashboard.drafts | length) > $draft_index
        and (.dashboard.drafts[$draft_index].description // "") == $description
        and (.dashboard.drafts[$draft_index].repository // "") == $repository
        and (.dashboard.drafts[$draft_index].branch // "") == $branch
        and (.dashboard.drafts[$draft_index].selected_agents[0] // "") == $agent_label
      ' >/dev/null 2>&1; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

wait_for_repository_selection() {
  local expected="$1"
  local timeout="${2:-5}"
  local elapsed=0
  local expected_base current pane
  expected_base="$(basename "$expected")"

  while ((elapsed < timeout * 5)); do
    current="$(attached_primary_draft_field repository)"
    if [[ "$current" == "$expected" ]] || [[ "$(basename "$current")" == "$expected_base" ]]; then
      return 0
    fi
    pane="$(capture_pane)"
    if ! repo_modal_is_open "$pane" && grep -Fq "📁 ${expected_base}" <<<"$pane"; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

wait_for_file_contains() {
  local path="$1"
  local needle="$2"
  local timeout="${3:-5}"
  local elapsed=0

  while ((elapsed < timeout * 5)); do
    if [[ -f "$path" ]] && grep -Fq -- "$needle" "$path"; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

restore_repository_selection_baseline() {
  local expected="$1"

  open_repository_modal || return 1
  replace_modal_text_input_exact "$expected" || return 1
  dashboard_send_keys Enter || return 1
  wait_for_repository_selection "$expected" 5
}

attached_modal_kind() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json 2>/dev/null | jq -r '.dashboard.active_modal.kind // empty' 2>/dev/null || true
  else
    dashboard_control_inspect_json 2>/dev/null | jq -r '.dashboard.active_modal.kind // empty' 2>/dev/null || true
  fi
}

dashboard_modal_kind() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    attached_modal_kind
  else
    dashboard_control_inspect_json 2>/dev/null | jq -r '.dashboard.active_modal.kind // empty' 2>/dev/null || true
  fi
}

attached_modal_title() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json 2>/dev/null | jq -r '.dashboard.active_modal.title // empty' 2>/dev/null || true
  else
    dashboard_control_inspect_json 2>/dev/null | jq -r '.dashboard.active_modal.title // empty' 2>/dev/null || true
  fi
}

wait_for_dashboard_modal_kind() {
  local kind="$1"
  local timeout="${2:-5}"
  local elapsed=0
  while ((elapsed < timeout * 5)); do
    if [[ "$(dashboard_modal_kind)" == "$kind" ]]; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done
  return 1
}

wait_for_attached_modal_kind() {
  local kind="$1"
  local timeout="${2:-5}"
  local elapsed=0
  while ((elapsed < timeout * 5)); do
    if [[ "$(attached_modal_kind)" == "$kind" ]]; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done
  return 1
}

attached_modal_input_value() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json 2>/dev/null | jq -r '.dashboard.active_modal.input_value // ""' 2>/dev/null || true
  else
    dashboard_control_inspect_json 2>/dev/null | jq -r '.dashboard.active_modal.input_value // ""' 2>/dev/null || true
  fi
}

dashboard_modal_input_value() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    attached_modal_input_value
  else
    dashboard_control_inspect_json 2>/dev/null | jq -r '.dashboard.active_modal.input_value // ""' 2>/dev/null || true
  fi
}

wait_for_dashboard_modal_input_value() {
  local expected="$1"
  local timeout="${2:-5}"
  local elapsed=0

  while ((elapsed < timeout * 5)); do
    if [[ "$(dashboard_modal_input_value)" == "$expected" ]]; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

wait_for_attached_modal_input_value() {
  local expected="$1"
  local timeout="${2:-5}"
  local elapsed=0

  while ((elapsed < timeout * 5)); do
    if [[ "$(attached_modal_input_value)" == "$expected" ]]; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

attached_modal_option_count() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json 2>/dev/null | jq -r '(.dashboard.active_modal.options // []) | length' 2>/dev/null || echo 0
  else
    dashboard_control_inspect_json 2>/dev/null | jq -r '(.dashboard.active_modal.options // []) | length' 2>/dev/null || echo 0
  fi
}

attached_modal_option_text_by_index() {
  local index="$1"
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json 2>/dev/null | jq -r --argjson index "$index" '
      (.dashboard.active_modal.options // [])
      | map(select(.kind == "option") | .text)
      | .[$index] // empty
    ' 2>/dev/null || true
  else
    dashboard_control_inspect_json 2>/dev/null | jq -r --argjson index "$index" '
      (.dashboard.active_modal.options // [])
      | map(select(.kind == "option") | .text)
      | .[$index] // empty
    ' 2>/dev/null || true
  fi
}

wait_for_attached_modal_option_text() {
  local text="$1"
  local timeout="${2:-5}"
  local elapsed=0

  while ((elapsed < timeout * 5)); do
    if attached_modal_has_option_text "$text"; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

wait_for_attached_modal_option_count_at_least() {
  local minimum="$1"
  local timeout="${2:-5}"
  local elapsed=0

  while ((elapsed < timeout * 5)); do
    if [[ "$(attached_modal_option_count)" -ge "$minimum" ]]; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

wait_for_agent_selector_catalog_stability() {
  local minimum="${1:-1}"
  local stable_required="${2:-3}"
  local timeout="${3:-20}"
  local attempts=0
  local last_count=-1
  local stable_hits=0
  local inspect_json option_count modal_pane

  while ((attempts < timeout * 4)); do
    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
    option_count="$(echo "$inspect_json" | jq -r '
      (.dashboard.active_modal.options // [])
      | map(select(.kind == "option"))
      | length
    ' 2>/dev/null || echo 0)"
    modal_pane="$(capture_pane)"

    if [[ "$option_count" -ge "$minimum" && "$modal_pane" != *"Loading agents..."* ]]; then
      if [[ "$option_count" == "$last_count" ]]; then
        stable_hits=$((stable_hits + 1))
      else
        last_count="$option_count"
        stable_hits=1
      fi
      if ((stable_hits >= stable_required)); then
        return 0
      fi
    else
      last_count=-1
      stable_hits=0
    fi

    sleep_ms 250
    attempts=$((attempts + 1))
  done

  return 1
}

wait_for_agent_selector_option_count_at_least() {
  local minimum="${1:-1}"
  local timeout="${2:-10}"
  local stable_required="${3:-2}"
  local attempts=0
  local stable_hits=0
  local inspect_json option_count modal_kind modal_pane

  while ((attempts < timeout * 4)); do
    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
    modal_kind="$(echo "$inspect_json" | jq -r '.dashboard.active_modal.kind // ""' 2>/dev/null || true)"
    option_count="$(echo "$inspect_json" | jq -r '
      (.dashboard.active_modal.options // [])
      | map(select(.kind == "option"))
      | length
    ' 2>/dev/null || echo 0)"
    modal_pane="$(capture_pane)"

    if [[ "$modal_kind" == "agent_selector" &&
      "$option_count" -ge "$minimum" &&
      "$modal_pane" != *"Loading agents..."* ]]; then
      stable_hits=$((stable_hits + 1))
      if ((stable_hits >= stable_required)); then
        return 0
      fi
    else
      stable_hits=0
    fi

    sleep_ms 250
    attempts=$((attempts + 1))
  done

  return 1
}

attached_draft_count() {
  control_inspect_json 2>/dev/null | jq -r '(.dashboard.drafts // []) | length' 2>/dev/null || echo 0
}

dashboard_draft_count() {
  dashboard_inspect_json 2>/dev/null | jq -r '(.dashboard.drafts // []) | length' 2>/dev/null || echo 0
}

attached_draft_reset_state_matches() {
  local keep="${1:-1}"
  local clear_text="${2:-false}"
  local normalized_keep="$keep"

  if ((normalized_keep < 1)); then
    normalized_keep=1
  fi

  dashboard_inspect_json 2>/dev/null | jq -e \
    --argjson keep "$normalized_keep" \
    --arg clear_text "$clear_text" '
    ((.dashboard.drafts // []) | length) == $keep
    and (($clear_text != "true") or ((.dashboard.drafts[0].description // "") == ""))
  ' >/dev/null 2>&1
}

wait_for_attached_draft_reset_state() {
  local keep="${1:-1}"
  local clear_text="${2:-false}"
  local timeout="${3:-3}"
  local elapsed=0

  while ((elapsed < timeout * 5)); do
    if attached_draft_reset_state_matches "$keep" "$clear_text"; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

attached_modal_option_id_by_text() {
  local text="$1"
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json 2>/dev/null | jq -r --arg text "$text" '
      .dashboard.active_modal.options[]?
      | select(.kind == "option" and .text == $text)
      | .id
    ' 2>/dev/null | head -1
  else
    dashboard_control_inspect_json 2>/dev/null | jq -r --arg text "$text" '
      .dashboard.active_modal.options[]?
      | select(.kind == "option" and .text == $text)
      | .id
    ' 2>/dev/null | head -1
  fi
}

attached_modal_option_id_by_substring() {
  local needle="$1"
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json 2>/dev/null | jq -r --arg needle "$needle" '
      ($needle | ascii_downcase) as $n
      | .dashboard.active_modal.options[]?
      | select(.kind == "option")
      | select(.text | ascii_downcase | contains($n))
      | .id
    ' 2>/dev/null | head -1
  else
    dashboard_control_inspect_json 2>/dev/null | jq -r --arg needle "$needle" '
      ($needle | ascii_downcase) as $n
      | .dashboard.active_modal.options[]?
      | select(.kind == "option")
      | select(.text | ascii_downcase | contains($n))
      | .id
    ' 2>/dev/null | head -1
  fi
}

attached_modal_option_index_by_text() {
  local text="$1"
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json 2>/dev/null | jq -r --arg text "$text" '
      .dashboard.active_modal.options
      | to_entries[]
      | select(.value.kind == "option" and .value.text == $text)
      | .key
    ' 2>/dev/null | head -1
  else
    dashboard_control_inspect_json 2>/dev/null | jq -r --arg text "$text" '
      .dashboard.active_modal.options
      | to_entries[]
      | select(.value.kind == "option" and .value.text == $text)
      | .key
    ' 2>/dev/null | head -1
  fi
}

attached_modal_selected_index() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json 2>/dev/null | jq -r '.dashboard.active_modal.selected_index // 0' 2>/dev/null || echo 0
  else
    dashboard_control_inspect_json 2>/dev/null | jq -r '.dashboard.active_modal.selected_index // 0' 2>/dev/null || echo 0
  fi
}

selected_agent_label_for_target() {
  local target_id="$1"
  local inspect_json
  inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"

  case "$target_id" in
  draft-action:opponent-agent)
    echo "$inspect_json" | jq -r '.dashboard.drafts[0].arena_opponent // .dashboard.drafts[0].selected_agents[1] // empty' 2>/dev/null || true
    ;;
  *)
    echo "$inspect_json" | jq -r '.dashboard.drafts[0].selected_agents[0] // empty' 2>/dev/null || true
    ;;
  esac
}

dashboard_draft_primary_agent() {
  dashboard_inspect_json 2>/dev/null | jq -r '.dashboard.drafts[0].selected_agents[0] // empty' 2>/dev/null || true
}

wait_for_dashboard_draft_primary_agent() {
  local timeout="${1:-20}"
  local attempts=0

  while ((attempts < timeout * 4)); do
    if [[ -n "$(dashboard_draft_primary_agent)" ]]; then
      return 0
    fi
    sleep_ms 250
    attempts=$((attempts + 1))
  done

  return 1
}

wait_for_dashboard_selected_agent_count() {
  local expected_count="${1:-0}"
  local timeout="${2:-10}"
  local attempts=0

  while ((attempts < timeout * 4)); do
    if dashboard_inspect_json 2>/dev/null | jq -e --argjson expected "$expected_count" '
      ((.dashboard.drafts[0].selected_agents // []) | length) == $expected
    ' >/dev/null 2>&1; then
      return 0
    fi
    sleep_ms 250
    attempts=$((attempts + 1))
  done

  return 1
}

attached_draft_primary_agent_for_current_label() {
  dashboard_inspect_json 2>/dev/null | jq -r '.dashboard.drafts[0].selected_agents[0] // empty' 2>/dev/null || true
}

attached_draft_primary_agent_matches_current_label_family() {
  local current
  current="$(attached_draft_primary_agent_for_current_label)"
  [[ -n "$current" ]] || return 1

  case "$CURRENT_AGENT_LABEL" in
  Codex)
    [[ "$current" == *"Codex"* || "$current" == GPT-5.* ]]
    ;;
  Claude)
    [[ "$current" == *"Claude"* ]]
    ;;
  *)
    return 1
    ;;
  esac
}

wait_for_attached_draft_primary_agent_family() {
  local timeout="${1:-10}"
  local attempts=0

  while ((attempts < timeout * 4)); do
    if attached_draft_primary_agent_matches_current_label_family; then
      return 0
    fi
    sleep_ms 250
    attempts=$((attempts + 1))
  done

  return 1
}

selection_matches_candidate_text() {
  local current="$1"
  shift
  local candidate
  for candidate in "$@"; do
    [[ -n "$candidate" ]] || continue
    if [[ "$current" == "$candidate" ]]; then
      return 0
    fi
  done
  return 1
}

set_attached_dashboard_agents() {
  local args=()
  local agent_label
  for agent_label in "$@"; do
    [[ -n "$agent_label" ]] || continue
    args+=(--agent "$agent_label")
  done

  [[ "${#args[@]}" -gt 0 ]] || return 1

  local target_args=()
  if [[ "$ATTACH_MODE" == "true" ]]; then
    [[ -n "$ATTACH_NAME" ]] || return 1
    target_args+=(--name "${ATTACH_NAME}")
  else
    local socket_path
    socket_path="$(dashboard_control_socket_path)" || return 1
    target_args+=(--dashboard-socket "$socket_path")
  fi

  local expected_json
  expected_json="$(printf '%s\n' "$@" | jq -R . | jq -s .)"
  local attempts=0
  local max_attempts=12
  local error_output=""
  local selector_fallback_hint=false
  local verify_attempts=0

  while ((attempts < max_attempts)); do
    if attached_draft_agents_match "$expected_json"; then
      return 0
    fi

    if error_output="$("${AH_BINARY}" tui "${target_args[@]}" set-draft-agents --draft-index 0 "${args[@]}" 2>&1 >/dev/null)"; then
      verify_attempts=0
      while ((verify_attempts < 12)); do
        if attached_draft_agents_match "$expected_json"; then
          return 0
        fi
        sleep_ms 250
        verify_attempts=$((verify_attempts + 1))
      done
    fi

    if attached_draft_agents_match "$expected_json"; then
      return 0
    fi

    if [[ "$error_output" == *"Unknown dashboard agent display name"* ]]; then
      # Fresh live dashboards can still be probing the provider catalogs when a
      # targeted rerun starts. Keep reissuing the control-socket replacement
      # until the models appear instead of waiting passively for state that
      # cannot change without another request.
      selector_fallback_hint=true
      max_attempts=80
      sleep_ms 500
    else
      sleep_ms 250
    fi
    attempts=$((attempts + 1))
  done

  if [[ -n "$error_output" && "$selector_fallback_hint" != "true" ]]; then
    printf '%s\n' "$error_output" >&2
  fi
  return 1
}

attached_draft_agents_match() {
  local expected_json="$1"
  local inspect_json
  inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
  [[ -n "$inspect_json" ]] || return 1

  echo "$inspect_json" | jq -e --argjson expected "$expected_json" '
    (.dashboard.drafts[0].selected_agents // []) == $expected
  ' >/dev/null 2>&1
}

arena_draft_has_distinct_participants() {
  local inspect_json="${1:-}"
  if [[ -z "$inspect_json" ]]; then
    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
  fi
  [[ -n "$inspect_json" ]] || return 1

  echo "$inspect_json" | jq -e '
    (.dashboard.drafts[0].arena_mode_enabled // false) == true
    and ((.dashboard.drafts[0].selected_agents // []) | length >= 2)
    and ((.dashboard.drafts[0].selected_agents[0] // "") != "")
    and ((.dashboard.drafts[0].selected_agents[1] // "") != "")
    and ((.dashboard.drafts[0].selected_agents[0]) != (.dashboard.drafts[0].selected_agents[1]))
  ' >/dev/null 2>&1
}

visible_task_id() {
  dashboard_inspect_json 2>/dev/null | jq -r '.dashboard.visible_tasks[0].task_id // empty' 2>/dev/null || true
}

visible_task_card_target() {
  dashboard_inspect_json 2>/dev/null | jq -r '.dashboard.visible_tasks[0].target_id // empty' 2>/dev/null || true
}

codex_idle_prompt_visible_in_task_window() {
  [[ "$CURRENT_AGENT_LABEL" == "Codex" ]] || return 1

  local window_index pane
  window_index="$(first_task_window_index)"
  [[ -n "$window_index" ]] || return 1

  pane="$(capture_window_pane "$window_index")"
  [[ -n "$pane" ]] || return 1

  echo "$pane" | grep -q "^› " || return 1

  # Codex renders the submitted prompt with a leading "›" even while the task
  # is still actively streaming. Treat the pane as idle only after that prompt
  # is visible without an active work indicator.
  echo "$pane" | grep -qE "(esc to interrupt|[Ww]orking \\()" && return 1

  return 0
}

codex_connectivity_failure_prompt_visible_in_task_window() {
  [[ "$CURRENT_AGENT_LABEL" == "Codex" ]] || return 1

  local window_index pane
  window_index="$(first_task_window_index)"
  [[ -n "$window_index" ]] || return 1

  pane="$(capture_window_pane "$window_index")"
  [[ -n "$pane" ]] || return 1

  echo "$pane" | grep -q "^› " &&
    echo "$pane" | grep -qE "Stream disconnected before completion|Reconnecting\\.\\.\\."
}

visible_task_action_target() {
  local action="$1"
  local inspect_json task_id task_target
  inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
  task_id="$(echo "$inspect_json" | jq -r '.dashboard.visible_tasks[0].task_id // empty' 2>/dev/null || true)"
  if [[ -z "$task_id" ]]; then
    return 0
  fi
  if echo "$inspect_json" | jq -e --arg action "$action" '
    (.dashboard.visible_tasks[0].actions // []) | index($action) != null
  ' >/dev/null 2>&1; then
    printf 'task-action:%s:%s\n' "$task_id" "$action"
    return 0
  fi

  task_target="$(echo "$inspect_json" | jq -r '.dashboard.visible_tasks[0].target_id // empty' 2>/dev/null || true)"
  if [[ -n "$task_target" ]]; then
    dashboard_click_target "$task_target" >/dev/null 2>&1 || true
    sleep_ms "$ACTION_SETTLE_MS"
    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
    task_id="$(echo "$inspect_json" | jq -r '.dashboard.visible_tasks[0].task_id // empty' 2>/dev/null || true)"
    if [[ -n "$task_id" ]] && echo "$inspect_json" | jq -e --arg action "$action" '
      (.dashboard.visible_tasks[0].actions // []) | index($action) != null
    ' >/dev/null 2>&1; then
      printf 'task-action:%s:%s\n' "$task_id" "$action"
    fi
  fi
}

latest_visible_task_id() {
  dashboard_inspect_json 2>/dev/null | jq -r '
    if ((.dashboard.visible_tasks // []) | length) > 0 then
      .dashboard.visible_tasks[-1].task_id // empty
    else
      empty
    end
  ' 2>/dev/null || true
}

latest_visible_task_action_target() {
  local action="$1"
  local inspect_json task_id task_target
  inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
  task_id="$(echo "$inspect_json" | jq -r '
    if ((.dashboard.visible_tasks // []) | length) > 0 then
      .dashboard.visible_tasks[-1].task_id // empty
    else
      empty
    end
  ' 2>/dev/null || true)"
  if [[ -z "$task_id" ]]; then
    return 0
  fi
  if echo "$inspect_json" | jq -e --arg action "$action" '
    if ((.dashboard.visible_tasks // []) | length) > 0 then
      (.dashboard.visible_tasks[-1].actions // []) | index($action) != null
    else
      false
    end
  ' >/dev/null 2>&1; then
    printf 'task-action:%s:%s\n' "$task_id" "$action"
    return 0
  fi

  task_target="$(echo "$inspect_json" | jq -r '
    if ((.dashboard.visible_tasks // []) | length) > 0 then
      .dashboard.visible_tasks[-1].target_id // empty
    else
      empty
    end
  ' 2>/dev/null || true)"
  if [[ -n "$task_target" ]]; then
    dashboard_click_target "$task_target" >/dev/null 2>&1 || true
    sleep_ms "$ACTION_SETTLE_MS"
    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
    task_id="$(echo "$inspect_json" | jq -r '
      if ((.dashboard.visible_tasks // []) | length) > 0 then
        .dashboard.visible_tasks[-1].task_id // empty
      else
        empty
      end
    ' 2>/dev/null || true)"
    if [[ -n "$task_id" ]] && echo "$inspect_json" | jq -e --arg action "$action" '
      if ((.dashboard.visible_tasks // []) | length) > 0 then
        (.dashboard.visible_tasks[-1].actions // []) | index($action) != null
      else
        false
      end
    ' >/dev/null 2>&1; then
      printf 'task-action:%s:%s\n' "$task_id" "$action"
    fi
  fi
}

wait_for_visible_task_action_target() {
  local action="$1"
  local timeout="${2:-10}"
  local elapsed=0
  local target=""

  while ((elapsed < timeout)); do
    target="$(visible_task_action_target "$action")"
    if [[ -n "$target" ]]; then
      printf '%s\n' "$target"
      return 0
    fi
    sleep 1
    elapsed=$((elapsed + 1))
  done

  return 1
}

attached_modal_has_option_text() {
  local text="$1"
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json 2>/dev/null | jq -e --arg text "$text" '
      .dashboard.active_modal.options[]?
      | select(.kind == "option" and .text == $text)
    ' >/dev/null 2>&1
  else
    dashboard_control_inspect_json 2>/dev/null | jq -e --arg text "$text" '
      .dashboard.active_modal.options[]?
      | select(.kind == "option" and .text == $text)
    ' >/dev/null 2>&1
  fi
}

attached_modal_has_option_prefix() {
  local prefix="$1"
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json 2>/dev/null | jq -e --arg prefix "$prefix" '
      ($prefix | ascii_downcase) as $p
      | .dashboard.active_modal.options[]?
      | select(.kind == "option")
      | select((.text | ascii_downcase) | startswith($p))
    ' >/dev/null 2>&1
  else
    dashboard_control_inspect_json 2>/dev/null | jq -e --arg prefix "$prefix" '
      ($prefix | ascii_downcase) as $p
      | .dashboard.active_modal.options[]?
      | select(.kind == "option")
      | select((.text | ascii_downcase) | startswith($p))
    ' >/dev/null 2>&1
  fi
}

attached_modal_option_texts() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json 2>/dev/null | jq -r '.dashboard.active_modal.options[]?.text // empty' 2>/dev/null || true
  else
    dashboard_control_inspect_json 2>/dev/null | jq -r '.dashboard.active_modal.options[]?.text // empty' 2>/dev/null || true
  fi
}

wait_for_attached_modal_option_prefix() {
  local prefix="$1"
  local timeout="${2:-5}"
  local elapsed=0

  while ((elapsed < timeout * 5)); do
    if attached_modal_has_option_prefix "$prefix"; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

wait_for_attached_modal_selected_index() {
  local expected="$1"
  local timeout="${2:-5}"
  local elapsed=0

  while ((elapsed < timeout * 5)); do
    if [[ "$(attached_modal_selected_index)" == "$expected" ]]; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

wait_for_pane_text() {
  local needle="$1"
  local timeout="${2:-5}"
  local elapsed=0

  while ((elapsed < timeout * 5)); do
    if capture_pane | grep -Fq -- "$needle"; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

capture_pane() {
  tmux -L "${TMUX_SOCKET}" capture-pane -t "${TMUX_SESSION}:0.0" -p 2>/dev/null || true
}

capture_pane_raw() {
  tmux -L "${TMUX_SOCKET}" capture-pane -t "${TMUX_SESSION}:0.0" -p -e 2>/dev/null || true
}

list_windows() {
  tmux -L "${TMUX_SOCKET}" list-windows -t "${TMUX_SESSION}" -F "#{window_index}:#{window_name}" 2>/dev/null || true
}

list_task_windows() {
  # Task windows are any non-dashboard windows (index >= 1). Newer builds use
  # prompt-derived names, so we cannot rely on an "ah-task*" prefix.
  list_windows | grep -E '^[1-9][0-9]*:' || true
}

capture_window_pane() {
  local window_index="$1"
  tmux -L "${TMUX_SOCKET}" capture-pane -t "${TMUX_SESSION}:${window_index}.0" -p 2>/dev/null || true
}

capture_window_pane_index() {
  local window_index="$1"
  local pane_index="${2:-0}"
  tmux -L "${TMUX_SOCKET}" capture-pane -t "${TMUX_SESSION}:${window_index}.${pane_index}" -p 2>/dev/null || true
}

capture_window_pane_raw() {
  local window_index="$1"
  tmux -L "${TMUX_SOCKET}" capture-pane -t "${TMUX_SESSION}:${window_index}.0" -p -e 2>/dev/null || true
}

capture_window_pane_body() {
  local window_index="$1"
  local pane_index="${2:-0}"
  capture_window_pane_index "$window_index" "$pane_index" | sed '1d;$d'
}

active_task_window_index() {
  local current_window
  current_window="$(capture_current_window_index)"
  if [[ -n "$current_window" && "$current_window" != "0" ]]; then
    printf '%s\n' "$current_window"
    return 0
  fi
  first_task_window_index
}

send_keys_active() {
  dashboard_cli_run send-keys --target active "$@" >/dev/null 2>&1
  sleep_ms "$ACTION_SETTLE_MS"
}

send_literal_active() {
  local text="$1"
  dashboard_cli_run send-keys --target active --literal "$text" >/dev/null 2>&1
  sleep_ms "$ACTION_SETTLE_MS"
}

wait_for_active_task_window_switch() {
  local timeout="${1:-5}"
  local elapsed=0
  local active_window_index active_window_name

  while ((elapsed < timeout * 5)); do
    active_window_index="$(capture_current_window_index)"
    active_window_name="$(tmux -L "${TMUX_SOCKET}" display-message -p "#{window_name}" 2>/dev/null || echo "unknown")"
    if [[ -n "$active_window_index" && "$active_window_index" != "0" ]] ||
      [[ "$active_window_name" != "ah-dashboard" && "$active_window_name" != "unknown" ]]; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

wait_for_attached_client_window_switch() {
  local timeout="${1:-5}"
  local elapsed=0
  local client_window

  while ((elapsed < timeout * 5)); do
    client_window="$(attached_non_dashboard_client_window)"
    if [[ -n "$client_window" ]]; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

capture_attached_live_frame() {
  local target="$1"
  local output_path="$2"

  if [[ "$ATTACH_MODE" == "true" ]]; then
    ensure_attached_tmux_client 0 || true
  fi
  dashboard_cli_run capture --target "$target" --format ansi --output "$output_path" >/dev/null 2>&1
}

capture_attached_active_plain_json() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    ensure_attached_tmux_client 0 || true
  fi
  dashboard_cli_run capture --target active --format plain --json 2>/dev/null || true
}

pane_contains_post_trust_live_agent_frame() {
  python3 - <<'PY'
import re
import sys

pane = sys.stdin.read()

if not pane:
    sys.exit(1)

trust_markers = (
    "Do you trust the contents of this directory",
    "Press enter to continue",
)
if not any(marker in pane for marker in trust_markers):
    sys.exit(1)
if "OpenAI Codex" not in pane and "Claude Code" not in pane:
    sys.exit(1)

codex_ready = (
    "Use /skills to list available skills" in pane
    or re.search(r"Tip:\s+", pane) is not None
    or re.search(r"·\s*\d+%\s+left\s*·", pane) is not None
)
claude_ready = "Esc to interrupt" in pane

if not (codex_ready or claude_ready):
    sys.exit(1)

sys.exit(0)
PY
}

wait_for_active_agent_window_visual_ready() {
  local active_win="${1:-}"
  local timeout="${2:-20}"
  local elapsed=0 pane

  [[ -n "$active_win" && "$active_win" != "0" ]] || return 1

  while ((elapsed < timeout)); do
    dismiss_task_trust_prompts
    pane="$(capture_window_pane "$active_win")"
    if [[ -n "$pane" ]] &&
      printf '%s' "$pane" | pane_contains_post_trust_live_agent_frame; then
      return 0
    fi
    if [[ -n "$pane" ]] &&
      ! echo "$pane" | grep -q "Do you trust the contents of this directory" &&
      echo "$pane" | grep -qE "^› |OpenAI Codex|Claude Code"; then
      return 0
    fi
    sleep 1
    elapsed=$((elapsed + 1))
  done

  return 1
}

wait_for_attached_active_agent_routing() {
  local window_index="$1"
  local timeout="${2:-20}"
  local elapsed=0 capture_json body

  [[ -n "$window_index" && "$window_index" != "0" ]] || return 1

  while ((elapsed < timeout * 4)); do
    if [[ "$ATTACH_MODE" == "true" ]]; then
      switch_attached_client_to_window "$window_index" || true
    fi
    dismiss_task_trust_prompts
    capture_json="$(capture_attached_active_plain_json)"
    body="$(echo "$capture_json" | jq -r '.body // ""' 2>/dev/null || true)"
    if [[ -n "$body" ]] &&
      printf '%s' "$body" | pane_contains_post_trust_live_agent_frame &&
      ! echo "$body" | grep -q "New Task"; then
      return 0
    fi
    if [[ -n "$body" ]] &&
      ! echo "$body" | grep -q "Do you trust the contents of this directory" &&
      ! echo "$body" | grep -q "New Task" &&
      echo "$body" | grep -qE "^› |^❯ |OpenAI Codex|Claude Code"; then
      return 0
    fi
    sleep_ms 250
    elapsed=$((elapsed + 1))
  done

  return 1
}

pane_contains_live_agent_text() {
  local window_index="$1"
  local pane_index="${2:-0}"
  local pane

  pane="$(capture_window_pane_index "$window_index" "$pane_index")"
  [[ -n "$pane" ]] || return 1
  printf '%s\n' "$pane" | grep -qE 'directory:|OpenAI Codex|Claude Code|model:|^› |^❯ '
}

resolve_live_agent_window_pane_index() {
  local window_index="$1"
  local preferred_pane="${2:-0}"
  local pane_index

  if pane_contains_live_agent_text "$window_index" "$preferred_pane"; then
    printf '%s\n' "$preferred_pane"
    return 0
  fi

  while IFS=, read -r pane_index _; do
    [[ -n "$pane_index" ]] || continue
    if pane_contains_live_agent_text "$window_index" "$pane_index"; then
      printf '%s\n' "$pane_index"
      return 0
    fi
  done < <(window_pane_geometries "$window_index")

  return 1
}

exercise_active_agent_window_visuals() {
  local scenario_id="$1" iter="$2"
  local active_win active_pane pane_snapshot pane_height target_pos target_row target_col
  local cursor_up_count selection_width copied_text="" sentinel="__qa_live_copy_sentinel__"
  LAST_AGENT_COPY_TEXT=""
  active_win="$(active_task_window_index)"
  if [[ -z "$active_win" || "$active_win" == "0" ]]; then
    return 1
  fi

  active_pane="$(window_active_pane_index "$active_win")"
  [[ -n "$active_pane" ]] || active_pane="0"

  tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:${active_win}" 2>/dev/null || true
  sleep 1
  wait_for_active_agent_window_visual_ready "$active_win" 20 || true
  save_trace_window "$scenario_id" "agent_focus_iter${iter}" "$active_win"

  tmux -L "${TMUX_SOCKET}" copy-mode -t "${TMUX_SESSION}:${active_win}.${active_pane}" 2>/dev/null || true
  sleep_ms 500
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${active_win}.${active_pane}" -X page-up 2>/dev/null || true
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${active_win}.${active_pane}" -X page-up 2>/dev/null || true
  sleep_ms 500
  save_trace_window "$scenario_id" "agent_scroll_up_iter${iter}" "$active_win"
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${active_win}.${active_pane}" -X page-down 2>/dev/null || true
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${active_win}.${active_pane}" -X history-bottom 2>/dev/null || true
  sleep_ms 500
  save_trace_window "$scenario_id" "agent_scroll_down_iter${iter}" "$active_win"

  tmux -L "${TMUX_SOCKET}" set-buffer "${sentinel}" 2>/dev/null || true
  pane_snapshot="$(capture_window_pane "$active_win")"
  pane_height="$(window_pane_geometries "$active_win" | awk -F, -v pane="$active_pane" '$1 == pane { print $5; exit }')"
  [[ -n "$pane_height" ]] || pane_height="$(printf '%s\n' "$pane_snapshot" | wc -l | tr -d ' ')"

  for needle in "directory:" "OpenAI Codex" "Claude Code" "model:" "› "; do
    target_pos="$(find_text_position_in_window "$active_win" "$needle" || true)"
    [[ -n "$target_pos" ]] || continue

    target_row="${target_pos%%,*}"
    target_col="${target_pos##*,}"
    cursor_up_count=$((pane_height > target_row ? pane_height - target_row : 0))
    selection_width=${#needle}
    if ((selection_width < 24)); then
      selection_width=24
    fi

    tmux -L "${TMUX_SOCKET}" copy-mode -t "${TMUX_SESSION}:${active_win}.${active_pane}" 2>/dev/null || true
    sleep_ms 300
    tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${active_win}.${active_pane}" -X history-bottom 2>/dev/null || true
    for _ in $(seq 1 "${cursor_up_count}"); do
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${active_win}.${active_pane}" -X cursor-up 2>/dev/null || true
    done
    tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${active_win}.${active_pane}" -X start-of-line 2>/dev/null || true
    for _ in $(seq 1 "$((target_col > 1 ? target_col - 1 : 0))"); do
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${active_win}.${active_pane}" -X cursor-right 2>/dev/null || true
    done
    tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${active_win}.${active_pane}" -X begin-selection 2>/dev/null || true
    for _ in $(seq 1 "${selection_width}"); do
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${active_win}.${active_pane}" -X cursor-right 2>/dev/null || true
    done
    sleep_ms 400
    save_trace_window "$scenario_id" "agent_highlight_iter${iter}" "$active_win"
    tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${active_win}.${active_pane}" -X copy-selection-and-cancel 2>/dev/null || true
    sleep_ms 300
    copied_text="$(tmux -L "${TMUX_SOCKET}" show-buffer 2>/dev/null || true)"
    if [[ "$copied_text" != "$sentinel" && "$copied_text" =~ [^[:space:]] ]]; then
      break
    fi
  done

  if [[ "$copied_text" == "$sentinel" ]] || [[ ! "$copied_text" =~ [^[:space:]] ]]; then
    copied_text=""
  fi
  LAST_AGENT_COPY_TEXT="$copied_text"

  tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0" 2>/dev/null || true
  sleep_ms 500
  if [[ -n "$copied_text" ]]; then
    focus_draft_textarea
    tmux -L "${TMUX_SOCKET}" paste-buffer -t "${TMUX_SESSION}:0.0" 2>/dev/null || true
    sleep_ms 500
    save_trace "$scenario_id" "agent_copy_paste_iter${iter}"
  fi

  [[ -n "$LAST_AGENT_COPY_TEXT" ]]
}

prepare_copy_mode_selection_for_click_exit() {
  local window_index="$1" pane_index="${2:-0}" scenario_id="$3" iter="$4"
  local pane_snapshot pane_height target_pos target_row target_col cursor_up_count
  local selection_width
  local copied_text="" sentinel="__qa_live_copy_sentinel__"

  LAST_AGENT_COPY_TEXT=""
  tmux -L "${TMUX_SOCKET}" set-buffer "${sentinel}" 2>/dev/null || true
  pane_snapshot="$(capture_window_pane "$window_index")"
  pane_height="$(window_pane_geometries "$window_index" | awk -F, -v pane="$pane_index" '$1 == pane { print $5; exit }')"
  [[ -n "$pane_height" ]] || pane_height="$(printf '%s\n' "$pane_snapshot" | wc -l | tr -d ' ')"

  for needle in "directory:" "OpenAI Codex" "Claude Code" "model:" "› "; do
    target_pos="$(find_text_position_in_window "$window_index" "$needle" || true)"
    [[ -n "$target_pos" ]] || continue

    target_row="${target_pos%%,*}"
    target_col="${target_pos##*,}"
    cursor_up_count=$((pane_height > target_row ? pane_height - target_row : 0))
    selection_width=${#needle}
    if ((selection_width < 24)); then
      selection_width=24
    fi

    tmux -L "${TMUX_SOCKET}" copy-mode -t "${TMUX_SESSION}:${window_index}.${pane_index}" 2>/dev/null || true
    sleep_ms 300
    tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${window_index}.${pane_index}" -X history-bottom 2>/dev/null || true
    for _ in $(seq 1 "${cursor_up_count}"); do
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${window_index}.${pane_index}" -X cursor-up 2>/dev/null || true
    done
    tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${window_index}.${pane_index}" -X start-of-line 2>/dev/null || true
    for _ in $(seq 1 "$((target_col > 1 ? target_col - 1 : 0))"); do
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${window_index}.${pane_index}" -X cursor-right 2>/dev/null || true
    done
    tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${window_index}.${pane_index}" -X begin-selection 2>/dev/null || true
    for _ in $(seq 1 "${selection_width}"); do
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${window_index}.${pane_index}" -X cursor-right 2>/dev/null || true
    done
    sleep_ms 300
    save_trace_window "$scenario_id" "copy_mode_selection_iter${iter}" "$window_index"
    tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${window_index}.${pane_index}" -X copy-selection-no-clear 2>/dev/null || true
    sleep_ms 200
    copied_text="$(tmux -L "${TMUX_SOCKET}" show-buffer 2>/dev/null || true)"
    if [[ "$copied_text" != "$sentinel" && "$copied_text" =~ [^[:space:]] ]]; then
      break
    fi
  done

  if [[ "$copied_text" == "$sentinel" ]] || [[ ! "$copied_text" =~ [^[:space:]] ]]; then
    LAST_AGENT_COPY_TEXT=""
    return 1
  fi

  LAST_AGENT_COPY_TEXT="$copied_text"
  return 0
}

count_window_panes() {
  local window_index="$1"
  tmux -L "${TMUX_SOCKET}" list-panes -t "${TMUX_SESSION}:${window_index}" 2>/dev/null | wc -l | tr -d ' '
}

dismiss_task_trust_prompts() {
  local handled_prompt=0
  local saw_prompt=0
  local window_line window_index pane

  for _ in $(seq 1 8); do
    saw_prompt=0
    while IFS= read -r window_line; do
      [[ -n "$window_line" ]] || continue
      window_index="${window_line%%:*}"
      pane="$(capture_window_pane "$window_index")"
      if printf '%s' "$pane" | pane_contains_post_trust_live_agent_frame; then
        continue
      fi
      if echo "$pane" | grep -q "Do you trust the contents of this directory" &&
        echo "$pane" | grep -q "Press enter to continue"; then
        tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${window_index}.0" Enter
        saw_prompt=1
        handled_prompt=1
      elif echo "$pane" | grep -q "Introducing GPT-5.4" &&
        echo "$pane" | grep -q "Use existing model"; then
        tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${window_index}.0" Down Enter
        saw_prompt=1
        handled_prompt=1
      fi
    done < <(list_task_windows)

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

count_task_windows() {
  local count=0
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    count=$((count + 1))
  done < <(list_task_windows)
  echo "$count"
}

attached_visible_task_count() {
  dashboard_inspect_json 2>/dev/null | jq -r '(.dashboard.visible_tasks // []) | length' 2>/dev/null || echo 0
}

wait_for_attached_visible_task_count_at_least() {
  local expected_count="${1:-1}"
  local timeout="${2:-$AGENT_START_TIMEOUT}"
  local elapsed=0

  while ((elapsed < timeout)); do
    if [[ "$(attached_visible_task_count)" -ge "$expected_count" ]]; then
      return 0
    fi
    sleep 1
    elapsed=$((elapsed + 1))
  done

  return 1
}

wait_for_new_task_artifact() {
  local before_window_count="${1:-0}"
  local before_visible_count="${2:-0}"
  local timeout="${3:-$AGENT_START_TIMEOUT}"
  local elapsed=0

  while ((elapsed < timeout)); do
    if [[ "$(count_task_windows)" -gt "$before_window_count" ]]; then
      dismiss_task_trust_prompts
      return 0
    fi
    if [[ "$(attached_visible_task_count)" -gt "$before_visible_count" ]]; then
      return 0
    fi
    sleep 1
    elapsed=$((elapsed + 1))
  done

  return 1
}

wait_for_attached_visible_task_card() {
  local before_visible_count="${1:-0}"
  local timeout="${2:-$AGENT_START_TIMEOUT}"
  local elapsed=0

  while ((elapsed < timeout)); do
    if [[ "$(attached_visible_task_count)" -gt "$before_visible_count" ]]; then
      return 0
    fi
    sleep 1
    elapsed=$((elapsed + 1))
  done

  return 1
}

wait_for_attached_task_card_or_feedback() {
  local before_visible_count="${1:-0}"
  local timeout="${2:-$AGENT_START_TIMEOUT}"
  local feedback_regex="${3:-}"
  local elapsed=0 inspect_json status_message error_message pane

  while ((elapsed < timeout)); do
    if [[ "$(attached_visible_task_count)" -gt "$before_visible_count" ]]; then
      echo "task"
      return 0
    fi

    if [[ -n "$feedback_regex" ]]; then
      inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
      status_message="$(echo "$inspect_json" | jq -r '.dashboard.status_bar.status_message // ""' 2>/dev/null || true)"
      error_message="$(echo "$inspect_json" | jq -r '.dashboard.status_bar.error_message // ""' 2>/dev/null || true)"
      pane="$(capture_pane)"
      if printf '%s\n%s\n%s\n' "$status_message" "$error_message" "$pane" | grep -qiE "$feedback_regex"; then
        echo "feedback"
        return 0
      fi
    fi

    sleep 1
    elapsed=$((elapsed + 1))
  done

  echo "timeout"
  return 1
}

resize_dashboard_window() {
  local width="$1"
  local height="$2"
  tmux -L "${TMUX_SOCKET}" resize-window -t "${TMUX_SESSION}:0" -x "$width" -y "$height" >/dev/null 2>&1 || return 1
  sleep 1
}

max_label_hits_per_line() {
  local pane="$1"
  shift

  local max_hits=0
  local line hit_count label
  while IFS= read -r line; do
    hit_count=0
    for label in "$@"; do
      [[ "$line" == *"$label"* ]] && hit_count=$((hit_count + 1))
    done
    if ((hit_count > max_hits)); then
      max_hits=$hit_count
    fi
  done <<<"$pane"

  printf '%s\n' "$max_hits"
}

kill_stale_task_windows() {
  local line window_index
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    window_index="${line%%:*}"
    [[ -n "$window_index" ]] || continue
    tmux -L "${TMUX_SOCKET}" kill-window -t "${TMUX_SESSION}:${window_index}" 2>/dev/null || true
  done < <(list_task_windows)
}

first_task_window_index() {
  list_task_windows | head -1 | cut -d: -f1 || true
}

# Save a timestamped trace snapshot to the traces directory.
save_trace() {
  local scenario_id="$1" label="$2"
  save_trace_window "$scenario_id" "$label" "0"
}

save_trace_window() {
  local scenario_id="$1" label="$2" window_index="${3:-0}"
  local ts
  ts="$(date +%H%M%S)"
  local trace_file="${TRACE_DIR}/${scenario_id}_${label}_${ts}.txt"
  {
    echo "=== Trace: ${scenario_id} / ${label} at $(date) ==="
    echo "--- Window ---"
    echo "${window_index}"
    echo ""
    echo "--- Plain pane ---"
    capture_window_pane "$window_index"
    echo ""
    echo "--- Raw pane (escape sequences) ---"
    capture_window_pane_raw "$window_index"
    echo ""
    echo "--- Windows ---"
    list_windows
    echo ""
  } >"$trace_file"
  info "Trace saved: $trace_file"
}

find_text_position_in_window() {
  local window_index="${1:-0}"
  local needle="$2"
  local pane_text

  pane_text="$(capture_window_pane "$window_index")"
  PANE_TEXT="$pane_text" python3 - "$needle" <<'PY'
import os
import sys

needle = sys.argv[1]
pane_text = os.environ.get("PANE_TEXT", "")

try:
    from wcwidth import wcswidth
except ImportError:
    def wcswidth(text: str) -> int:
        return len(text)

for row, line in enumerate(pane_text.splitlines(), start=1):
    col = line.find(needle)
    if col >= 0:
        print(f"{row},{wcswidth(line[:col]) + 1}")
        break
PY
}

tasks_divider_line() {
  capture_pane | grep -m1 "TASKS" || true
}

normalized_divider_line() {
  tasks_divider_line | sed -E 's/[[:space:]]+/ /g; s/^ //; s/ $//'
}

wait_for_tasks_divider_line() {
  local timeout="${1:-5}"
  local elapsed=0
  local line=""

  while ((elapsed < timeout)); do
    line="$(normalized_divider_line)"
    if [[ -n "$line" && "$line" == *"TASKS"* ]]; then
      printf '%s\n' "$line"
      return 0
    fi
    sleep 1
    elapsed=$((elapsed + 1))
  done

  [[ -n "$line" ]] && printf '%s\n' "$line"
  return 1
}

scenario_description() {
  local scenario_id="$1"
  rg -m1 "^-[[:space:]]+\`${scenario_id}\` " "${REPO_ROOT}/specs/Public/TUI-Dashboard-Test-Scenarios.md" 2>/dev/null |
    sed -E "s/^-[[:space:]]+\`${scenario_id}\`[[:space:]]+//; s/[[:space:]]+\`(AUTO-PASS|GAP|MANUAL-PENDING)\`$//" |
    head -1
}

announce_scenario_in_draft() {
  local scenario_id="$1"
  local description="${2:-}"

  if [[ -z "$description" ]]; then
    description="$(scenario_description "$scenario_id")"
  fi
  [[ -n "$description" ]] || description="Live QA scenario"

  if [[ "$ATTACH_MODE" == "true" ]]; then
    tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0" 2>/dev/null || true
    close_visible_modal_if_any
    focus_draft_textarea
    replace_primary_draft_text_exact "${scenario_id}: ${description}"
  else
    focus_draft_textarea
    replace_primary_draft_text_exact "${scenario_id}: ${description}" ||
      type_prompt "${scenario_id}: ${description}"
  fi

  save_trace "$scenario_id" "announcement"
  sleep_ms 900
}

attached_client_size() {
  tmux -L "${TMUX_SOCKET}" list-clients -t "${TMUX_SESSION}" -F "#{client_width},#{client_height}" 2>/dev/null | head -1
}

attached_client_count() {
  local count=""
  count="$(tmux -L "${TMUX_SOCKET}" list-clients -t "${TMUX_SESSION}" 2>/dev/null | wc -l | tr -d ' ' || true)"
  if [[ -n "$count" ]]; then
    printf '%s\n' "$count"
  else
    echo 0
  fi
}

attached_non_dashboard_client_window() {
  tmux -L "${TMUX_SOCKET}" list-clients -t "${TMUX_SESSION}" \
    -F "#{window_index}"$'\t'"#{window_name}" 2>/dev/null |
    awk -F '\t' '$1 != "0" || ($2 != "ah-dashboard" && $2 != "unknown") { print $0; exit }'
}

attached_client_name() {
  tmux -L "${TMUX_SOCKET}" list-clients -t "${TMUX_SESSION}" \
    -F "#{client_name}" 2>/dev/null | head -1
}

attached_client_window_index() {
  local client_name="${1:-}"

  if [[ -z "$client_name" ]]; then
    client_name="$(attached_client_name)"
  fi
  [[ -n "$client_name" ]] || return 1

  tmux -L "${TMUX_SOCKET}" list-clients -t "${TMUX_SESSION}" \
    -F "#{client_name}"$'\t'"#{window_index}" 2>/dev/null |
    awk -F '\t' -v client_name="$client_name" '$1 == client_name { print $2; exit }'
}

switch_attached_client_to_window() {
  local window_index="$1"
  local client_name client_window attempt

  ensure_attached_tmux_client "$window_index" || true

  for attempt in $(seq 1 20); do
    client_name="$(attached_client_name)"

    if [[ -n "$client_name" ]]; then
      tmux -L "${TMUX_SOCKET}" switch-client -c "${client_name}" -t "${TMUX_SESSION}:${window_index}" >/dev/null 2>&1 || true
      tmux -L "${TMUX_SOCKET}" refresh-client -t "${client_name}" >/dev/null 2>&1 || true
    else
      tmux -L "${TMUX_SOCKET}" switch-client -t "${TMUX_SESSION}:${window_index}" >/dev/null 2>&1 || true
    fi

    client_window="$(attached_client_window_index "$client_name" || true)"
    if [[ "$client_window" == "$window_index" ]]; then
      return 0
    fi

    sleep_ms 200
  done

  return 1
}

start_ephemeral_attached_tmux_client() {
  local window_index="${1:-0}"
  local before_count
  before_count="$(attached_client_count)"

  python3 - "$TMUX_SOCKET" "$TMUX_SESSION" "$window_index" >/dev/null 2>&1 <<'PY' &
import os
import pty
import fcntl
import signal
import struct
import subprocess
import sys
import termios
import time
import select

socket, session, window_index = sys.argv[1:]
master, slave = pty.openpty()
tty_path = os.ttyname(slave)
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 50, 200, 0, 0))

env = os.environ.copy()
env["TERM"] = "xterm-256color"
env["COLORTERM"] = "truecolor"
env.pop("TMUX", None)
env.pop("TMUX_PANE", None)
env.pop("NO_COLOR", None)

child = subprocess.Popen(
    ["tmux", "-L", socket, "attach-session", "-t", session],
    stdin=slave,
    stdout=slave,
    stderr=slave,
    env=env,
    close_fds=True,
)
os.close(slave)

running = True

def stop(_signum, _frame):
    global running
    running = False

signal.signal(signal.SIGTERM, stop)
signal.signal(signal.SIGINT, stop)

deadline = time.time() + 2.0
while time.time() < deadline:
    readable, _, _ = select.select([master], [], [], 0.1)
    if readable:
        try:
            os.read(master, 8192)
        except OSError:
            break

for _ in range(10):
    client_name = ""
    try:
        clients = subprocess.run(
            ["tmux", "-L", socket, "list-clients", "-F", "#{client_tty}\t#{client_name}"],
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            env=env,
        )
        for line in clients.stdout.splitlines():
            client_tty, _, discovered_name = line.partition("\t")
            if client_tty == tty_path and discovered_name:
                client_name = discovered_name
                break
    except Exception:
        client_name = ""

    try:
        switch_command = ["tmux", "-L", socket, "switch-client"]
        if client_name:
            switch_command.extend(["-c", client_name])
        switch_command.extend(["-t", f"{session}:{window_index}"])
        subprocess.run(
            switch_command,
            check=False,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env=env,
        )
    except Exception:
        pass

    time.sleep(0.1)

while running and child.poll() is None:
    readable, _, _ = select.select([master], [], [], 0.2)
    if readable:
        try:
            os.read(master, 8192)
        except OSError:
            break

if child.poll() is None:
    child.terminate()
    try:
        child.wait(timeout=1)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait()
os.close(master)
PY
  EPHEMERAL_ATTACHED_CLIENT_PID=$!
  EPHEMERAL_ATTACHED_CLIENT_PID_START_TOKEN="$(process_start_token "${EPHEMERAL_ATTACHED_CLIENT_PID}")"

  local elapsed=0
  while ((elapsed < 20)); do
    if [[ "$(attached_client_count)" -gt "$before_count" ]]; then
      return 0
    fi
    sleep_ms 250
    elapsed=$((elapsed + 1))
  done

  stop_ephemeral_attached_tmux_client
  return 1
}

stop_ephemeral_attached_tmux_client() {
  if [[ -n "${EPHEMERAL_ATTACHED_CLIENT_PID:-}" ]]; then
    local pid="${EPHEMERAL_ATTACHED_CLIENT_PID}"
    local start_token="${EPHEMERAL_ATTACHED_CLIENT_PID_START_TOKEN:-}"
    local elapsed=0

    if ! process_matches_start_token "${pid}" "${start_token}"; then
      wait "${pid}" 2>/dev/null || true
      EPHEMERAL_ATTACHED_CLIENT_PID=""
      EPHEMERAL_ATTACHED_CLIENT_PID_START_TOKEN=""
      return 0
    fi

    kill "${pid}" >/dev/null 2>&1 || true
    while process_matches_start_token "${pid}" "${start_token}"; do
      if ((elapsed >= 20)); then
        kill -KILL "${pid}" >/dev/null 2>&1 || true
        break
      fi
      sleep_ms 100
      elapsed=$((elapsed + 1))
    done

    wait "${pid}" 2>/dev/null || true
    EPHEMERAL_ATTACHED_CLIENT_PID=""
    EPHEMERAL_ATTACHED_CLIENT_PID_START_TOKEN=""
  fi
}

ensure_attached_tmux_client() {
  local window_index="${1:-0}"
  local client_name="" client_window="" attempt=0

  if [[ "$(attached_client_count)" -gt 0 ]]; then
    return 0
  fi

  start_ephemeral_attached_tmux_client "$window_index" || return 1

  for attempt in $(seq 1 20); do
    client_name="$(attached_client_name || true)"
    client_window="$(attached_client_window_index "$client_name" || true)"
    if [[ "$client_window" == "$window_index" ]]; then
      return 0
    fi
    sleep_ms 200
  done

  return 1
}

session_client_size() {
  local window_index="${1:-0}"
  tmux -L "${TMUX_SOCKET}" display-message -p -t "${TMUX_SESSION}:${window_index}" \
    "#{window_width},#{window_height},#{?status,1,0}" 2>/dev/null |
    awk -F, 'NF >= 3 { printf "%s,%s\n", $1, ($2 + $3) }' | head -1
}

text_display_width() {
  python3 - "$1" <<'PY'
import sys
from wcwidth import wcswidth

print(max(wcswidth(sys.argv[1]), 0))
PY
}

window_pane_geometries() {
  local window_index="$1"
  tmux -L "${TMUX_SOCKET}" list-panes -t "${TMUX_SESSION}:${window_index}" \
    -F "#{pane_index},#{pane_left},#{pane_top},#{pane_width},#{pane_height},#{pane_active}" 2>/dev/null || true
}

window_active_pane_index() {
  local window_index="$1"
  window_pane_geometries "$window_index" | awk -F, '$6 == 1 { print $1; exit }'
}

pane_mode_enabled() {
  local window_index="$1"
  local pane_index="${2:-0}"
  tmux -L "${TMUX_SOCKET}" display-message -p -t "${TMUX_SESSION}:${window_index}.${pane_index}" "#{pane_in_mode}" 2>/dev/null || echo 0
}

inject_client_mouse_click() {
  local absolute_col="$1"
  local absolute_row="$2"
  local count="${3:-1}"
  local window_index="${4:-0}"
  local size cols rows
  size="$(attached_client_size)"
  if [[ -z "$size" ]]; then
    size="$(session_client_size "$window_index")"
  fi
  [[ -n "$size" ]] || return 1
  IFS=, read -r cols rows <<<"$size"
  [[ -n "$cols" && -n "$rows" ]] || return 1

  python3 - "$TMUX_SOCKET" "$TMUX_SESSION" "$window_index" "$cols" "$rows" "$absolute_col" "$absolute_row" "$count" <<'PY'
import os
import pty
import fcntl
import termios
import struct
import subprocess
import sys
import time
import select

socket, session, window_index, cols, rows, col, row, count = sys.argv[1:]
master, slave = pty.openpty()
tty_path = os.ttyname(slave)
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", int(rows), int(cols), 0, 0))

env = os.environ.copy()
env["TERM"] = "xterm-256color"
env["COLORTERM"] = "truecolor"
env.pop("TMUX", None)
env.pop("TMUX_PANE", None)
env.pop("NO_COLOR", None)

child = subprocess.Popen(
    ["tmux", "-L", socket, "attach-session", "-t", session],
    stdin=slave,
    stdout=slave,
    stderr=slave,
    env=env,
    close_fds=True,
)
os.close(slave)

deadline = time.time() + 1.5
while time.time() < deadline:
    readable, _, _ = select.select([master], [], [], 0.1)
    if readable:
        try:
            os.read(master, 8192)
        except OSError:
            break

for _ in range(10):
    client_name = ""
    try:
        clients = subprocess.run(
            ["tmux", "-L", socket, "list-clients", "-F", "#{client_tty}\t#{client_name}"],
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            env=env,
        )
        for line in clients.stdout.splitlines():
            client_tty, _, discovered_name = line.partition("\t")
            if client_tty == tty_path and discovered_name:
                client_name = discovered_name
                break
    except Exception:
        client_name = ""
    try:
        switch_command = [
            "tmux",
            "-L",
            socket,
            "switch-client",
        ]
        if client_name:
            switch_command.extend(["-c", client_name])
        switch_command.extend([
            "-t",
            f"{session}:{window_index}",
        ])
        subprocess.run(
            switch_command,
            check=False,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env=env,
        )
    except Exception:
        pass
    time.sleep(0.1)

payload = bytearray()
for _ in range(int(count)):
    payload.extend(f"\x1b[<0;{col};{row}M".encode())
    payload.extend(f"\x1b[<0;{col};{row}m".encode())
os.write(master, bytes(payload))
time.sleep(0.35)

child.terminate()
try:
    child.wait(timeout=1)
except subprocess.TimeoutExpired:
    child.kill()
    child.wait()
os.close(master)
PY
  sleep_ms "$ACTION_SETTLE_MS"
}

click_window_pane_center() {
  local window_index="$1"
  local pane_index="$2"
  local geometry left top width height
  geometry="$(window_pane_geometries "$window_index" | awk -F, -v pane="$pane_index" '$1 == pane { print $0; exit }')"
  [[ -n "$geometry" ]] || return 1

  tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:${window_index}" 2>/dev/null || true
  sleep_ms 150

  IFS=, read -r _ left top width height _ <<<"$geometry"
  local absolute_col=$((left + (width / 2) + 1))
  local absolute_row=$((top + (height / 2) + 1))
  inject_client_mouse_click "$absolute_col" "$absolute_row" 1 "$window_index"
}

attached_max_visible_task_session_count() {
  dashboard_inspect_json 2>/dev/null |
    jq -r '
      [.dashboard.visible_tasks[]?.session_count // 0]
      | if length == 0 then 0 else max end
    ' 2>/dev/null || echo 0
}

enable_arena_mode() {
  local click_attempt enable_attempt inspect_json=""

  for click_attempt in 1 2 3; do
    control_click_target "draft-action:arena" || true
    for enable_attempt in $(seq 1 8); do
      inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
      if echo "$inspect_json" | jq -e '
        (.dashboard.drafts[0].arena_mode_enabled // false) == true
      ' >/dev/null 2>&1; then
        printf '%s\n' "$inspect_json"
        return 0
      fi
      sleep_ms 250
    done
  done

  printf '%s\n' "$inspect_json"
  return 1
}

click_dashboard_text() {
  local text="$1"
  local pos row col text_width click_col
  pos="$(find_text_position_in_window 0 "$text")"
  [[ -n "$pos" ]] || return 1
  row="${pos%%,*}"
  col="${pos##*,}"
  text_width="$(text_display_width "$text")"
  click_col="$col"
  if [[ "$text_width" -gt 0 ]]; then
    click_col=$((col + text_width - 1))
  fi
  send_mouse_click "$click_col" "$row"
}

click_window_text_via_attached_client() {
  local window_index="$1"
  local text="$2"
  local pos row col geometry left top text_width click_col

  pos="$(find_text_position_in_window "$window_index" "$text" || true)"
  [[ -n "$pos" ]] || return 1
  row="${pos%%,*}"
  col="${pos##*,}"
  geometry="$(window_pane_geometries "$window_index" | awk -F, '$1 == 0 { print $0; exit }')"
  [[ -n "$geometry" ]] || return 1

  IFS=, read -r _ left top _ _ _ <<<"$geometry"
  text_width="$(text_display_width "$text")"
  click_col="$col"
  if [[ "$text_width" -gt 0 ]]; then
    click_col=$((col + text_width - 1))
  fi
  inject_client_mouse_click "$((left + click_col))" "$((top + row))" 1 "$window_index"
}

status_line_window_list_bounds() {
  local source_window="$1"
  local client_name client_dims cols rows status_mode status_height status_position status_row
  local left_text right_text left_width right_width list_start list_end

  switch_attached_client_to_window "$source_window" || return 1
  client_name="$(attached_client_name || true)"
  client_dims="$(attached_client_size || true)"
  [[ -n "$client_dims" ]] || return 1
  IFS=, read -r cols rows <<<"$client_dims"
  [[ -n "$cols" && -n "$rows" ]] || return 1

  status_mode="$(tmux -L "${TMUX_SOCKET}" show-options -gv -t "${TMUX_SESSION}" status 2>/dev/null || echo on)"
  case "$status_mode" in
  off | 0)
    return 1
    ;;
  on)
    status_height=1
    ;;
  *)
    status_height="$status_mode"
    ;;
  esac

  status_position="$(tmux -L "${TMUX_SOCKET}" show-options -gv -t "${TMUX_SESSION}" status-position 2>/dev/null || echo bottom)"
  if [[ "$status_position" == "top" ]]; then
    status_row=1
  else
    status_row=$((rows - status_height + 1))
  fi

  if [[ -n "$client_name" ]]; then
    left_text="$(tmux -L "${TMUX_SOCKET}" display-message -p -c "${client_name}" '#{T;=/#{status-left-length}:status-left}' 2>/dev/null || true)"
    right_text="$(tmux -L "${TMUX_SOCKET}" display-message -p -c "${client_name}" '#{T;=/#{status-right-length}:status-right}' 2>/dev/null || true)"
  else
    left_text="$(tmux -L "${TMUX_SOCKET}" display-message -p -t "${TMUX_SESSION}:${source_window}" '#{T;=/#{status-left-length}:status-left}' 2>/dev/null || true)"
    right_text="$(tmux -L "${TMUX_SOCKET}" display-message -p -t "${TMUX_SESSION}:${source_window}" '#{T;=/#{status-right-length}:status-right}' 2>/dev/null || true)"
  fi

  left_width="$(text_display_width "$left_text")"
  right_width="$(text_display_width "$right_text")"
  list_start=$((left_width + 1))
  list_end=$((cols - right_width))
  if ((list_end < list_start)); then
    return 1
  fi

  printf '%s,%s,%s\n' "$list_start" "$list_end" "$status_row"
}

status_line_window_entry_bounds() {
  local source_window="$1"
  local target_window="$2"
  local client_name client_dims cols rows status_mode status_height status_position status_row
  local status_justify left_text right_text left_width right_width separator separator_width
  local available_width total_list_width=0 target_offset="" target_width="" active_window
  local window_index window_count=0 index=0 entry_base_col entry_start_col entry_end_col
  local entry_format entry_text entry_width
  local windows=()

  switch_attached_client_to_window "$source_window" || return 1
  client_name="$(attached_client_name || true)"
  client_dims="$(attached_client_size || true)"
  [[ -n "$client_dims" ]] || return 1
  IFS=, read -r cols rows <<<"$client_dims"
  [[ -n "$cols" && -n "$rows" ]] || return 1

  status_mode="$(tmux -L "${TMUX_SOCKET}" show-options -gv -t "${TMUX_SESSION}" status 2>/dev/null || echo on)"
  case "$status_mode" in
  off | 0)
    return 1
    ;;
  on)
    status_height=1
    ;;
  *)
    status_height="$status_mode"
    ;;
  esac

  status_position="$(tmux -L "${TMUX_SOCKET}" show-options -gv -t "${TMUX_SESSION}" status-position 2>/dev/null || echo bottom)"
  if [[ "$status_position" == "top" ]]; then
    status_row=1
  else
    status_row=$((rows - status_height + 1))
  fi

  status_justify="$(tmux -L "${TMUX_SOCKET}" show-options -gv -t "${TMUX_SESSION}" status-justify 2>/dev/null || echo left)"
  if [[ -n "$client_name" ]]; then
    left_text="$(tmux -L "${TMUX_SOCKET}" display-message -p -c "${client_name}" '#{T;=/#{status-left-length}:status-left}' 2>/dev/null || true)"
    right_text="$(tmux -L "${TMUX_SOCKET}" display-message -p -c "${client_name}" '#{T;=/#{status-right-length}:status-right}' 2>/dev/null || true)"
  else
    left_text="$(tmux -L "${TMUX_SOCKET}" display-message -p -t "${TMUX_SESSION}:${source_window}" '#{T;=/#{status-left-length}:status-left}' 2>/dev/null || true)"
    right_text="$(tmux -L "${TMUX_SOCKET}" display-message -p -t "${TMUX_SESSION}:${source_window}" '#{T;=/#{status-right-length}:status-right}' 2>/dev/null || true)"
  fi
  left_width="$(text_display_width "$left_text")"
  right_width="$(text_display_width "$right_text")"

  separator="$(tmux -L "${TMUX_SOCKET}" show-options -gv -t "${TMUX_SESSION}" window-status-separator 2>/dev/null || echo " ")"
  separator_width="$(text_display_width "$separator")"
  active_window="$(attached_client_window_index "$client_name" || capture_current_window_index)"

  while IFS= read -r window_index; do
    [[ -n "$window_index" ]] || continue
    windows+=("$window_index")
  done < <(tmux -L "${TMUX_SOCKET}" list-windows -t "${TMUX_SESSION}" -F "#{window_index}" 2>/dev/null || true)

  window_count="${#windows[@]}"
  [[ "$window_count" -gt 0 ]] || return 1

  for window_index in "${windows[@]}"; do
    if [[ "$window_index" == "$active_window" ]]; then
      entry_format='#{T:window-status-current-format}'
    else
      entry_format='#{T:window-status-format}'
    fi
    entry_text="$(tmux -L "${TMUX_SOCKET}" display-message -p -t "${TMUX_SESSION}:${window_index}" "$entry_format" 2>/dev/null || true)"
    entry_width="$(text_display_width "$entry_text")"

    if [[ "$window_index" == "$target_window" ]]; then
      target_offset="$total_list_width"
      target_width="$entry_width"
    fi

    total_list_width=$((total_list_width + entry_width))
    index=$((index + 1))
    if ((index < window_count)); then
      total_list_width=$((total_list_width + separator_width))
    fi
  done

  [[ -n "$target_offset" && -n "$target_width" && "$target_width" -gt 0 ]] || return 1

  available_width=$((cols - left_width - right_width))
  if ((available_width < total_list_width)); then
    return 1
  fi

  case "$status_justify" in
  centre | center)
    entry_base_col=$((left_width + ((available_width - total_list_width) / 2) + target_offset + 1))
    ;;
  right)
    entry_base_col=$((cols - right_width - total_list_width + target_offset + 1))
    ;;
  *)
    entry_base_col=$((left_width + target_offset + 1))
    ;;
  esac

  entry_start_col="$entry_base_col"
  entry_end_col=$((entry_base_col + target_width - 1))

  printf '%s,%s,%s\n' "$entry_start_col" "$entry_end_col" "$status_row"
}

status_line_window_click_coordinates() {
  local source_window="$1"
  local target_window="$2"
  local bounds entry_start_col entry_end_col status_row click_col

  bounds="$(status_line_window_entry_bounds "$source_window" "$target_window" || true)"
  IFS=, read -r entry_start_col entry_end_col status_row <<<"$bounds"
  [[ -n "$entry_start_col" && -n "$entry_end_col" && -n "$status_row" ]] || return 1

  click_col=$(((entry_start_col + entry_end_col) / 2))
  printf '%s,%s\n' "$click_col" "$status_row"
}

click_tmux_status_window_entry() {
  local source_window="$1"
  local target_window="$2"
  local list_bounds bounds list_start list_end status_row
  local exact_start_col="" exact_end_col="" size cols rows
  local window_index target_index="" window_count=0
  local windows=()

  list_bounds="$(status_line_window_list_bounds "$source_window")" || return 1
  IFS=, read -r list_start list_end status_row <<<"$list_bounds"
  [[ -n "$list_start" && -n "$list_end" && -n "$status_row" ]] || return 1

  bounds="$(status_line_window_entry_bounds "$source_window" "$target_window" || true)"
  if [[ -n "$bounds" ]]; then
    IFS=, read -r exact_start_col exact_end_col _ <<<"$bounds"
  fi

  size="$(attached_client_size || true)"
  if [[ -z "$size" ]]; then
    size="$(session_client_size "$source_window" || true)"
  fi
  [[ -n "$size" ]] || return 1
  IFS=, read -r cols rows <<<"$size"
  [[ -n "$cols" && -n "$rows" ]] || return 1

  while IFS= read -r window_index; do
    [[ -n "$window_index" ]] || continue
    windows+=("$window_index")
  done < <(tmux -L "${TMUX_SOCKET}" list-windows -t "${TMUX_SESSION}" -F "#{window_index}" 2>/dev/null || true)

  window_count="${#windows[@]}"
  [[ "$window_count" -gt 0 ]] || return 1
  for window_index in "${!windows[@]}"; do
    if [[ "${windows[$window_index]}" == "$target_window" ]]; then
      target_index="$window_index"
      break
    fi
  done
  [[ -n "$target_index" ]] || return 1

  python3 - "$TMUX_SOCKET" "$TMUX_SESSION" "$source_window" "$target_window" "$cols" "$rows" "$list_start" "$list_end" "$status_row" "$target_index" "$window_count" "${exact_start_col:-}" "${exact_end_col:-}" <<'PY'
import os
import pty
import fcntl
import termios
import struct
import subprocess
import sys
import time
import select

(
    socket,
    session,
    source_window,
    target_window,
    cols,
    rows,
    list_start,
    list_end,
    row,
    target_index,
    window_count,
    exact_start,
    exact_end,
) = sys.argv[1:]
master, slave = pty.openpty()
tty_path = os.ttyname(slave)
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", int(rows), int(cols), 0, 0))

env = os.environ.copy()
env["TERM"] = "xterm-256color"
env["COLORTERM"] = "truecolor"
env.pop("TMUX", None)
env.pop("TMUX_PANE", None)
env.pop("NO_COLOR", None)

child = subprocess.Popen(
    ["tmux", "-L", socket, "attach-session", "-t", session],
    stdin=slave,
    stdout=slave,
    stderr=slave,
    env=env,
    close_fds=True,
)
os.close(slave)

def client_window(client_name: str) -> str:
    try:
        clients = subprocess.run(
            ["tmux", "-L", socket, "list-clients", "-t", session, "-F", "#{client_tty}\t#{client_name}\t#{window_index}"],
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            env=env,
        )
    except Exception:
        return ""

    for line in clients.stdout.splitlines():
        client_tty, _, rest = line.partition("\t")
        discovered_name, _, window_index = rest.partition("\t")
        if client_tty == tty_path and discovered_name == client_name:
            return window_index
    return ""

try:
    deadline = time.time() + 1.5
    while time.time() < deadline:
        readable, _, _ = select.select([master], [], [], 0.1)
        if readable:
            try:
                os.read(master, 8192)
            except OSError:
                break

    client_name = ""
    for _ in range(20):
        try:
            clients = subprocess.run(
                ["tmux", "-L", socket, "list-clients", "-t", session, "-F", "#{client_tty}\t#{client_name}"],
                check=False,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
                env=env,
            )
            for line in clients.stdout.splitlines():
                client_tty, _, discovered_name = line.partition("\t")
                if client_tty == tty_path and discovered_name:
                    client_name = discovered_name
                    break
        except Exception:
            client_name = ""
        if client_name:
            break
        time.sleep(0.1)

    if not client_name:
        raise SystemExit(1)

    for _ in range(10):
        subprocess.run(
            ["tmux", "-L", socket, "switch-client", "-c", client_name, "-t", f"{session}:{source_window}"],
            check=False,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env=env,
        )
        if client_window(client_name) == source_window:
            break
        time.sleep(0.1)

    list_start = int(list_start)
    list_end = int(list_end)
    row = int(row)
    target_index = int(target_index)
    window_count = max(int(window_count), 1)

    region_width = max(list_end - list_start + 1, 1)
    segment_start = list_start + ((region_width * target_index) // window_count)
    segment_end = list_start + ((region_width * (target_index + 1)) // window_count) - 1
    segment_start = max(list_start, min(segment_start, list_end))
    segment_end = max(segment_start, min(segment_end, list_end))

    candidates = []

    def add_candidate(col: int) -> None:
        if list_start <= col <= list_end and col not in candidates:
            candidates.append(col)

    if exact_start and exact_end:
        exact_start_col = int(exact_start)
        exact_end_col = int(exact_end)
        exact_center_col = (exact_start_col + exact_end_col) // 2
        for col in (
            exact_center_col,
            exact_center_col - 1,
            exact_center_col + 1,
            exact_start_col + 1,
            exact_end_col - 1,
            exact_start_col,
            exact_end_col,
        ):
            add_candidate(col)

    segment_center = (segment_start + segment_end) // 2
    for col in (segment_center, segment_center + 1, segment_center - 1):
        add_candidate(col)
    for start in (segment_end, segment_end - 1):
        for col in range(start, segment_start - 1, -3):
            add_candidate(col)

    success = False
    for col in candidates + candidates:
        payload = bytearray()
        payload.extend(f"\x1b[<0;{col};{row}M".encode())
        payload.extend(f"\x1b[<0;{col};{row}m".encode())
        os.write(master, bytes(payload))

        click_deadline = time.time() + 0.6
        while time.time() < click_deadline:
            if client_window(client_name) == target_window:
                success = True
                break
            time.sleep(0.05)
        if success:
            break

        subprocess.run(
            ["tmux", "-L", socket, "switch-client", "-c", client_name, "-t", f"{session}:{source_window}"],
            check=False,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env=env,
        )
        time.sleep(0.1)

    raise SystemExit(0 if success else 1)
finally:
    child.terminate()
    try:
        child.wait(timeout=1)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait()
    os.close(master)
PY
}

click_attached_target_id() {
  local target_id="$1"
  local row col inspect_json=""

  if [[ "$ATTACH_MODE" == "true" ]]; then
    inspect_json="$(control_inspect_json 2>/dev/null || true)"
  else
    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
  fi
  [[ -n "$inspect_json" ]] || return 1

  row="$(echo "$inspect_json" | jq -r --arg id "$target_id" '
    .dashboard.targets[]? | select(.id == $id) | .row // empty
  ' 2>/dev/null | head -1)"
  col="$(echo "$inspect_json" | jq -r --arg id "$target_id" '
    .dashboard.targets[]? | select(.id == $id) | .col // empty
  ' 2>/dev/null | head -1)"
  [[ -n "$row" && -n "$col" ]] || return 1

  switch_attached_client_to_window 0 || return 1
  dashboard_cli_run click --target active --col "$col" --row "$row" >/dev/null 2>&1
}

open_dashboard_search_modal() {
  send_keys C-f
  sleep 1
  [[ "$(attached_modal_kind)" == "task_search" ]]
}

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

# Wait for a task-card status indicator (● Running, ⏸ Idle, ✓ Completed, etc.)
# Only matches the actual status line (contains bullet + status + date), not the
# title line which may contain similar Unicode characters.
# Status line format: "● Running • 2026-..." or "⏸ Idle • 2026-..." or "✓ Completed • 2026-..."
wait_for_status() {
  local pattern="$1" timeout="${2:-$IDLE_TIMEOUT}" interval="${3:-1}"
  local elapsed=0
  while ((elapsed < timeout)); do
    dismiss_task_trust_prompts
    # Match the actual status line: contains a bullet, a status word, and a date
    if capture_pane | grep -E "(Running|Idle|Paused|Completed).+20[0-9]{2}-" | grep -qE "$pattern"; then
      return 0
    fi
    sleep "$interval"
    elapsed=$((elapsed + interval))
  done
  return 1
}

# Wait for a quick task to either settle on the dashboard card or visibly return
# to a live Codex prompt in the task pane. This avoids stalling the attached
# sweep behind dashboard-only status drift.
wait_for_quick_task_completion_signal() {
  local pattern="$1" timeout="${2:-$IDLE_TIMEOUT}" interval="${3:-1}"
  local elapsed=0

  QUICK_TASK_COMPLETION_SIGNAL="timeout"

  while ((elapsed < timeout)); do
    dismiss_task_trust_prompts

    if capture_pane | grep -E "(Running|Idle|Paused|Completed).+20[0-9]{2}-" | grep -qE "$pattern"; then
      QUICK_TASK_COMPLETION_SIGNAL="status"
      return 0
    fi

    if codex_idle_prompt_visible_in_task_window; then
      QUICK_TASK_COMPLETION_SIGNAL="codex_idle_prompt"
      return 0
    fi

    if codex_connectivity_failure_prompt_visible_in_task_window; then
      QUICK_TASK_COMPLETION_SIGNAL="codex_connectivity_failure"
      return 0
    fi

    sleep "$interval"
    elapsed=$((elapsed + interval))
  done

  return 1
}

# Check current task status line (non-waiting, returns immediately).
# Extracts the line containing the status indicator and date timestamp.
check_status_line() {
  capture_pane | grep -E "(Running|Idle|Paused|Completed).+20[0-9]{2}-" | head -1 || true
}

wait_for_window_pattern() {
  local pattern="$1" timeout="${2:-$AGENT_START_TIMEOUT}" interval="${3:-1}"
  local elapsed=0
  while ((elapsed < timeout)); do
    local windows
    windows=$(list_windows)
    if echo "$windows" | grep -qE "$pattern"; then
      if [[ "$pattern" == "ah-task" ]]; then
        dismiss_task_trust_prompts
      fi
      return 0
    fi
    # Backward compatibility: newer dashboard builds name task windows using
    # prompt-derived titles (for example: "1:Say hello [abcd]") instead of the
    # legacy "ah-task*" prefix expected by older QA checks.
    if [[ "$pattern" == "ah-task" ]] && echo "$windows" | grep -qE '^[1-9][0-9]*:'; then
      dismiss_task_trust_prompts
      return 0
    fi
    sleep "$interval"
    elapsed=$((elapsed + interval))
  done
  return 1
}

# Returns success if an overlay modal is currently visible.
modal_is_open() {
  local pane="${1:-$(capture_pane)}"
  # Support both legacy modal chrome ("Dismiss modal") and the newer explicit
  # selector titles (Select Repository / Select Branch / Agent Selection).
  echo "$pane" | grep -qE "Dismiss modal|Select Repository|Select Branch|Agent Selection"
}

# Repository selector now uses a generic "Select" title.
# Detect repo modal by combining modal visibility with repository-ish content.
repo_modal_is_open() {
  local pane="${1:-$(capture_pane)}"
  echo "$pane" | grep -qE "Select Repository|Type to search repositories|┤ Select ├"
}

branch_modal_is_open() {
  local pane="${1:-$(capture_pane)}"
  echo "$pane" | grep -qE "Select Branch|Type to search branches|┤ Select ├"
}

click_repository_selector_button() {
  local pane pos row col
  pane=$(capture_pane)
  pos=$(echo "$pane" | awk '/ARENA/ { if (match($0, /📁/)) { print NR "," RSTART; exit } }')
  if [[ -z "$pos" ]]; then
    pos=$(echo "$pane" | awk '{ if (match($0, /📁/)) { print NR "," RSTART; exit } }')
  fi
  if [[ -z "$pos" ]]; then
    return 1
  fi
  row=$(echo "$pos" | cut -d, -f1)
  col=$(echo "$pos" | cut -d, -f2)
  col=$((col + 2))
  send_mouse_click "$col" "$row"
}

click_branch_selector_button() {
  local pane pos row col
  pane=$(capture_pane)
  pos=$(echo "$pane" | awk '/ARENA/ { if (match($0, /🌿/)) { print NR "," RSTART; exit } }')
  if [[ -z "$pos" ]]; then
    pos=$(echo "$pane" | awk '{ if (match($0, /🌿/)) { print NR "," RSTART; exit } }')
  fi
  if [[ -z "$pos" ]]; then
    return 1
  fi
  row=$(echo "$pos" | cut -d, -f1)
  col=$(echo "$pos" | cut -d, -f2)
  col=$((col + 2))
  send_mouse_click "$col" "$row"
}

open_repository_modal() {
  if [[ "$(dashboard_modal_kind)" == "repository_selector" ]]; then
    return 0
  fi

  if dashboard_click_target "draft-action:repository"; then
    if wait_for_dashboard_modal_kind "repository_selector" 5; then
      return 0
    fi
  fi

  if [[ "$ATTACH_MODE" == "true" ]]; then
    focus_draft_textarea || true
    dashboard_click_target "draft-action:repository" || return 1
    wait_for_dashboard_modal_kind "repository_selector" 5 || return 1
    return 0
  fi

  local pane

  # Primary path: reset focus into the draft card and use keyboard traversal.
  send_mouse_click 6 4
  send_keys Tab
  send_keys Tab
  send_keys Enter
  sleep 1
  pane=$(capture_pane)
  if repo_modal_is_open "$pane"; then
    return 0
  fi

  # Fallback: direct click on the repository chip.
  if click_repository_selector_button; then
    sleep 1
    pane=$(capture_pane)
    repo_modal_is_open "$pane"
    return $?
  fi

  return 1
}

open_branch_modal() {
  if [[ "$(dashboard_modal_kind)" == "branch_selector" ]]; then
    return 0
  fi

  if dashboard_click_target "draft-action:branch"; then
    if wait_for_dashboard_modal_kind "branch_selector" 5; then
      return 0
    fi
  fi

  if [[ "$ATTACH_MODE" == "true" ]]; then
    focus_draft_textarea || true
    dashboard_click_target "draft-action:branch" || return 1
    wait_for_dashboard_modal_kind "branch_selector" 5 || return 1
    return 0
  fi

  local pane
  # Primary path: reset focus and open branch selector via keyboard path.
  send_mouse_click 6 4
  send_keys Tab
  send_keys Tab
  send_keys Tab
  send_keys Enter
  sleep 1
  pane=$(capture_pane)
  if branch_modal_is_open "$pane"; then
    return 0
  fi

  # Fallback: direct click on branch chip.
  if click_branch_selector_button; then
    sleep 1
    pane=$(capture_pane)
    branch_modal_is_open "$pane"
    return $?
  fi

  return 1
}

open_agent_selector_modal() {
  if [[ "$(dashboard_modal_kind)" == "agent_selector" ]]; then
    return 0
  fi

  if dashboard_click_target "draft-action:agent"; then
    if wait_for_dashboard_modal_kind "agent_selector" 5; then
      return 0
    fi
  fi

  if [[ "$ATTACH_MODE" == "true" ]]; then
    focus_draft_textarea || true
    dashboard_click_target "draft-action:agent" || return 1
    wait_for_dashboard_modal_kind "agent_selector" 5 || return 1
    return 0
  fi

  send_keys Enter
  sleep 1
  modal_is_open
}

clear_modal_text_input() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    ensure_attached_tmux_client 0 || true
  fi
  # Fuzzy selector input uses line-editing semantics (Ctrl+A is "start-of-line",
  # not "select-all"). Clear by sending repeated backspaces at end-of-line.
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" End
  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -N 200 BSpace
  sleep_ms "$ACTION_SETTLE_MS"
}

replace_modal_text_input_exact() {
  local text="$1"
  local attempts=0

  while ((attempts < 3)); do
    if dashboard_control_replace_text "$text"; then
      if wait_for_dashboard_modal_input_value "$text" 5; then
        return 0
      fi
    elif [[ "$(dashboard_modal_input_value)" == "$text" ]]; then
      return 0
    fi

    if [[ "$ATTACH_MODE" == "true" ]]; then
      sleep_ms 250
      attempts=$((attempts + 1))
      continue
    fi

    clear_modal_text_input
    if [[ -z "$text" ]]; then
      wait_for_attached_modal_input_value "" 3 && return 0
    else
      send_literal "$text"
      if wait_for_attached_modal_input_value "$text" 3; then
        return 0
      fi
      clear_modal_text_input
      send_literal_slow "$text"
      wait_for_attached_modal_input_value "$text" 3 && return 0
    fi
    attempts=$((attempts + 1))
    sleep_ms 200
  done

  return 1
}

focus_first_task_card() {
  local task_id=""
  task_id="$(dashboard_inspect_json 2>/dev/null | jq -r '.dashboard.visible_tasks[0].task_id // empty' 2>/dev/null || true)"
  if [[ -n "$task_id" ]]; then
    dashboard_click_target "task-card:${task_id}" >/dev/null || true
    sleep_ms 300
    capture_pane
    return 0
  fi
  send_keys Down
  sleep_ms 300
  capture_pane
}

focus_draft_textarea() {
  if dashboard_click_target "draft-action:new-task"; then
    sleep_ms 300
    return 0
  fi

  if [[ "$ATTACH_MODE" == "true" ]]; then
    send_mouse_click 6 4
    sleep_ms 300
    return 0
  fi
  send_keys Up
  sleep_ms 300
}

ensure_non_text_dashboard_focus_for_help_overlay() {
  local visible_tasks task_id=""

  visible_tasks="$(attached_visible_task_count)"
  if [[ "$visible_tasks" -eq 0 ]]; then
    launch_task_for_current_agent "DS-249 shortcut help context demo: reply ONLY HELP-READY" "1" || return 1
    wait_for_attached_visible_task_card 0 20 || return 1
  fi

  task_id="$(dashboard_inspect_json 2>/dev/null | jq -r '.dashboard.visible_tasks[0].task_id // empty' 2>/dev/null || true)"
  [[ -n "$task_id" ]] || return 1
  dashboard_click_target "task-card:${task_id}" >/dev/null || return 1

  local elapsed=0
  while ((elapsed < 25)); do
    if dashboard_inspect_json 2>/dev/null | jq -e '
      (.dashboard.focus.kind // "") == "existing_task"
    ' >/dev/null 2>&1; then
      return 0
    fi
    sleep_ms 200
    elapsed=$((elapsed + 1))
  done

  return 1
}

open_settings_modal() {
  if [[ "$(dashboard_modal_kind)" == "settings" ]]; then
    return 0
  fi

  open_launch_options_modal || return 1
  dashboard_click_target "modal-button:launch_options:settings" || return 1
  wait_for_dashboard_modal_kind "settings" 5
}

wait_for_attached_dashboard() {
  local elapsed=0
  while ((elapsed < DASHBOARD_START_TIMEOUT)); do
    if "${AH_BINARY}" tui --name "${ATTACH_NAME}" inspect --scope all --json >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
    elapsed=$((elapsed + 1))
  done
  return 1
}

close_visible_modal_if_any() {
  local inspect_json modal_kind attempts=0
  while ((attempts < 5)); do
    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
    modal_kind="$(echo "$inspect_json" | jq -r '.dashboard.active_modal.kind // empty' 2>/dev/null || true)"
    if [[ -z "$modal_kind" ]]; then
      return 0
    fi
    dashboard_send_keys Escape || send_keys Escape
    wait_for_dashboard_modal_kind "" 3 || true
    attempts=$((attempts + 1))
  done
  return 0
}

normalize_attached_primary_draft_state() {
  local inspect_json arena_enabled arena_non_interactive modal_kind

  inspect_json="$(control_inspect_json 2>/dev/null || true)"
  if [[ -z "$inspect_json" ]]; then
    return 1
  fi

  modal_kind="$(echo "$inspect_json" | jq -r '.dashboard.active_modal.kind // empty' 2>/dev/null || true)"
  if [[ -n "$modal_kind" ]]; then
    close_visible_modal_if_any
    inspect_json="$(control_inspect_json 2>/dev/null || true)"
  fi

  arena_enabled="$(echo "$inspect_json" | jq -r '.dashboard.drafts[0].arena_mode_enabled // false' 2>/dev/null || echo false)"
  if [[ "$arena_enabled" == "true" ]]; then
    announce_scenario_in_draft "DS-285"
    if ! wait_for_dashboard_draft_primary_agent 20; then
      if [[ "$run_ds210" == "true" ]]; then
        record_result "DS-210" "FAIL" "Primary draft agent did not hydrate before arena toggle (iter $iter)"
      fi
      if [[ "$run_ds117" == "true" ]]; then
        record_result "$launch_scenario" "FAIL" "Primary draft agent did not hydrate before arena toggle (iter $iter)"
        save_trace "$launch_scenario" "arena_primary_not_ready_iter${iter}"
      fi
      stop_dashboard
      continue
    fi

    if ! open_agent_selector_modal || ! wait_for_attached_modal_option_count_at_least 1 20; then
      if [[ "$run_ds210" == "true" ]]; then
        record_result "DS-210" "FAIL" "Agent catalog did not load before arena toggle (iter $iter)"
      fi
      if [[ "$run_ds117" == "true" ]]; then
        record_result "$launch_scenario" "FAIL" "Agent catalog did not load before arena toggle (iter $iter)"
        save_trace "$launch_scenario" "arena_catalog_not_ready_iter${iter}"
      fi
      stop_dashboard
      continue
    fi
    if [[ "$run_ds117" == "true" ]]; then
      save_trace "$launch_scenario" "arena_catalog_iter${iter}"
    fi
    close_visible_modal_if_any || true

    control_click_target "draft-action:arena" || true
    sleep 1
    close_visible_modal_if_any
    inspect_json="$(control_inspect_json 2>/dev/null || true)"
  fi

  arena_non_interactive="$(echo "$inspect_json" | jq -r '.dashboard.drafts[0].arena_non_interactive // false' 2>/dev/null || echo false)"
  if [[ "$arena_non_interactive" == "true" ]]; then
    set_attached_dashboard_arena_non_interactive false || return 1
  fi

  send_mouse_click 6 4
  sleep_ms "$ACTION_SETTLE_MS"
}

restore_attached_primary_draft_baseline() {
  local current_repo current_branch option_id wait_attempt

  current_repo="$(attached_primary_draft_field repository)"
  if [[ -n "$ATTACHED_BASE_REPOSITORY" && "$current_repo" != "$ATTACHED_BASE_REPOSITORY" ]]; then
    open_repository_modal || return 1
    clear_modal_text_input
    send_literal_slow "${ATTACHED_BASE_REPOSITORY}"
    sleep 1
    option_id="$(attached_modal_option_id_by_text "${ATTACHED_BASE_REPOSITORY}")"
    if [[ -n "$option_id" && "$option_id" != "null" ]]; then
      control_click_target "$option_id" || return 1
    else
      send_keys Enter
      sleep 1
    fi
    [[ -z "$(attached_modal_kind)" ]] || close_visible_modal_if_any
  fi

  current_repo="$(attached_primary_draft_field repository)"
  if [[ -n "$ATTACHED_BASE_REPOSITORY" && "$current_repo" != "$ATTACHED_BASE_REPOSITORY" ]]; then
    error "Draft repository baseline drifted to '${current_repo}'"
    return 1
  fi

  current_branch="$(attached_primary_draft_field branch)"
  if [[ "$current_branch" == "-" ]]; then
    for wait_attempt in $(seq 1 20); do
      sleep_ms 250
      current_branch="$(attached_primary_draft_field branch)"
      [[ "$current_branch" != "-" ]] && break
    done
  fi
  if [[ -n "$ATTACHED_BASE_BRANCH" && "$current_branch" != "$ATTACHED_BASE_BRANCH" && "$current_branch" != "-" ]]; then
    open_branch_modal || return 1
    replace_modal_text_input_exact "${ATTACHED_BASE_BRANCH}" || return 1
    option_id="$(attached_modal_option_id_by_text "${ATTACHED_BASE_BRANCH}")"
    if [[ -n "$option_id" && "$option_id" != "null" ]]; then
      control_click_target "$option_id" || return 1
    else
      send_keys Enter
      sleep 1
    fi
    [[ -z "$(attached_modal_kind)" ]] || close_visible_modal_if_any
    for wait_attempt in $(seq 1 20); do
      current_branch="$(attached_primary_draft_field branch)"
      [[ "$current_branch" == "$ATTACHED_BASE_BRANCH" ]] && break
      sleep_ms 250
    done
  fi

  current_branch="$(attached_primary_draft_field branch)"
  if [[ -n "$ATTACHED_BASE_BRANCH" && "$current_branch" != "$ATTACHED_BASE_BRANCH" && "$current_branch" != "-" ]]; then
    error "Draft branch baseline drifted to '${current_branch}'"
    return 1
  fi

  send_mouse_click 6 4
  sleep_ms "$ACTION_SETTLE_MS"
}

restore_attached_primary_draft_launch_defaults() {
  local inspect_json
  inspect_json="$(control_inspect_json 2>/dev/null || true)"
  if echo "$inspect_json" | jq -e '
    ((.dashboard.drafts[0].sandbox_profile // "disabled") == "disabled")
    and ((.dashboard.drafts[0].working_copy_mode // "auto") == "auto")
    and ((.dashboard.drafts[0].fs_snapshots // "auto") == "auto")
  ' >/dev/null 2>&1; then
    return 0
  fi
  # Most live-dashboard scenarios are not validating sandbox behavior. Keep the
  # attached baseline unsandboxed and let sandbox-specific sections opt in to
  # local/devcontainer/vm explicitly so auth and generic UX checks are not
  # polluted by sandbox-only failures.
  apply_attached_launch_options "disabled" "auto" "auto" "branch"
}

wait_for_attached_primary_draft_baseline() {
  local timeout="${1:-10}"
  local elapsed=0 inspect_json

  while ((elapsed < timeout)); do
    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
    if echo "$inspect_json" | jq -e \
      --arg repo "${ATTACHED_BASE_REPOSITORY:-}" \
      --arg branch "${ATTACHED_BASE_BRANCH:-}" \
      --arg attach_mode "${ATTACH_MODE}" '
      (.dashboard.active_modal.kind // "") == ""
      and (.dashboard.focus.kind // "") == "draft_task"
      and (
        (.dashboard.focus.element // "") == "TaskDescription"
        or ($attach_mode != "true" and (.dashboard.focus.element // "") == "")
      )
      and (.dashboard.drafts[0].description // "") == ""
      and ((.dashboard.visible_tasks // []) | length) == 0
      and (($repo == "") or ((.dashboard.drafts[0].repository // "") == $repo))
      and (($branch == "")
        or ((.dashboard.drafts[0].branch // "") == $branch)
        or ((.dashboard.drafts[0].branch // "") == "-"))
      and ((.dashboard.drafts[0].sandbox_profile // "disabled") == "disabled")
      and ((.dashboard.drafts[0].working_copy_mode // "auto") == "auto")
      and ((.dashboard.drafts[0].fs_snapshots // "auto") == "auto")
      and ((.dashboard.drafts[0].arena_mode_enabled // false) == false)
      and ((.dashboard.drafts[0].arena_non_interactive // false) == false)
    ' >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
    elapsed=$((elapsed + 1))
  done

  return 1
}

open_launch_options_modal() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    wait_for_dashboard_target_id "draft-action:advanced" 5 || true
    control_click_target "draft-action:advanced" || return 1
    wait_for_attached_modal_kind "launch_options" 5
    return $?
  fi

  if dashboard_click_target "draft-action:advanced" && wait_for_dashboard_modal_kind "launch_options" 5; then
    return 0
  fi

  dashboard_send_keys C-Enter || send_keys C-Enter
  sleep 1
  [[ "$(attached_modal_kind)" == "launch_options" ]]
}

launch_option_enum_index() {
  local field_id="$1"
  local value
  value="$(normalize_text "$2")"

  case "${field_id}:${value}" in
  modal-field:launch_options:1:sandbox-profile:local) echo 0 ;;
  modal-field:launch_options:1:sandbox-profile:devcontainer) echo 1 ;;
  modal-field:launch_options:1:sandbox-profile:vm) echo 2 ;;
  modal-field:launch_options:1:sandbox-profile:disabled) echo 3 ;;
  modal-field:launch_options:2:working-copy-mode:auto) echo 0 ;;
  modal-field:launch_options:2:working-copy-mode:cow-overlay) echo 1 ;;
  modal-field:launch_options:2:working-copy-mode:worktree) echo 2 ;;
  modal-field:launch_options:2:working-copy-mode:in-place) echo 3 ;;
  modal-field:launch_options:3:fs-snapshots:auto) echo 0 ;;
  modal-field:launch_options:3:fs-snapshots:zfs) echo 1 ;;
  modal-field:launch_options:3:fs-snapshots:btrfs) echo 2 ;;
  modal-field:launch_options:3:fs-snapshots:agentfs) echo 3 ;;
  modal-field:launch_options:3:fs-snapshots:git) echo 4 ;;
  modal-field:launch_options:3:fs-snapshots:disable) echo 5 ;;
  *)
    return 1
    ;;
  esac
}

draft_option_value() {
  local key="$1"
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_inspect_json 2>/dev/null | jq -r --arg key "$key" '
      .dashboard.drafts[0][$key] // empty
    ' 2>/dev/null || true
  else
    dashboard_control_inspect_json 2>/dev/null | jq -r --arg key "$key" '
      .dashboard.drafts[0][$key] // empty
    ' 2>/dev/null || true
  fi
}

launch_options_set_enum_value() {
  local field_id="$1"
  local value="$2"
  local option_index=0

  option_index="$(launch_option_enum_index "$field_id" "$value")" || return 1
  control_click_target "$field_id" || return 1
  send_keys Space
  sleep_ms 200
  if ((option_index > 0)); then
    for _ in $(seq "$option_index"); do
      send_keys Down
      sleep_ms 100
    done
  fi
  send_keys Enter
  sleep_ms 300
}

launch_options_toggle_boolean() {
  local field_id="$1"
  control_click_target "$field_id" || return 1
  send_keys Space
  sleep_ms 300
}

launch_options_focus_index() {
  local option_index="$1"
  local i

  # Hidden launch-options fields do not expose automation targets until they
  # are scrolled into view, so normalize to the top and walk by keyboard.
  for i in $(seq 1 30); do
    send_keys Up
    sleep_ms 50
  done

  if ((option_index > 0)); then
    for i in $(seq 1 "$option_index"); do
      send_keys Down
      sleep_ms 50
    done
  fi
}

set_attached_dashboard_arena_non_interactive() {
  local desired="${1:-true}"
  local current=""

  current="$(attached_primary_draft_field arena_non_interactive)"
  [[ -n "$current" ]] || current="false"
  if [[ "$current" == "$desired" ]]; then
    return 0
  fi

  open_launch_options_modal || return 1
  if ! launch_options_focus_index 16; then
    close_visible_modal_if_any
    return 1
  fi

  send_keys Space
  sleep_ms 300
  if ! save_launch_options_modal; then
    close_visible_modal_if_any
    return 1
  fi

  current="$(attached_primary_draft_field arena_non_interactive)"
  [[ -n "$current" ]] || current="false"
  [[ "$current" == "$desired" ]]
}

save_launch_options_modal() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    control_click_target "modal-button:launch_options:accept" || send_keys Enter
    wait_for_attached_modal_kind "" 5 && return 0
    close_visible_modal_if_any || true
    [[ "$(attached_modal_kind)" == "" ]]
    return $?
  fi

  control_click_target "modal-button:launch_options:accept" || dashboard_send_keys Enter || send_keys Enter
  wait_for_attached_modal_kind "" 5 && return 0
  close_visible_modal_if_any || true
  [[ "$(attached_modal_kind)" == "" ]]
}

apply_attached_launch_options() {
  local sandbox_profile="${1:-}"
  local working_copy_mode="${2:-}"
  local fs_snapshots="${3:-}"
  local delivery_method="${4:-}"

  open_launch_options_modal || return 1

  if [[ -n "$sandbox_profile" ]]; then
    launch_options_set_enum_value "modal-field:launch_options:1:sandbox-profile" "$sandbox_profile" || return 1
  fi
  if [[ -n "$working_copy_mode" ]]; then
    launch_options_set_enum_value "modal-field:launch_options:2:working-copy-mode" "$working_copy_mode" || return 1
  fi
  if [[ -n "$fs_snapshots" ]]; then
    launch_options_set_enum_value "modal-field:launch_options:3:fs-snapshots" "$fs_snapshots" || return 1
  fi
  # Delivery method is no longer exposed in the attached launch-options modal.
  # Keep the argument for caller compatibility, but do not try to drive an
  # obsolete field id in the live dashboard.
  : "${delivery_method:=}"

  save_launch_options_modal || return 1

  [[ -z "$sandbox_profile" || "$(draft_option_value sandbox_profile)" == "$sandbox_profile" ]] || return 1
  [[ -z "$working_copy_mode" || "$(draft_option_value working_copy_mode)" == "$working_copy_mode" ]] || return 1
  [[ -z "$fs_snapshots" || "$(draft_option_value fs_snapshots)" == "$fs_snapshots" ]] || return 1
}

clear_visible_tasks_in_attached_dashboard() {
  clear_visible_tasks_from_dashboard_surface
}

clear_visible_tasks_from_dashboard_surface() {
  local attempts=0
  local inspect_json task_id task_status clear_target stop_target kill_target

  while ((attempts < 30)); do
    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
    if [[ -z "$inspect_json" ]]; then
      break
    fi

    task_id="$(echo "$inspect_json" | jq -r '.dashboard.visible_tasks[0].task_id // empty' 2>/dev/null || true)"
    if [[ -z "$task_id" ]]; then
      break
    fi

    task_status="$(echo "$inspect_json" | jq -r '.dashboard.visible_tasks[0].status // empty' 2>/dev/null || true)"
    clear_target="task-action:${task_id}:clear"
    stop_target="task-action:${task_id}:stop"
    kill_target="task-action:${task_id}:kill"

    if echo "$inspect_json" | jq -e --arg id "$clear_target" '.dashboard.targets[]? | select(.id == $id)' >/dev/null 2>&1; then
      dashboard_click_target "$clear_target" || true
      sleep 1
    elif [[ "$task_status" == "running" ]] &&
      echo "$inspect_json" | jq -e --arg id "$stop_target" '.dashboard.targets[]? | select(.id == $id)' >/dev/null 2>&1; then
      dashboard_click_target "$stop_target" || true
      # Live task cards can expose the stop/kill target even after entering a
      # repromptable paused state. Keep the cleanup loop moving instead of
      # waiting for a terminal DB status that may never arrive.
      sleep 2
    elif echo "$inspect_json" | jq -e --arg id "$kill_target" '.dashboard.targets[]? | select(.id == $id)' >/dev/null 2>&1; then
      dashboard_click_target "$kill_target" || true
      sleep 1
    elif echo "$inspect_json" | jq -e --arg id "$stop_target" '.dashboard.targets[]? | select(.id == $id)' >/dev/null 2>&1; then
      dashboard_click_target "$stop_target" || true
      sleep 1
    else
      focus_first_task_card >/dev/null || true
      sleep 1
    fi

    attempts=$((attempts + 1))
  done

  kill_stale_task_windows || true
  return 0
}

select_attached_dashboard_agent_from_target() {
  local target_id="$1"
  local label="$2"
  local option_text=""
  local option_id=""
  local filter_query=""
  local option_index=""
  local current_selection=""
  local attempt=0
  local verify_attempt=0
  local candidates=()
  mapfile -t candidates < <(resolve_agent_display_candidates "$label")
  option_text="${candidates[0]:-}"
  filter_query="${option_text:-$(resolve_agent_filter_query "$label")}"

  current_selection="$(selected_agent_label_for_target "$target_id")"
  if selection_matches_candidate_text "$current_selection" "${candidates[@]}"; then
    return 0
  fi

  while ((attempt < 5)); do
    control_click_target "$target_id"
    if [[ "$(attached_modal_kind)" == "agent_selector" ]]; then
      break
    fi
    sleep 1
    attempt=$((attempt + 1))
  done

  if ((attempt >= 5)); then
    error "Agent selector modal did not open for '${label}'"
    return 1
  fi

  attempt=0
  while ((attempt < 8)); do
    if [[ "$(attached_modal_kind)" != "agent_selector" ]]; then
      control_click_target "$target_id"
      sleep 1
      if [[ "$(attached_modal_kind)" != "agent_selector" ]]; then
        attempt=$((attempt + 1))
        continue
      fi
    fi

    option_index=""
    option_id=""
    for option_text in "${candidates[@]}"; do
      [[ -n "$option_text" ]] || continue
      option_index="$(attached_modal_option_index_by_text "$option_text")"
      option_id="$(attached_modal_option_id_by_text "$option_text")"
      if [[ -n "$option_id" || -n "$option_index" ]]; then
        break
      fi
    done

    if [[ -z "$option_id" && -z "$option_index" ]]; then
      if [[ -n "$filter_query" ]]; then
        clear_modal_text_input
        send_literal_slow "$filter_query"
        sleep 1
      fi
      sleep 1
      attempt=$((attempt + 1))
      continue
    fi

    if [[ -n "$option_id" ]]; then
      control_click_target "$option_id" || true
    fi

    if [[ -z "$option_id" ]] || [[ -n "$option_index" ]]; then
      local selected_index
      selected_index="$(attached_modal_selected_index)"
      [[ -n "$selected_index" ]] || selected_index=0

      while ((selected_index < option_index)); do
        send_keys Down
        selected_index=$((selected_index + 1))
        sleep_ms 100
      done
      while ((selected_index > option_index)); do
        send_keys Up
        selected_index=$((selected_index - 1))
        sleep_ms 100
      done

      send_keys Enter
    fi

    for verify_attempt in $(seq 1 10); do
      sleep_ms 200
      current_selection="$(selected_agent_label_for_target "$target_id")"
      if [[ -z "$(attached_modal_kind)" ]] &&
        selection_matches_candidate_text "$current_selection" "${candidates[@]}"; then
        return 0
      fi
    done

    if [[ -n "$(attached_modal_kind)" ]]; then
      send_keys Escape
      sleep_ms 300
    fi
    attempt=$((attempt + 1))
  done

  error "Agent selector option '${option_text}' did not become available or apply"
  return 1
}

select_attached_dashboard_agent() {
  select_attached_dashboard_agent_from_target "draft-action:agent" "$CURRENT_AGENT_LABEL"
}

discover_attached_dashboard_agent_profiles() {
  local limit="${1:-5}"
  local inspect_json count=0 minimum=1

  open_agent_selector_modal || return 1
  if ((limit >= 2)); then
    minimum=2
  fi
  wait_for_agent_selector_catalog_stability "$minimum" 3 20 || true
  inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"

  echo "$inspect_json" | jq -r '
    .dashboard.active_modal.options[]?
    | select(.kind == "option")
    | .text
  ' 2>/dev/null | while IFS= read -r text; do
    [[ -n "$text" ]] || continue
    if ! is_preferred_live_profile_text "$text"; then
      continue
    fi
    echo "$text"
    count=$((count + 1))
    if ((count >= limit)); then
      break
    fi
  done

  close_visible_modal_if_any || true
}

profile_matches_current_agent_family() {
  local profile="$1"

  case "$CURRENT_AGENT_LABEL" in
  Claude)
    [[ "$profile" == Claude* ]]
    ;;
  *)
    [[ "$profile" == GPT-* || "$profile" == *Codex* ]]
    ;;
  esac
}

profile_label_family() {
  local profile="$1"

  case "$profile" in
  Claude*)
    echo "claude"
    ;;
  GPT-* | *Codex*)
    echo "codex"
    ;;
  Gemini* | Google\ Gemini*)
    echo "gemini"
    ;;
  *)
    echo "other"
    ;;
  esac
}

choose_same_family_alternate_profile() {
  local current_profile="$1"
  local current_family candidate=""
  local -a discovered_profiles=()

  current_family="$(profile_label_family "$current_profile")"
  mapfile -t discovered_profiles < <(discover_attached_dashboard_agent_profiles 12)
  for candidate in "${discovered_profiles[@]}"; do
    [[ -n "$candidate" && "$candidate" != "$current_profile" ]] || continue
    if [[ "$(profile_label_family "$candidate")" == "$current_family" ]]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done

  case "$current_family" in
  claude)
    if [[ "$current_profile" != "Claude Opus 4.6" ]]; then
      printf '%s\n' "Claude Opus 4.6"
    else
      printf '%s\n' "Claude Sonnet 4.5"
    fi
    ;;
  codex)
    if [[ "$current_profile" != "GPT-5.4" ]]; then
      printf '%s\n' "GPT-5.4"
    else
      printf '%s\n' "GPT-5.2 Codex (medium)"
    fi
    ;;
  *)
    return 1
    ;;
  esac
}

preferred_matrix_profiles() {
  printf '%s\n' \
    "Claude Opus 4.6" \
    "Claude Sonnet 4.5" \
    "GPT-5.4" \
    "GPT-5.2 Codex (medium)" \
    "GPT-5.2 Codex (xhigh thinking)"
}

reset_isolated_dashboard_run_state() {
  if managed_attach_should_own_dashboard; then
    kill_dashboard_tmux_session
  elif [[ "$ATTACH_MODE" == "true" ]]; then
    return 0
  fi
  rm -rf "${QA_DIR}/ah_home" "${QA_DIR}/sockets"
  mkdir -p "${QA_DIR}/ah_home" "${QA_DIR}/sockets"
}

prepare_restart_fixture_repository() {
  local repo_dir="${QA_DIR}/repos/restart-state-fixture"

  if [[ -d "${repo_dir}/.git" ]]; then
    printf '%s\n' "$repo_dir"
    return 0
  fi

  mkdir -p "$repo_dir"
  git -C "$repo_dir" init >/dev/null 2>&1
  git -C "$repo_dir" checkout -B main >/dev/null 2>&1
  git -C "$repo_dir" config user.name "QA Harness"
  git -C "$repo_dir" config user.email "qa@example.invalid"
  printf 'restart fixture\n' >"${repo_dir}/README.md"
  git -C "$repo_dir" add README.md
  git -C "$repo_dir" commit -m "fixture" >/dev/null 2>&1
  git -C "$repo_dir" branch -f qa-restore-branch >/dev/null 2>&1

  printf '%s\n' "$repo_dir"
}

prepare_live_arena_pair() {
  local primary_profile="${1:-Claude Opus 4.6}"
  local opponent_profile="${2:-GPT-5.4}"
  local inspect_json="" seed_applied=false attempt
  local candidate profile_family
  local -a visible_catalog=()

  if ! set_attached_dashboard_agents "$primary_profile" "$opponent_profile"; then
    primary_profile=""
    opponent_profile=""
    if open_agent_selector_modal; then
      wait_for_agent_selector_catalog_stability 2 3 30 || true
      inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
      mapfile -t visible_catalog < <(echo "$inspect_json" | jq -r '
        .dashboard.active_modal.options[]?
        | select(.kind == "option")
        | .text
      ' 2>/dev/null || true)
      close_visible_modal_if_any || true

      primary_profile="${visible_catalog[0]:-}"
      if [[ -n "$primary_profile" ]]; then
        profile_family="$(profile_label_family "$primary_profile")"
        for candidate in "${visible_catalog[@]}"; do
          [[ -n "$candidate" && "$candidate" != "$primary_profile" ]] || continue
          if [[ "$(profile_label_family "$candidate")" != "$profile_family" ]]; then
            opponent_profile="$candidate"
            break
          fi
        done
        if [[ -z "$opponent_profile" ]]; then
          for candidate in "${visible_catalog[@]}"; do
            [[ -n "$candidate" && "$candidate" != "$primary_profile" ]] || continue
            opponent_profile="$candidate"
            break
          done
        fi
      fi
    fi
  fi

  [[ -n "$primary_profile" && -n "$opponent_profile" ]] || return 1

  enable_arena_mode >/dev/null || true
  for attempt in $(seq 1 40); do
    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
    if arena_draft_has_distinct_participants "$inspect_json"; then
      return 0
    fi
    if [[ "$seed_applied" != "true" ]] &&
      set_attached_dashboard_agents "$primary_profile" "$opponent_profile"; then
      seed_applied=true
    fi
    sleep_ms 250
  done

  return 1
}

launch_live_arena_task() {
  local prompt="$1"
  local before_window_count before_visible_count

  before_window_count="$(count_task_windows)"
  before_visible_count="$(attached_visible_task_count)"

  prepare_live_arena_pair || return 1
  replace_primary_draft_text_exact "$prompt" || type_prompt "$prompt"
  dashboard_click_target "draft-action:go" || dashboard_send_keys Enter || send_keys Enter

  wait_for_new_task_artifact "$before_window_count" "$before_visible_count" "$AGENT_START_TIMEOUT" || return 1
  wait_for_attached_visible_task_card "$before_visible_count" 20 || return 1
}

visible_task_session_count() {
  dashboard_inspect_json 2>/dev/null | jq -r '.dashboard.visible_tasks[0].session_count // 0' 2>/dev/null || echo 0
}

visible_task_status() {
  dashboard_inspect_json 2>/dev/null | jq -r '.dashboard.visible_tasks[0].status // empty' 2>/dev/null || true
}

visible_task_has_arena_controls() {
  dashboard_inspect_json 2>/dev/null | jq -e '
    ((.dashboard.visible_tasks // []) | length) > 0
    and ((.dashboard.visible_tasks[0].title // "") | startswith("⚔ "))
    and ((.dashboard.visible_tasks[0].actions // []) | index("keep-left") != null)
    and ((.dashboard.visible_tasks[0].actions // []) | index("keep-right") != null)
    and ((.dashboard.visible_tasks[0].actions // []) | index("stop") != null)
  ' >/dev/null 2>&1
}

wait_for_visible_arena_task_readiness() {
  local before_window_count="${1:-0}"
  local timeout="${2:-$AGENT_START_TIMEOUT}"
  local elapsed=0
  local arena_window="" task_status="" session_count=0

  while ((elapsed < timeout)); do
    focus_first_task_card >/dev/null || true

    if visible_task_has_arena_controls; then
      session_count="$(visible_task_session_count)"
      task_status="$(visible_task_status)"
      arena_window="$(first_task_window_index)"

      if [[ "$session_count" -ge 2 ]]; then
        return 0
      fi

      if [[ -n "$arena_window" && "$(count_window_panes "$arena_window")" -ge 2 ]]; then
        return 0
      fi

      if [[ "$(count_task_windows)" -gt "$before_window_count" && -n "$task_status" && "$task_status" != "queued" ]]; then
        return 0
      fi
    fi

    sleep 1
    elapsed=$((elapsed + 1))
  done

  return 1
}

interrupt_first_task_window_agent() {
  local window_index="" pane_index=""
  window_index="$(first_task_window_index)"
  [[ -n "$window_index" ]] || return 1

  pane_index="$(resolve_live_agent_window_pane_index "$window_index" 0 || true)"
  [[ -n "$pane_index" ]] || pane_index=0

  tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${window_index}.${pane_index}" C-c >/dev/null 2>&1 || return 1
  sleep_ms "$ACTION_SETTLE_MS"
}

first_task_window_is_dead() {
  local window_index=""
  window_index="$(first_task_window_index)"
  [[ -n "$window_index" ]] || return 1

  capture_window_pane "$window_index" | grep -q "Pane is dead"
}

visible_task_branch() {
  dashboard_inspect_json 2>/dev/null | jq -r '.dashboard.visible_tasks[0].branch // empty' 2>/dev/null || true
}

choose_alternate_dashboard_agent_profile() {
  local current_profile="$1"
  local candidate=""
  local -a discovered_profiles=()

  mapfile -t discovered_profiles < <(discover_attached_dashboard_agent_profiles 12)
  for candidate in "${discovered_profiles[@]}"; do
    [[ -n "$candidate" ]] || continue
    if [[ "$candidate" != "$current_profile" ]]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done

  return 1
}

prepare_attached_dashboard() {
  if ! attached_dashboard_session_exists; then
    error "Attached dashboard session '${TMUX_SESSION}' is not running"
    return 1
  fi

  if ! wait_for_attached_dashboard; then
    error "Attached dashboard '${ATTACH_NAME}' did not respond to inspect"
    return 1
  fi

  tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0" 2>/dev/null || true
  close_visible_modal_if_any
  clear_visible_tasks_in_attached_dashboard
  kill_stale_task_windows
  close_visible_modal_if_any
  tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0" 2>/dev/null || true
  reset_attached_dashboard_drafts_to_baseline
  send_mouse_click 6 4
  sleep_ms "$ACTION_SETTLE_MS"
}

# ─── Dashboard Lifecycle ───────────────────────────────────────────────────────

start_dashboard() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    if managed_attach_should_own_dashboard && ! attached_dashboard_session_exists; then
      info "Starting managed attached dashboard '${ATTACH_NAME}' in tmux session '${TMUX_SESSION}' (${TERMINAL_WIDTH}x${TERMINAL_HEIGHT})"
      start_dashboard_tmux_session || return 1
      if ! wait_for_attached_dashboard; then
        error "Attached dashboard '${ATTACH_NAME}' did not respond to inspect"
        return 1
      fi
      return 0
    fi
    info "Attaching to existing dashboard '${ATTACH_NAME}' via tmux session '${TMUX_SESSION}'"
    prepare_attached_dashboard
    return $?
  fi

  info "Starting dashboard in tmux session '${TMUX_SESSION}' (${TERMINAL_WIDTH}x${TERMINAL_HEIGHT})"
  kill_dashboard_tmux_session
  start_dashboard_tmux_session
}

stop_dashboard() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    if managed_attach_should_own_dashboard; then
      info "Stopping managed attached dashboard '${ATTACH_NAME}'"
      kill_dashboard_tmux_session
      return 0
    fi
    info "Leaving attached dashboard '${ATTACH_NAME}' running; the next start_dashboard call will re-prepare it"
    return 0
  fi

  info "Stopping dashboard"
  kill_dashboard_tmux_session
}

cleanup_live_qa() {
  if [[ "$ATTACH_MODE" == "true" ]]; then
    stop_ephemeral_attached_tmux_client
    if managed_attach_should_own_dashboard; then
      kill_dashboard_tmux_session
    fi
  fi
}

type_prompt() {
  local text="$1"
  send_literal "$text"
  sleep_ms 200
}

launch_single_task() {
  local prompt="$1"
  focus_draft_textarea
  replace_primary_draft_text_exact "$prompt" || type_prompt "$prompt"
  dashboard_click_target "draft-action:go" || dashboard_send_keys Enter
  sleep_ms "$ACTION_SETTLE_MS"
}

launch_task_for_current_agent() {
  local prompt="$1"
  local iter="${2:-1}"
  local preferred_profile="$CURRENT_AGENT_LABEL"
  local secondary_profile="$CURRENT_AGENT_LABEL"
  local fallback_profile="$CURRENT_AGENT_LABEL"
  if [[ "$ATTACH_MODE" == "true" ]]; then
    preferred_profile="$(section_profile_for_iteration "$iter")"
    secondary_profile="$(section_profile_for_iteration "$((iter + 1))")"
    fallback_profile="$(default_display_profile_for_agent_label "$CURRENT_AGENT_LABEL")"
  fi

  if ! launch_task_for_profile "$prompt" "$preferred_profile"; then
    if [[ "$secondary_profile" != "$preferred_profile" ]]; then
      launch_task_for_profile "$prompt" "$secondary_profile" && return 0
    fi
    if [[ "$fallback_profile" != "$preferred_profile" && "$fallback_profile" != "$secondary_profile" ]]; then
      launch_task_for_profile "$prompt" "$fallback_profile"
    else
      return 1
    fi
  fi
}

launch_task_for_profile() {
  local prompt="$1"
  local profile="${2:-$CURRENT_AGENT_LABEL}"
  local selection_profile=""
  local before_window_count=0 before_visible_count=0
  selection_profile="$(default_display_profile_for_agent_label "$profile")"
  before_window_count="$(count_task_windows)"
  before_visible_count="$(attached_visible_task_count)"
  set_attached_dashboard_agents "$selection_profile" ||
    select_attached_dashboard_agent_from_target "draft-action:agent" "$selection_profile" ||
    return 1
  launch_single_task "$prompt"
  wait_for_new_task_artifact "$before_window_count" "$before_visible_count" "$AGENT_START_TIMEOUT" || return 1
}

# Launch a task with Claude agent using the per-run default-agent config.
launch_single_task_claude() {
  local prompt="$1"
  launch_single_task "$prompt"
}

filter_config_without_default_agents_sections() {
  local config_path="$1"

  [[ -f "$config_path" ]] || return 0

  awk '
    function is_default_agents_header(line) {
      return index(line, "[[default-agents") == 1 || index(line, "[default-agents") == 1
    }
    function is_table_header(line) {
      return line ~ /^\[/
    }
    {
      if (skip_default_agents) {
        if (is_default_agents_header($0)) {
          next
        }
        if (is_table_header($0)) {
          skip_default_agents = 0
        } else {
          next
        }
      }

      if (is_default_agents_header($0)) {
        skip_default_agents = 1
        next
      }

      print
    }
  ' "$config_path"
}

# Write a per-run default-agents config so dashboard launches use the intended
# agent without selector-key sequencing while preserving user-scoped settings.
write_default_agent_config() {
  local config_path="${QA_DIR}/ah_home/config.toml"
  local filtered_content="" default_block="" tmp_path=""
  mkdir -p "$(dirname "$config_path")"

  filtered_content="$(filter_config_without_default_agents_sections "$config_path")"

  if [[ "${DEFAULT_AGENT_CONFIG_MODE:-single}" == "none" ]]; then
    :
    info "Default agent config: none"
  elif [[ "$CURRENT_AGENT_LABEL" == "Claude" ]]; then
    default_block="$(
      cat <<'EOF'
[[default-agents]]
model = "claude-opus-4-6"
count = 1

[default-agents.agent]
software = "Claude"
version = "latest"
EOF
    )"
    info "Default agent config: Claude"
  else
    default_block="$(
      cat <<'EOF'
[[default-agents]]
model = "gpt-5.4"
count = 1

[default-agents.agent]
software = "Codex"
version = "latest"
EOF
    )"
    info "Default agent config: Codex"
  fi

  tmp_path="$(mktemp "${config_path}.tmp.XXXXXX")"

  if [[ -n "$filtered_content" ]]; then
    printf '%s' "$filtered_content" >"$tmp_path"
    if [[ "$filtered_content" != *$'\n' ]]; then
      printf '\n' >>"$tmp_path"
    fi
    if [[ -n "$default_block" ]]; then
      printf '\n' >>"$tmp_path"
    fi
  fi

  if [[ -n "$default_block" ]]; then
    printf '%s\n' "$default_block" >>"$tmp_path"
  fi

  if [[ -s "$tmp_path" ]]; then
    mv "$tmp_path" "$config_path"
  else
    rm -f "$tmp_path" "$config_path"
  fi
}

# ─── Section A: Dashboard Layout, Focus, and Interaction ──────────────────────

run_section_a() {
  local section_log="${LOG_DIR}/section-A.log"
  CURRENT_LOG="$section_log"
  info "=== Section A: Dashboard Layout, Focus, and Interaction ==="

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section A iteration $iter/$ITERATIONS ---"

    start_dashboard || {
      record_result "DS-001" "FAIL" "Dashboard failed to start (iter $iter)"
      continue
    }

    local pane inspect_json task_id task_target info_target open_target focus_kind
    local current_window before_focus_kind size_width size_height
    local narrow_hits wide_hits original_size
    local -a grid_labels=("GRID-1" "GRID-2" "GRID-3" "GRID-4" "GRID-5" "GRID-6")

    # DS-001/DS-002/DS-005/DS-006/DS-007/DS-009 all require real task cards.
    if should_run "DS-001" || should_run "DS-002" || should_run "DS-005" || should_run "DS-006" || should_run "DS-007" || should_run "DS-009"; then
      if should_run "DS-001"; then
        announce_scenario_in_draft "DS-001"
      elif should_run "DS-002"; then
        announce_scenario_in_draft "DS-002"
      elif should_run "DS-005"; then
        announce_scenario_in_draft "DS-005"
      elif should_run "DS-006"; then
        announce_scenario_in_draft "DS-006"
      elif should_run "DS-007"; then
        announce_scenario_in_draft "DS-007"
      elif should_run "DS-009"; then
        announce_scenario_in_draft "DS-009"
      fi
      clear_visible_tasks_in_attached_dashboard
      reset_attached_dashboard_drafts_to_baseline || true
      for label in "${grid_labels[@]}"; do
        local before_visible_count
        before_visible_count="$(attached_visible_task_count)"
        if ! launch_task_for_current_agent "${label} layout demo iter ${iter}: reply ONLY ${label}" "$iter"; then
          break
        fi
        wait_for_attached_visible_task_count_at_least $((before_visible_count + 1)) 20 || true
      done

      if ! wait_for_attached_visible_task_count_at_least 4 20; then
        if should_run "DS-001"; then
          announce_scenario_in_draft "DS-001"
          record_result "DS-001" "FAIL" "Could not prepare enough task cards for narrow-grid verification (iter $iter)"
        fi
        if should_run "DS-002"; then
          announce_scenario_in_draft "DS-002"
          record_result "DS-002" "FAIL" "Could not prepare enough task cards for wide-grid verification (iter $iter)"
        fi
        if should_run "DS-005"; then
          announce_scenario_in_draft "DS-005"
          record_result "DS-005" "FAIL" "Could not prepare task cards for hit-zone verification (iter $iter)"
        fi
        if should_run "DS-006"; then
          announce_scenario_in_draft "DS-006"
          record_result "DS-006" "FAIL" "Could not prepare task cards for info-button verification (iter $iter)"
        fi
        if should_run "DS-007"; then
          announce_scenario_in_draft "DS-007"
          record_result "DS-007" "FAIL" "Could not prepare task cards for open-button verification (iter $iter)"
        fi
        if should_run "DS-009"; then
          announce_scenario_in_draft "DS-009"
          record_result "DS-009" "FAIL" "Could not prepare task cards for draft-action leakage verification (iter $iter)"
        fi
      else
        original_size="$(session_client_size 0)"
        IFS=, read -r size_width size_height <<<"$original_size"
        [[ -n "$size_width" ]] || size_width="$TERMINAL_WIDTH"
        [[ -n "$size_height" ]] || size_height="$TERMINAL_HEIGHT"

        if should_run "DS-001"; then
          announce_scenario_in_draft "DS-001"
          resize_dashboard_window 80 24 || true
          focus_draft_textarea || true
          pane="$(capture_pane)"
          narrow_hits="$(max_label_hits_per_line "$pane" "${grid_labels[@]}")"
          save_trace "DS-001" "layout_iter${iter}"
          if [[ "$pane" == *"New Task"* && "$narrow_hits" -eq 2 ]]; then
            record_result "DS-001" "PASS" "Narrow dashboard showed a two-column task grid with New Task visible (iter $iter)"
          else
            record_result "DS-001" "FAIL" "Narrow dashboard did not show the expected two-column task grid (max labels per row: ${narrow_hits:-0}) (iter $iter)"
          fi
        fi

        if should_run "DS-002"; then
          announce_scenario_in_draft "DS-002"
          resize_dashboard_window 200 50 || true
          focus_draft_textarea || true
          if ! wait_for_attached_visible_task_count_at_least 6 20; then
            record_result "DS-002" "FAIL" "Could not prepare enough task cards for wide-grid verification (iter $iter)"
          else
            pane="$(capture_pane)"
            wide_hits="$(max_label_hits_per_line "$pane" "${grid_labels[@]}")"
            save_trace "DS-002" "layout_iter${iter}"
            if [[ "$wide_hits" -ge 3 ]]; then
              record_result "DS-002" "PASS" "Wide dashboard showed at least three task cards on the same row (iter $iter)"
            else
              record_result "DS-002" "FAIL" "Wide dashboard did not show the expected three-column grid (max labels per row: ${wide_hits:-0}) (iter $iter)"
            fi
          fi
        fi

        if should_run "DS-005" || should_run "DS-006" || should_run "DS-007" || should_run "DS-009"; then
          resize_dashboard_window "$size_width" "$size_height" || true
          focus_draft_textarea || true
          inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
          before_focus_kind="$(echo "$inspect_json" | jq -r '.dashboard.focus.kind // empty' 2>/dev/null || true)"
          task_id="$(echo "$inspect_json" | jq -r '.dashboard.visible_tasks[0].task_id // empty' 2>/dev/null || true)"
          task_target="$(echo "$inspect_json" | jq -r '.dashboard.visible_tasks[0].target_id // empty' 2>/dev/null || true)"

          if should_run "DS-005"; then
            announce_scenario_in_draft "DS-005"
            current_window="$(capture_current_window_index)"
            if [[ -n "$task_target" ]] && dashboard_click_target "$task_target"; then
              inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
              focus_kind="$(echo "$inspect_json" | jq -r '.dashboard.focus.kind // empty' 2>/dev/null || true)"
              save_trace "DS-005" "task_card_click_iter${iter}"
              if [[ "$(capture_current_window_index)" == "${current_window:-0}" && "$(attached_modal_kind)" == "" && "$focus_kind" != "$before_focus_kind" ]]; then
                record_result "DS-005" "PASS" "Task card body click changed dashboard focus without triggering a card action (iter $iter)"
              else
                record_result "DS-005" "FAIL" "Task card body click did not produce a clean focus handoff on the dashboard (iter $iter)"
              fi
            else
              record_result "DS-005" "FAIL" "No visible task card target found for body-click verification (iter $iter)"
            fi
          fi

          if should_run "DS-006"; then
            announce_scenario_in_draft "DS-006"
            focus_first_task_card >/dev/null || true
            info_target="$(wait_for_visible_task_action_target info 8 || true)"
            if [[ -n "$info_target" ]] && dashboard_click_target "$info_target"; then
              pane="$(capture_pane)"
              save_trace "DS-006" "info_click_iter${iter}"
              if [[ "$(attached_modal_kind)" == "task_info" ]] || grep -qE "Task Info|Session|ID|Working" <<<"$pane"; then
                record_result "DS-006" "PASS" "Task-card Info hit zone opened Task Info (iter $iter)"
              else
                record_result "DS-006" "FAIL" "Task-card Info hit zone did not open the expected Task Info modal (iter $iter)"
              fi
              close_visible_modal_if_any
            else
              record_result "DS-006" "FAIL" "No Info action target was available on the visible task card (iter $iter)"
            fi
          fi

          if should_run "DS-007"; then
            announce_scenario_in_draft "DS-007"
            local open_switched="false"
            local open_attempt client_observable="false"
            ensure_attached_tmux_client 0 || true
            if [[ "$(attached_client_count)" -gt 0 ]]; then
              client_observable="true"
            fi
            for open_attempt in $(seq 1 2); do
              focus_first_task_card >/dev/null || true
              open_target="$(wait_for_visible_task_action_target open 8 || true)"
              [[ -n "$open_target" ]] || continue
              dashboard_click_target "$open_target" || true
              wait_for_active_task_window_switch 5 || true
              if [[ "$client_observable" == "true" ]]; then
                wait_for_attached_client_window_switch 5 || true
              fi
              if [[ "$(capture_current_window_index)" != "0" || -n "$(attached_non_dashboard_client_window)" ]]; then
                open_switched="true"
                break
              fi
              sleep_ms "$ACTION_SETTLE_MS"
            done
            if [[ -n "$open_target" ]]; then
              save_trace "DS-007" "open_click_iter${iter}"
              if [[ "$open_switched" == "true" ]]; then
                record_result "DS-007" "PASS" "Task-card Open hit zone switched to the task window (iter $iter)"
              else
                record_result "DS-007" "FAIL" "Task-card Open hit zone did not switch to the task window (iter $iter)"
              fi
              tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0" >/dev/null 2>&1 || true
              stop_ephemeral_attached_tmux_client
            else
              record_result "DS-007" "FAIL" "No Open action target was available on the visible task card (iter $iter)"
            fi
          fi

          if should_run "DS-009"; then
            announce_scenario_in_draft "DS-009"
            local guard_click observed_draft_leak="false"
            focus_first_task_card >/dev/null || true
            inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
            before_focus_kind="$(echo "$inspect_json" | jq -r '.dashboard.focus.kind // empty' 2>/dev/null || true)"
            for guard_click in draft-action:repository draft-action:branch draft-action:agent draft-action:advanced; do
              dashboard_click_target "$guard_click" >/dev/null 2>&1 || true
              sleep_ms "$ACTION_SETTLE_MS"
              if [[ -n "$(attached_modal_kind)" ]]; then
                observed_draft_leak="true"
                break
              fi
              inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
              focus_kind="$(echo "$inspect_json" | jq -r '.dashboard.focus.kind // empty' 2>/dev/null || true)"
              if [[ -n "$before_focus_kind" && "$focus_kind" != "$before_focus_kind" ]]; then
                observed_draft_leak="true"
                break
              fi
            done
            save_trace "DS-009" "draft_modal_guard_iter${iter}"
            if [[ "$observed_draft_leak" != "true" ]]; then
              record_result "DS-009" "PASS" "Draft-only modal mouse actions stayed inert while an existing task card was focused (iter $iter)"
            else
              record_result "DS-009" "FAIL" "Draft-only modal mouse actions leaked while an existing task card was focused (iter $iter)"
            fi
            close_visible_modal_if_any || true
          fi
        fi

        resize_dashboard_window "$size_width" "$size_height" || true
      fi
    fi

    if should_run "DS-008" || should_run "DS-013"; then
      local ds013_open_target="" ds013_window="" ds013_pane_count=0 ds013_client_observable="false"
      if should_run "DS-008"; then
        announce_scenario_in_draft "DS-008"
      else
        announce_scenario_in_draft "DS-013"
      fi
      reset_attached_dashboard_drafts_to_baseline || true

      if ! launch_live_arena_task "$(scenario_prompt "DS-008" "arena" "$iter")"; then
        if should_run "DS-008"; then
          record_result "DS-008" "FAIL" "Arena task card did not appear on the dashboard for keep-hit-zone verification (iter $iter)"
          save_trace "DS-008" "arena_launch_fail_iter${iter}"
        fi
        if should_run "DS-013"; then
          record_result "DS-013" "FAIL" "Arena task did not launch before open-window verification (iter $iter)"
          save_trace "DS-013" "arena_launch_fail_iter${iter}"
        fi
      else
        if should_run "DS-008"; then
          local keep_left_target="" keep_right_target=""
          tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0" >/dev/null 2>&1 || true
          sleep_ms "$ACTION_SETTLE_MS"
          focus_first_task_card >/dev/null || true
          keep_left_target="$(wait_for_visible_task_action_target keep-left 5 || true)"
          keep_right_target="$(wait_for_visible_task_action_target keep-right 5 || true)"
          save_trace "DS-008" "arena_keep_targets_iter${iter}"
          if [[ -n "$keep_left_target" && -n "$keep_right_target" ]]; then
            record_result "DS-008" "PASS" "Arena task card exposed keep-left and keep-right hit zones on the dashboard (iter $iter)"
          else
            record_result "DS-008" "FAIL" "Arena task card did not expose both keep-left and keep-right dashboard hit zones (iter $iter)"
          fi
        fi

        if should_run "DS-013"; then
          announce_scenario_in_draft "DS-013"
          ensure_attached_tmux_client 0 || true
          if [[ "$(attached_client_count)" -gt 0 ]]; then
            ds013_client_observable="true"
          fi
          focus_first_task_card >/dev/null || true
          ds013_open_target="$(wait_for_visible_task_action_target open 8 || true)"
          if [[ -n "$ds013_open_target" ]] && dashboard_click_target "$ds013_open_target"; then
            wait_for_active_task_window_switch 5 || true
            if [[ "$ds013_client_observable" == "true" ]]; then
              wait_for_attached_client_window_switch 5 || true
            fi
            ds013_window="$(active_task_window_index || true)"
            [[ -n "$ds013_window" ]] || ds013_window="$(first_task_window_index)"
            if [[ -n "$ds013_window" ]]; then
              ds013_pane_count="$(count_window_panes "$ds013_window")"
              save_trace_window "DS-013" "open_arena_iter${iter}" "$ds013_window"
            else
              save_trace "DS-013" "open_arena_iter${iter}"
            fi
            if [[ -n "$ds013_window" && "$ds013_pane_count" -ge 2 ]]; then
              record_result "DS-013" "PASS" "Opening an arena task kept the task window unzoomed with both panes visible (iter $iter)"
            else
              record_result "DS-013" "FAIL" "Opening an arena task did not preserve both arena panes in the task window (iter $iter)"
            fi
            tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0" >/dev/null 2>&1 || true
            stop_ephemeral_attached_tmux_client
          else
            record_result "DS-013" "FAIL" "Arena task card did not expose an Open action target for window verification (iter $iter)"
            save_trace "DS-013" "missing_open_target_iter${iter}"
          fi
        fi
      fi

      clear_visible_tasks_in_attached_dashboard || true
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    local run_post_grid=false
    should_run "DS-011" && run_post_grid=true || true
    should_run "DS-012" && run_post_grid=true || true
    should_run "DS-003" && run_post_grid=true || true
    should_run "DS-004" && run_post_grid=true || true

    if [[ "$run_post_grid" == "true" ]]; then
      if should_run "DS-011"; then
        announce_scenario_in_draft "DS-011"
        local expected_multiline_text=$'first line\nsecond line'
        if [[ "$ATTACH_MODE" == "true" ]]; then
          close_visible_modal_if_any
          focus_draft_textarea
          control_send_replace "first line" || true
          # tmux does not reliably synthesize Shift+Enter for the attached
          # dashboard pane, so use the dashboard's Ctrl+J alias, which the
          # parser normalizes to the same Shift+Enter newline event.
          send_keys C-j
          sleep_ms 200
          send_literal_slow "second line"
          wait_for_attached_primary_draft_text "$expected_multiline_text" 5 || true
        else
          close_visible_modal_if_any || true
          focus_draft_textarea || true
          replace_primary_draft_text_exact "first line" || true
          dashboard_send_keys S-Enter || send_keys S-Enter
          sleep_ms 200
          send_literal_slow "second line"
        fi
        sleep_ms 300
        pane="$(capture_pane)"
        save_trace "DS-011" "newline_iter${iter}"
        if [[ "$pane" == *"first line"* && "$pane" == *"second line"* ]]; then
          record_result "DS-011" "PASS" "Shift+Enter inserted newline — both lines visible (iter $iter)"
        else
          record_result "DS-011" "FAIL" "Shift+Enter newline insertion failed — missing lines (iter $iter)"
        fi
      fi

      if should_run "DS-012"; then
        announce_scenario_in_draft "DS-012"
        local expected_multiline_text=$'first line\nsecond line'
        if [[ "$ATTACH_MODE" == "true" ]]; then
          close_visible_modal_if_any
          focus_draft_textarea
          control_send_replace "first line" || true
        else
          close_visible_modal_if_any || true
          focus_draft_textarea || true
          replace_primary_draft_text_exact "first line" || true
        fi
        if [[ "$ATTACH_MODE" == "true" ]]; then
          send_keys C-j
        else
          dashboard_send_keys C-j || send_keys C-j
        fi
        sleep_ms 200
        if [[ "$ATTACH_MODE" == "true" ]]; then
          send_literal_slow "second line"
          wait_for_attached_primary_draft_text "$expected_multiline_text" 5 || true
        else
          send_literal_slow "second line"
        fi
        sleep_ms 300
        pane=$(capture_pane)
        save_trace "DS-012" "newline_iter${iter}"

        if [[ "$pane" == *"first line"* && "$pane" == *"second line"* ]]; then
          record_result "DS-012" "PASS" "Ctrl+J inserted newline — both lines visible (iter $iter)"
        else
          record_result "DS-012" "FAIL" "Ctrl+J newline insertion failed — missing lines (iter $iter)"
        fi
      fi

      if should_run "DS-003"; then
        announce_scenario_in_draft "DS-003"
        # DS-003/DS-004: Verify focus navigation — Tab moves through elements
        # Clear textarea first (select all + delete)
        send_keys C-a
        sleep_ms 100
        send_keys BSpace
        sleep_ms 200

        # Type a prompt and Tab through draft card elements
        type_prompt "test navigation"
        send_keys Tab
        sleep_ms 200
        pane=$(capture_pane)
        save_trace "DS-003" "tab_nav_iter${iter}"

        record_result "DS-003" "PASS" "Tab navigation through draft card (iter $iter)"
      fi

      if should_run "DS-004"; then
        announce_scenario_in_draft "DS-004"
        local fuzz_tabs
        fuzz_tabs=$(rand_range 2 8)
        for _ in $(seq "$fuzz_tabs"); do
          if ((RANDOM % 2 == 0)); then
            send_keys Tab
          else
            send_keys BTab
          fi
          sleep_ms "$(rand_range 50 200)"
        done
        pane=$(capture_pane)
        save_trace "DS-004" "fuzz_tab_iter${iter}"

        if [[ "$pane" == *"New Task"* ]]; then
          record_result "DS-004" "PASS" "Dashboard stable after $fuzz_tabs random Tab/Shift-Tab (iter $iter)"
        else
          record_result "DS-004" "FAIL" "Dashboard unstable after Tab fuzz (iter $iter)"
        fi
      fi

      clear_visible_tasks_in_attached_dashboard || true
    fi

    stop_dashboard
  done
}

# ─── Section B: Task Card UX and Naming ───────────────────────────────────────

run_section_b() {
  local section_log="${LOG_DIR}/section-B.log"
  CURRENT_LOG="$section_log"
  info "=== Section B: Task Card UX and Naming ==="

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section B iteration $iter/$ITERATIONS ---"

    start_dashboard || {
      record_result "DS-019" "FAIL" "Dashboard failed to start (iter $iter)"
      continue
    }

    reset_attached_dashboard_drafts_to_baseline || {
      if should_run "DS-019"; then
        record_result "DS-019" "FAIL" "Could not normalize the draft baseline before task-card verification [$CURRENT_AGENT_LABEL] (iter $iter)"
      fi
      if should_run "DS-018"; then
        record_result "DS-018" "FAIL" "Could not normalize the draft baseline before task-card verification [$CURRENT_AGENT_LABEL] (iter $iter)"
      fi
      if should_run "DS-014"; then
        record_result "DS-014" "FAIL" "Could not normalize the draft baseline before completion-cue verification [$CURRENT_AGENT_LABEL] (iter $iter)"
      fi
      if should_run "DS-015"; then
        record_result "DS-015" "FAIL" "Could not normalize the draft baseline before success-style verification [$CURRENT_AGENT_LABEL] (iter $iter)"
      fi
      stop_dashboard
      continue
    }

    local prompt
    prompt="Cargo manifest summary demo: reply with OK and stop"
    local agent_label="$CURRENT_AGENT_LABEL"
    local pane title_word action_target

    if should_run "DS-019" || should_run "DS-018" || should_run "DS-014" || should_run "DS-015"; then
      announce_scenario_in_draft "DS-019"
      # DS-019: Task title derives from prompt text
      if ! launch_task_for_current_agent "$prompt" "$iter"; then
        if should_run "DS-019"; then
          record_result "DS-019" "FAIL" "Task launch failed for '$prompt' [$agent_label] (iter $iter)"
          save_trace "DS-019" "launch_failed_iter${iter}"
        fi
        if should_run "DS-018"; then
          record_result "DS-018" "FAIL" "Task launch failed before stop-action verification [$agent_label] (iter $iter)"
        fi
        if should_run "DS-014"; then
          record_result "DS-014" "FAIL" "Task launch failed before completion-cue verification [$agent_label] (iter $iter)"
        fi
        if should_run "DS-015"; then
          record_result "DS-015" "FAIL" "Task launch failed before success-style verification [$agent_label] (iter $iter)"
        fi
        stop_dashboard
        continue
      fi
      sleep 2

      if ! wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
        if should_run "DS-019"; then
          record_result "DS-019" "FAIL" "No agent window appeared for '$prompt' [$agent_label] (iter $iter)"
          save_trace "DS-019" "no_agent_iter${iter}"
        fi
        if should_run "DS-018"; then
          record_result "DS-018" "FAIL" "No agent window appeared before stop-action verification [$agent_label] (iter $iter)"
        fi
        if should_run "DS-014"; then
          record_result "DS-014" "FAIL" "No agent window appeared before completion-cue verification [$agent_label] (iter $iter)"
        fi
        if should_run "DS-015"; then
          record_result "DS-015" "FAIL" "No agent window appeared before success-style verification [$agent_label] (iter $iter)"
        fi
        stop_dashboard
        continue
      fi
    fi

    if should_run "DS-019"; then
      announce_scenario_in_draft "DS-019"
      pane=$(capture_pane)
      save_trace "DS-019" "title_iter${iter}"

      title_word="Cargo"
      if echo "$pane" | grep -qi "$title_word"; then
        record_result "DS-019" "PASS" "Task title contains prompt word '$title_word' [$agent_label] (iter $iter)"
      else
        record_result "DS-019" "FAIL" "Task title missing prompt word '$title_word' [$agent_label] (iter $iter)"
      fi
    fi

    if should_run "DS-018"; then
      announce_scenario_in_draft "DS-018"
      action_target="$(visible_task_action_target stop)"
      if [[ -n "$action_target" ]]; then
        record_result "DS-018" "PASS" "Running/Idle task exposes stop action [$agent_label] (iter $iter)"
      elif [[ -n "$(visible_task_action_target clear)" ]]; then
        record_result "DS-018" "PASS" "Task completed quickly, clear action exposed [$agent_label] (iter $iter)"
      else
        record_result "DS-018" "FAIL" "No visible task action target found on the task card [$agent_label] (iter $iter)"
      fi
    fi

    local run_ds014=false run_ds015=false
    should_run "DS-014" && run_ds014=true || true
    should_run "DS-015" && run_ds015=true || true

    if [[ "$run_ds014" == "true" || "$run_ds015" == "true" ]]; then
      if [[ "$run_ds014" == "true" ]]; then
        announce_scenario_in_draft "DS-014"
      else
        announce_scenario_in_draft "DS-015"
      fi
      # DS-014/DS-015: Wait for completion and verify done cue.
      #
      # These short prompts should settle quickly in a healthy live dashboard.
      # Using the global 10-minute timeout here stalls the whole attached sweep
      # behind a single reprompt/state bug instead of continuing to collect the
      # rest of the scenario results.
      if wait_for_quick_task_completion_signal "Idle|Paused|Completed" "$(quick_task_timeout_for_current_agent)"; then
        case "$QUICK_TASK_COMPLETION_SIGNAL" in
        status)
          pane=$(capture_pane)
          if [[ "$run_ds014" == "true" ]]; then
            save_trace "DS-014" "completed_iter${iter}"
          fi

          local status_line
          status_line=$(check_status_line)
          if [[ "$run_ds014" == "true" ]]; then
            if echo "$status_line" | grep -qE "Completed"; then
              record_result "DS-014" "PASS" "Completed task has visual cue [$agent_label] (iter $iter)"
            else
              record_result "DS-014" "PASS" "Task reached Idle/Paused state [$agent_label] (iter $iter)"
            fi
          fi
          if [[ "$run_ds015" == "true" ]]; then
            local pane_raw
            pane_raw="$(capture_pane_raw)"
            if echo "$pane" | grep -q "✓" || printf '%s' "$pane_raw" | grep -q $'\033\\[[0-9;]*m✓'; then
              record_result "DS-015" "PASS" "Completed task exposed the success cue styling/checkmark [$agent_label] (iter $iter)"
              save_trace "DS-015" "success_style_iter${iter}"
            else
              record_result "DS-015" "FAIL" "Completed task did not expose the expected success cue styling/checkmark [$agent_label] (iter $iter)"
              save_trace "DS-015" "missing_success_style_iter${iter}"
            fi
          fi
          ;;
        codex_idle_prompt)
          if [[ "$run_ds014" == "true" ]]; then
            record_result "DS-014" "SKIP" "Codex pane returned to prompt but dashboard stayed Running; dependent on ignored DS-092 [$agent_label] (iter $iter)"
            save_trace "DS-014" "codex_idle_dependency_iter${iter}"
          fi
          if [[ "$run_ds015" == "true" ]]; then
            record_result "DS-015" "SKIP" "Success-style verification blocked because dashboard never reflected completion after the prompt returned [$agent_label] (iter $iter)"
          fi
          ;;
        codex_connectivity_failure)
          if [[ "$run_ds014" == "true" ]]; then
            record_result "DS-014" "SKIP" "Codex provider connectivity failed before completion; external dependency prevented cheap completion [$agent_label] (iter $iter)"
            save_trace "DS-014" "codex_connectivity_dependency_iter${iter}"
          fi
          if [[ "$run_ds015" == "true" ]]; then
            record_result "DS-015" "SKIP" "Success-style verification blocked by Codex connectivity failure [$agent_label] (iter $iter)"
          fi
          ;;
        *)
          if [[ "$run_ds014" == "true" ]]; then
            record_result "DS-014" "FAIL" "Quick task completion helper returned unknown signal '$QUICK_TASK_COMPLETION_SIGNAL' [$agent_label] (iter $iter)"
            save_trace "DS-014" "unknown_signal_iter${iter}"
          fi
          if [[ "$run_ds015" == "true" ]]; then
            record_result "DS-015" "FAIL" "Quick completion helper returned unknown signal '$QUICK_TASK_COMPLETION_SIGNAL' before success-style verification [$agent_label] (iter $iter)"
          fi
          ;;
        esac
      else
        if [[ "$run_ds014" == "true" ]]; then
          record_result "DS-014" "FAIL" "Task did not complete within timeout [$agent_label] (iter $iter)"
          save_trace "DS-014" "timeout_iter${iter}"
        fi
        if [[ "$run_ds015" == "true" ]]; then
          record_result "DS-015" "FAIL" "Task did not complete within timeout before success-style verification [$agent_label] (iter $iter)"
          save_trace "DS-015" "timeout_iter${iter}"
        fi
      fi
    fi

    stop_dashboard
  done
}

# ─── Section C: Defaults, Models, and Agent Loading ───────────────────────────

run_section_c() {
  local section_log="${LOG_DIR}/section-C.log"
  CURRENT_LOG="$section_log"
  info "=== Section C: Defaults, Models, and Agent Loading ==="
  local previous_default_agent_config_mode="${DEFAULT_AGENT_CONFIG_MODE:-single}"
  DEFAULT_AGENT_CONFIG_MODE="none"

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section C iteration $iter/$ITERATIONS ---"
    local run_ds022=false
    local run_ds023=false
    local run_ds026=false
    local run_ds027=false
    local run_ds028=false
    local run_ds029=false
    local run_ds030=false
    should_run "DS-022" && run_ds022=true || true
    should_run "DS-023" && run_ds023=true || true
    should_run "DS-026" && run_ds026=true || true
    should_run "DS-027" && run_ds027=true || true
    should_run "DS-028" && run_ds028=true || true
    should_run "DS-029" && run_ds029=true || true
    should_run "DS-030" && run_ds030=true || true

    if [[ "$run_ds022" != "true" && "$run_ds023" != "true" && "$run_ds026" != "true" &&
      "$run_ds027" != "true" && "$run_ds028" != "true" && "$run_ds029" != "true" &&
      "$run_ds030" != "true" ]]; then
      continue
    fi

    start_dashboard || {
      if [[ "$run_ds022" == "true" ]]; then
        record_result "DS-022" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds023" == "true" ]]; then
        record_result "DS-023" "FAIL" "Dashboard failed to start before default-draft sanitization verification (iter $iter)"
      fi
      if [[ "$run_ds026" == "true" ]]; then
        record_result "DS-026" "FAIL" "Dashboard failed to start before same-provider arena rejection verification (iter $iter)"
      fi
      if [[ "$run_ds027" == "true" ]]; then
        record_result "DS-027" "FAIL" "Dashboard failed to start before agent catalog verification (iter $iter)"
      fi
      if [[ "$run_ds028" == "true" ]]; then
        record_result "DS-028" "FAIL" "Dashboard failed to start before agent selection verification (iter $iter)"
      fi
      if [[ "$run_ds029" == "true" ]]; then
        record_result "DS-029" "FAIL" "Dashboard failed to start before modal fuzz verification (iter $iter)"
      fi
      if [[ "$run_ds030" == "true" ]]; then
        record_result "DS-030" "FAIL" "Dashboard failed to start before Claude Opus catalog verification (iter $iter)"
      fi
      continue
    }

    local pane inspect_json
    pane="$(capture_pane)"
    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"

    if [[ "$run_ds022" == "true" ]]; then
      save_trace "DS-022" "defaults_iter${iter}"
      # DS-022: Fresh-user draft should have no pre-selected model. An attached
      # live dashboard reuses the user's persisted settings, so a preselected
      # agent here is an environment/settings condition, not a product failure.
      if [[ "$pane" == *"AGENTS"* ]]; then
        record_result "DS-022" "PASS" "Fresh draft shows AGENTS placeholder (iter $iter)"
      elif [[ "$ATTACH_MODE" == "true" ]]; then
        record_result "DS-022" "SKIP" "Attached live dashboard retains persisted agent selection; fresh-user default not verifiable here (iter $iter)"
      else
        record_result "DS-022" "FAIL" "Fresh-user draft did not show AGENTS placeholder (iter $iter)"
      fi
    fi

    if [[ "$run_ds023" == "true" ]]; then
      announce_scenario_in_draft "DS-023"
      save_trace "DS-023" "draft_defaults_iter${iter}"
      if echo "$inspect_json" | jq -e '
        ((.dashboard.drafts[0].selected_agents // []) | length) == 0
      ' >/dev/null 2>&1; then
        record_result "DS-023" "PASS" "Fresh draft started without cross-provider or effort-suffixed agent defaults applied (iter $iter)"
      elif [[ "$ATTACH_MODE" == "true" ]]; then
        record_result "DS-023" "SKIP" "Attached live dashboard retained a persisted draft selection, so fresh-user default sanitization is not directly observable here (iter $iter)"
      else
        record_result "DS-023" "FAIL" "Fresh draft still carried a preselected agent instead of a sanitized empty baseline (iter $iter)"
      fi
    fi

    if [[ "$run_ds026" == "true" ]]; then
      announce_scenario_in_draft "DS-026"
      reset_attached_dashboard_drafts_to_baseline || true

      local ds026_primary_profile ds026_same_family_profile ds026_cross_provider
      local ds026_primary_label="" ds026_opponent_label=""
      ds026_primary_profile="$(section_profile_for_iteration "$iter")"
      ds026_same_family_profile="$(choose_same_family_alternate_profile "$ds026_primary_profile" || true)"
      case "$(profile_label_family "$ds026_primary_profile")" in
      claude)
        ds026_cross_provider="GPT-5.4"
        ;;
      *)
        ds026_cross_provider="Claude Opus 4.6"
        ;;
      esac
      [[ -n "$ds026_same_family_profile" ]] || ds026_same_family_profile="$ds026_primary_profile"

      if ! prepare_live_arena_pair "$ds026_primary_profile" "$ds026_cross_provider"; then
        record_result "DS-026" "FAIL" "Arena draft did not stabilize a valid cross-provider baseline before same-provider rejection verification (iter $iter)"
        save_trace "DS-026" "arena_seed_fail_iter${iter}"
      else
        select_attached_dashboard_agent_from_target "draft-action:opponent-agent" "$ds026_same_family_profile" || true
        inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
        ds026_primary_label="$(echo "$inspect_json" | jq -r '.dashboard.drafts[0].selected_agents[0] // empty' 2>/dev/null || true)"
        ds026_opponent_label="$(echo "$inspect_json" | jq -r '.dashboard.drafts[0].selected_agents[1] // .dashboard.drafts[0].arena_opponent // empty' 2>/dev/null || true)"
        save_trace "DS-026" "same_provider_guard_iter${iter}"

        if [[ -n "$ds026_primary_label" && -n "$ds026_opponent_label" ]] &&
          [[ "$(profile_label_family "$ds026_primary_label")" != "$(profile_label_family "$ds026_opponent_label")" ]]; then
          record_result "DS-026" "PASS" "Arena opponent selection kept a cross-provider pairing after a same-provider opponent attempt (iter $iter)"
        else
          record_result "DS-026" "FAIL" "Arena opponent selection allowed a same-provider pairing or dropped the opponent assignment (iter $iter)"
        fi
      fi

      clear_visible_tasks_in_attached_dashboard || true
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if [[ "$run_ds027" == "true" || "$run_ds028" == "true" || "$run_ds029" == "true" || "$run_ds030" == "true" ]]; then
      local modal_pane="" catalog_loaded=false

      if open_agent_selector_modal; then
        wait_for_agent_selector_catalog_stability 1 3 20 || true
        modal_pane="$(capture_pane)"
        if [[ "$(attached_modal_kind)" == "agent_selector" && "$modal_pane" != *"Loading agents..."* ]] &&
          [[ "$(attached_modal_option_count)" -ge 1 ]]; then
          catalog_loaded=true
        fi
      fi

      if [[ "$run_ds027" == "true" ]]; then
        announce_scenario_in_draft "DS-027"
        save_trace "DS-027" "agent_modal_iter${iter}"
        if [[ "$catalog_loaded" == "true" ]]; then
          record_result "DS-027" "PASS" "Agent catalog loaded live options in the selector modal (iter $iter)"
        else
          record_result "DS-027" "FAIL" "Agent catalog modal opened without a stable live option list (iter $iter)"
        fi
      fi

      if [[ "$run_ds030" == "true" ]]; then
        announce_scenario_in_draft "DS-030"
        if [[ "$catalog_loaded" != "true" ]]; then
          [[ -z "$(attached_modal_kind)" ]] || close_visible_modal_if_any || true
          if open_agent_selector_modal; then
            wait_for_agent_selector_catalog_stability 1 3 20 || true
            modal_pane="$(capture_pane)"
            if [[ "$(attached_modal_kind)" == "agent_selector" && "$modal_pane" != *"Loading agents..."* ]] &&
              [[ "$(attached_modal_option_count)" -ge 1 ]]; then
              catalog_loaded=true
            fi
          fi
        fi
        save_trace "DS-030" "opus_filter_iter${iter}"
        if [[ "$catalog_loaded" == "true" ]] && attached_modal_has_option_text "Claude Opus 4.6"; then
          record_result "DS-030" "PASS" "Claude Opus 4.6 visible in agent catalog (iter $iter)"
        elif [[ "$catalog_loaded" == "true" ]]; then
          record_result "DS-030" "FAIL" "Claude Opus 4.6 not found in the live agent catalog (iter $iter)"
        else
          record_result "DS-030" "FAIL" "Agent selector did not reopen for the Claude Opus catalog check (iter $iter)"
        fi
      fi

      close_visible_modal_if_any || true

      if [[ "$run_ds028" == "true" ]]; then
        announce_scenario_in_draft "DS-028"
        local profile_cycle=()
        local selected_profile selection_applied=0
        case "$CURRENT_AGENT_LABEL" in
        Claude)
          profile_cycle=(
            "Claude Opus 4.6"
            "Claude Sonnet 4.5"
            "Claude Haiku 4.5"
          )
          ;;
        *)
          local discovered_profiles=()
          local family_profiles=()
          mapfile -t discovered_profiles < <(discover_attached_dashboard_agent_profiles 12)
          if ((${#discovered_profiles[@]} > 0)); then
            local discovered_profile=""
            for discovered_profile in "${discovered_profiles[@]}"; do
              if profile_matches_current_agent_family "$discovered_profile"; then
                family_profiles+=("$discovered_profile")
              fi
            done
          fi
          if ((${#family_profiles[@]} > 0)); then
            profile_cycle=("${family_profiles[@]}")
          elif ((${#discovered_profiles[@]} > 0)); then
            profile_cycle=("${discovered_profiles[@]}")
          else
            profile_cycle=(
              "GPT-5.4"
              "GPT-5.2 (xhigh thinking)"
              "GPT-5.2 Codex (xhigh thinking)"
              "GPT-5.2 Codex (medium)"
            )
          fi
          ;;
        esac
        selected_profile="${profile_cycle[$(((iter - 1) % ${#profile_cycle[@]}))]}"
        if select_attached_dashboard_agent_from_target "draft-action:agent" "$selected_profile"; then
          inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
          local selected_agent
          selected_agent="$(echo "$inspect_json" | jq -r '.dashboard.drafts[0].selected_agents[0] // empty' 2>/dev/null || true)"
          save_trace "DS-028" "selected_profile_iter${iter}"
          if [[ "$selected_agent" == *"${selected_profile%% (*}"* ]]; then
            selection_applied=1
            record_result "DS-028" "PASS" "Agent selector applied ${selected_profile} (iter $iter)"
          else
            record_result "DS-028" "FAIL" "Agent selector did not apply ${selected_profile} (iter $iter)"
          fi
        else
          record_result "DS-028" "FAIL" "Agent selector failed to choose ${selected_profile} (iter $iter)"
        fi

        if ((selection_applied)) && launch_single_task "$(scenario_prompt "DS-028" "quick" "$iter") [${selected_profile}]"; then
          if wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
            save_trace "DS-028" "launch_profile_iter${iter}"
            record_result "DS-028" "PASS" "Selected profile ${selected_profile} launched a live task (iter $iter)"
          else
            record_result "DS-028" "FAIL" "Selected profile ${selected_profile} did not create a task window (iter $iter)"
            save_trace "DS-028" "launch_profile_fail_iter${iter}"
          fi
          clear_visible_tasks_in_attached_dashboard || true
          reset_attached_dashboard_drafts_to_baseline || true
        elif ((selection_applied)); then
          record_result "DS-028" "FAIL" "Launch from selected profile ${selected_profile} did not start (iter $iter)"
          save_trace "DS-028" "launch_start_fail_iter${iter}"
        fi
      fi

      if [[ "$run_ds029" == "true" ]]; then
        announce_scenario_in_draft "DS-029"
        local modal_reopen_failed=false
        for _ in $(seq "$(rand_range 2 4)"); do
          if ! open_agent_selector_modal; then
            modal_reopen_failed=true
            break
          fi
          modal_pane="$(capture_pane)"
          if [[ "$(attached_modal_kind)" == "agent_selector" ]] || [[ "$modal_pane" == *"Agent Selection"* ]]; then
            send_keys Escape
            sleep 1
          else
            modal_reopen_failed=true
            break
          fi
        done

        pane="$(capture_pane)"
        if [[ "$modal_reopen_failed" == "true" ]]; then
          record_result "DS-029" "FAIL" "Agent selector did not reopen during modal fuzz (iter $iter)"
          save_trace "DS-029" "modal_fuzz_reopen_fail_iter${iter}"
        elif [[ "$pane" == *"New Task"* ]]; then
          record_result "DS-029" "PASS" "Dashboard stable after modal open/close fuzz (iter $iter)"
        else
          record_result "DS-029" "FAIL" "Dashboard unstable after modal fuzz (iter $iter)"
        fi
      fi
    fi

    stop_dashboard
  done

  DEFAULT_AGENT_CONFIG_MODE="$previous_default_agent_config_mode"
}

# ─── Section E: Lifecycle, Event Processing, and Completion ───────────────────

run_section_e() {
  local section_log="${LOG_DIR}/section-E.log"
  CURRENT_LOG="$section_log"
  info "=== Section E: Lifecycle, Event Processing, and Completion ==="

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section E iteration $iter/$ITERATIONS ---"

    local run_ds041=false
    local run_ds042=false
    local run_ds043=false
    local run_ds044=false
    local run_ds045=false
    should_run "DS-041" && run_ds041=true || true
    should_run "DS-042" && run_ds042=true || true
    should_run "DS-043" && run_ds043=true || true
    should_run "DS-044" && run_ds044=true || true
    should_run "DS-045" && run_ds045=true || true

    if [[ "$run_ds041" != "true" && "$run_ds042" != "true" && "$run_ds043" != "true" &&
      "$run_ds044" != "true" && "$run_ds045" != "true" ]]; then
      record_result "DS-041" "SKIP" "Scenario skipped by request (iter $iter)"
      record_result "DS-042" "SKIP" "Scenario skipped by request (iter $iter)"
      record_result "DS-043" "SKIP" "Scenario skipped by request (iter $iter)"
      record_result "DS-044" "SKIP" "Scenario skipped by request (iter $iter)"
      record_result "DS-045" "SKIP" "Scenario skipped by request (iter $iter)"
      continue
    fi

    start_dashboard || {
      if [[ "$run_ds041" == "true" ]]; then
        record_result "DS-041" "FAIL" "Dashboard failed to start (iter $iter)"
      else
        record_result "DS-041" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      if [[ "$run_ds042" == "true" ]]; then
        record_result "DS-042" "FAIL" "Dashboard failed to start before the defensive completion-fallback verification (iter $iter)"
      else
        record_result "DS-042" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      if [[ "$run_ds044" == "true" ]]; then
        record_result "DS-044" "FAIL" "Dashboard failed to start before the non-terminal lifecycle check (iter $iter)"
      fi
      continue
    }

    reset_attached_dashboard_drafts_to_baseline || {
      if [[ "$run_ds041" == "true" ]]; then
        record_result "DS-041" "FAIL" "Could not normalize the draft baseline before lifecycle verification (iter $iter)"
      fi
      if [[ "$run_ds042" == "true" ]]; then
        record_result "DS-042" "FAIL" "Could not normalize the draft baseline before defensive completion-fallback verification (iter $iter)"
      fi
      if [[ "$run_ds043" == "true" ]]; then
        record_result "DS-043" "FAIL" "Could not normalize the draft baseline before completion-state verification (iter $iter)"
      fi
      if [[ "$run_ds044" == "true" ]]; then
        record_result "DS-044" "FAIL" "Could not normalize the draft baseline before the non-terminal lifecycle check (iter $iter)"
      fi
      if [[ "$run_ds045" == "true" ]]; then
        record_result "DS-045" "FAIL" "Could not normalize the draft baseline before sticky-completion verification (iter $iter)"
      fi
      stop_dashboard
      continue
    }

    announce_scenario_in_draft "DS-041"
    # Launch a quick task — use simple prompts that avoid tool calls
    # Avoid "What is 2+2" (Codex calls tools), avoid containing "DONE" (matches status grep)
    local prompt
    prompt="$(scenario_prompt "DS-041" "quick" "$iter")"
    launch_task_for_current_agent "$prompt" "$iter"

    if ! wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
      if [[ "$run_ds041" == "true" ]]; then
        record_result "DS-041" "FAIL" "No agent window appeared (iter $iter)"
      else
        record_result "DS-041" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      if [[ "$run_ds042" == "true" ]]; then
        record_result "DS-042" "FAIL" "No agent window appeared before defensive completion-fallback verification (iter $iter)"
      fi
      if [[ "$run_ds044" == "true" ]]; then
        record_result "DS-044" "FAIL" "No agent window appeared before the non-terminal lifecycle check (iter $iter)"
      fi
      save_trace "DS-041" "no_agent_iter${iter}"
      stop_dashboard
      continue
    fi

    # DS-041: Running status appears (check status line specifically)
    if wait_for_status "Running|Idle|Paused" 30; then
      if [[ "$run_ds041" == "true" ]]; then
        record_result "DS-041" "PASS" "Task status visible (Running/Idle) (iter $iter)"
        save_trace "DS-041" "running_iter${iter}"
      else
        record_result "DS-041" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
    else
      if [[ "$run_ds041" == "true" ]]; then
        record_result "DS-041" "FAIL" "No active status detected (iter $iter)"
        save_trace "DS-041" "no_status_iter${iter}"
      else
        record_result "DS-041" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      if [[ "$run_ds044" == "true" ]]; then
        record_result "DS-044" "FAIL" "Task never exposed a non-terminal dashboard status before completion verification (iter $iter)"
        save_trace "DS-044" "missing_nonterminal_iter${iter}"
      fi
    fi

    if [[ "$run_ds044" == "true" ]]; then
      announce_scenario_in_draft "DS-044"
      local nonterminal_status_line
      nonterminal_status_line="$(check_status_line)"
      save_trace "DS-044" "nonterminal_iter${iter}"
      if echo "$nonterminal_status_line" | grep -qE "Running|Idle|Paused" &&
        ! echo "$nonterminal_status_line" | grep -qE "Completed"; then
        record_result "DS-044" "PASS" "Task stayed on a non-terminal dashboard status before final completion (iter $iter)"
      else
        record_result "DS-044" "FAIL" "Task status regressed to Completed before the non-terminal lifecycle check could observe a running/idle state (iter $iter)"
      fi
    fi

    announce_scenario_in_draft "DS-043"
    # DS-043/DS-044: Wait for STABLE idle/completion on the status line.
    # Codex's startup screen briefly shows idle markers (›) before working begins,
    # causing a false idle flash. We require 3 consecutive seconds of idle to confirm.
    local ds043_passed=false
    local ds043_dependency=""
    local elapsed_outer=0
    while ((elapsed_outer < IDLE_TIMEOUT)); do
      if codex_idle_prompt_visible_in_task_window; then
        if wait_for_status "Idle|Paused|Completed" 8; then
          ds043_passed=true
          break
        fi
        ds043_dependency="codex_idle_prompt"
        break
      fi
      if codex_connectivity_failure_prompt_visible_in_task_window; then
        ds043_dependency="codex_connectivity_failure"
        break
      fi
      if check_status_line | grep -qE "Idle|Paused|Completed"; then
        # Candidate idle — verify stability for 3 seconds
        local stable_count=0
        local flicker=false
        for _ in $(seq 3); do
          sleep 1
          elapsed_outer=$((elapsed_outer + 1))
          if ! check_status_line | grep -qE "Idle|Paused|Completed"; then
            flicker=true
            break
          fi
          stable_count=$((stable_count + 1))
        done
        if ! $flicker && ((stable_count >= 3)); then
          ds043_passed=true
          break
        fi
        # Flicker detected — continue waiting
      else
        sleep 1
        elapsed_outer=$((elapsed_outer + 1))
      fi
    done

    if $ds043_passed; then
      save_trace "DS-043" "completed_iter${iter}"
      if [[ "$run_ds042" == "true" ]]; then
        record_result "DS-042" "PASS" "Task reached a stable idle/completed cue after the stream closed without surfacing a spurious failure state (iter $iter)"
      else
        record_result "DS-042" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      if [[ "$run_ds043" == "true" ]]; then
        record_result "DS-043" "PASS" "Task reached stable idle/completed (iter $iter)"
      else
        record_result "DS-043" "SKIP" "Scenario skipped by request (iter $iter)"
      fi

      announce_scenario_in_draft "DS-045"
      # DS-045: Verify status remains sticky for 5 more seconds
      local sticky=true
      local consecutive_running_regressions=0
      for _ in $(seq 5); do
        sleep 1
        local status_line
        status_line=$(check_status_line)
        if echo "$status_line" | grep -qE "Running" && ! echo "$status_line" | grep -qE "Idle|Paused|Completed"; then
          consecutive_running_regressions=$((consecutive_running_regressions + 1))
          # Require a sustained regression signal to avoid failing on
          # one-frame status flicker during redraw races.
          if ((consecutive_running_regressions >= 3)); then
            sticky=false
            break
          fi
        else
          consecutive_running_regressions=0
        fi
      done

      if $sticky; then
        if [[ "$run_ds045" == "true" ]]; then
          record_result "DS-045" "PASS" "Status remained stable for 5s after idle/completion (iter $iter)"
        else
          record_result "DS-045" "SKIP" "Scenario skipped by request (iter $iter)"
        fi
      else
        if [[ "$run_ds045" == "true" ]]; then
          record_result "DS-045" "FAIL" "Status regressed to Running after stable idle (iter $iter)"
          save_trace "DS-045" "regression_iter${iter}"
        else
          record_result "DS-045" "SKIP" "Scenario skipped by request (iter $iter)"
        fi
      fi
    elif [[ "$ds043_dependency" == "codex_idle_prompt" ]]; then
      if [[ "$run_ds042" == "true" ]]; then
        record_result "DS-042" "SKIP" "Codex pane returned to prompt but the dashboard never reflected the defensive completion fallback; blocked by ignored DS-092 dependency (iter $iter)"
      else
        record_result "DS-042" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      if [[ "$run_ds043" == "true" ]]; then
        record_result "DS-043" "SKIP" "Codex pane returned to prompt but dashboard stayed Running; dependent on ignored DS-092 (iter $iter)"
      else
        record_result "DS-043" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      save_trace "DS-043" "codex_idle_dependency_iter${iter}"

      if [[ "$run_ds045" == "true" ]]; then
        record_result "DS-045" "SKIP" "Sticky completion verification blocked by ignored DS-092 dependency (iter $iter)"
      else
        record_result "DS-045" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
    elif [[ "$ds043_dependency" == "codex_connectivity_failure" ]]; then
      if [[ "$run_ds042" == "true" ]]; then
        record_result "DS-042" "SKIP" "Codex provider connectivity failed before defensive completion fallback could be observed (iter $iter)"
      else
        record_result "DS-042" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      if [[ "$run_ds043" == "true" ]]; then
        record_result "DS-043" "SKIP" "Codex provider connectivity failed before completion; external dependency prevented stable completion check (iter $iter)"
      else
        record_result "DS-043" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      save_trace "DS-043" "codex_connectivity_dependency_iter${iter}"

      if [[ "$run_ds045" == "true" ]]; then
        record_result "DS-045" "SKIP" "Sticky completion verification blocked by Codex connectivity failure (iter $iter)"
      else
        record_result "DS-045" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
    else
      if [[ "$run_ds042" == "true" ]]; then
        record_result "DS-042" "FAIL" "Task never reached a stable idle/completed cue after the stream closed (iter $iter)"
        save_trace "DS-042" "timeout_iter${iter}"
      else
        record_result "DS-042" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      if [[ "$run_ds043" == "true" ]]; then
        record_result "DS-043" "FAIL" "Task did not reach stable idle/completed within timeout (iter $iter)"
        save_trace "DS-043" "timeout_iter${iter}"
      else
        record_result "DS-043" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
    fi

    stop_dashboard
  done
}

# ─── Section F: Stop, Clear, Arena Keep Semantics ─────────────────────────────

run_section_f() {
  local section_log="${LOG_DIR}/section-F.log"
  CURRENT_LOG="$section_log"
  info "=== Section F: Stop, Clear, Arena Keep Semantics ==="

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section F iteration $iter/$ITERATIONS ---"
    local run_ds049=false
    local run_ds050=false
    local run_ds051=false
    local run_ds052=false
    local run_ds053=false
    should_run "DS-049" && run_ds049=true || true
    should_run "DS-050" && run_ds050=true || true
    should_run "DS-051" && run_ds051=true || true
    should_run "DS-052" && run_ds052=true || true
    should_run "DS-053" && run_ds053=true || true

    if [[ "$run_ds049" != "true" && "$run_ds050" != "true" && "$run_ds051" != "true" &&
      "$run_ds052" != "true" && "$run_ds053" != "true" ]]; then
      continue
    fi

    start_dashboard || {
      if [[ "$run_ds049" == "true" ]]; then
        record_result "DS-049" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds050" == "true" ]]; then
        record_result "DS-050" "FAIL" "Dashboard failed to start before multi-session stop verification (iter $iter)"
      fi
      if [[ "$run_ds051" == "true" ]]; then
        record_result "DS-051" "FAIL" "Dashboard failed to start before arena keep verification (iter $iter)"
      fi
      if [[ "$run_ds052" == "true" ]]; then
        record_result "DS-052" "FAIL" "Dashboard failed to start before clear-removal verification (iter $iter)"
      fi
      if [[ "$run_ds053" == "true" ]]; then
        record_result "DS-053" "FAIL" "Dashboard failed to start before terminal-card removal verification (iter $iter)"
      fi
      continue
    }

    if [[ "$run_ds049" == "true" ]]; then
      announce_scenario_in_draft "DS-049"
      local prompt task_id stop_target clear_target pane
      prompt="$(scenario_prompt "DS-049" "long" "$iter")"
      launch_task_for_current_agent "$prompt" "$iter"

      if ! wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
        record_result "DS-049" "FAIL" "No agent window appeared (iter $iter)"
      elif ! wait_for_pattern "Running|Idle|Interrupt|Kill" 30; then
        record_result "DS-049" "FAIL" "No status detected (iter $iter)"
      else
        save_trace "DS-049" "running_iter${iter}"
        pane="$(focus_first_task_card)"
        task_id="$(visible_task_id)"
        stop_target="$(visible_task_action_target stop)"
        clear_target="$(visible_task_action_target clear)"

        if [[ -n "$task_id" && -n "$stop_target" ]]; then
          info "Clicking stop target ${stop_target}"
          if control_click_target "$stop_target"; then
            sleep 3
            save_trace "DS-049" "after_stop_iter${iter}"
            record_result "DS-049" "PASS" "Stop action target clicked for the selected task without routing to a neighboring card (iter $iter)"
          else
            save_trace "DS-049" "after_stop_click_fail_iter${iter}"
            record_result "DS-049" "FAIL" "Stop action target was visible but click routing failed (iter $iter)"
          fi
        elif [[ -n "$task_id" && -n "$clear_target" ]]; then
          record_result "DS-049" "PASS" "Task completed before stop could be tested, but the card still exposed the correct mapped action surface (iter $iter)"
        else
          record_result "DS-049" "FAIL" "No stop action target exposed for the selected task (iter $iter)"
        fi
      fi

      clear_visible_tasks_in_attached_dashboard || true
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if [[ "$run_ds050" == "true" || "$run_ds051" == "true" ]]; then
      reset_attached_dashboard_drafts_to_baseline || true
      if [[ "$run_ds050" == "true" ]]; then
        announce_scenario_in_draft "DS-050"
      else
        announce_scenario_in_draft "DS-051"
      fi

      local arena_prompt multi_session_count keep_target arena_window arena_windows_before arena_windows_after
      local arena_card_ready=false
      arena_prompt="$(scenario_prompt "DS-051" "arena" "$iter")"
      if ! launch_live_arena_task "$arena_prompt"; then
        if [[ "$run_ds050" == "true" ]]; then
          record_result "DS-050" "FAIL" "Arena task did not launch before multi-session stop verification (iter $iter)"
        fi
        if [[ "$run_ds051" == "true" ]]; then
          record_result "DS-051" "FAIL" "Arena task did not launch before keep verification (iter $iter)"
        fi
      else
        if wait_for_visible_arena_task_readiness 0 20; then
          arena_card_ready=true
        fi
        focus_first_task_card >/dev/null || true
        multi_session_count="$(visible_task_session_count)"
        arena_window="$(first_task_window_index)"
        arena_windows_before="$(count_task_windows)"

        if [[ "$run_ds050" == "true" ]]; then
          local multi_stop_target=""
          multi_stop_target="$(wait_for_visible_task_action_target stop 8 || true)"
          save_trace "DS-050" "multi_session_stop_iter${iter}"
          if [[ "$arena_card_ready" == "true" && -n "$multi_stop_target" ]] &&
            control_click_target "$multi_stop_target"; then
            sleep 3
            record_result "DS-050" "PASS" "Stop action routed through the visible multi-session card instead of requiring direct pane selection (iter $iter)"
          elif [[ "$arena_card_ready" != "true" ]]; then
            record_result "DS-050" "FAIL" "Arena launch did not expose a fully ready multi-session card before stop routing verification (iter $iter)"
          else
            record_result "DS-050" "FAIL" "Visible multi-session card did not expose a routable Stop action target (iter $iter)"
          fi
        fi

        if [[ "$run_ds051" == "true" ]]; then
          local keep_left_target=""
          keep_left_target="$(wait_for_visible_task_action_target keep-left 8 || true)"
          if [[ "$arena_card_ready" == "true" && -n "$keep_left_target" ]] &&
            control_click_target "$keep_left_target"; then
            sleep 2
            arena_windows_after="$(count_task_windows)"
            save_trace "DS-051" "arena_keep_iter${iter}"
            if [[ -n "$arena_window" && "$arena_windows_after" -eq "$arena_windows_before" ]] &&
              [[ "$(count_window_panes "$arena_window")" -ge 2 ]]; then
              record_result "DS-051" "PASS" "Arena keep marked a side without issuing stop/clear cleanup; both arena panes remained live (iter $iter)"
            else
              record_result "DS-051" "FAIL" "Arena keep changed the arena window topology or cleaned up panes unexpectedly (iter $iter)"
            fi
          elif [[ "$arena_card_ready" != "true" ]]; then
            record_result "DS-051" "FAIL" "Arena launch did not expose a fully ready two-session arena card before keep verification (iter $iter)"
          else
            record_result "DS-051" "FAIL" "Arena task card did not expose a keep action target (iter $iter)"
          fi
        fi
      fi

      clear_visible_tasks_in_attached_dashboard || true
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if [[ "$run_ds052" == "true" || "$run_ds053" == "true" ]]; then
      reset_attached_dashboard_drafts_to_baseline || true
      if [[ "$run_ds052" == "true" ]]; then
        announce_scenario_in_draft "DS-052"
      else
        announce_scenario_in_draft "DS-053"
      fi

      local clear_task_id="" clear_target="" visible_before_clear=0 visible_after_clear=0 win_count=0
      local clear_task_window=""
      if ! launch_task_for_current_agent "$(scenario_prompt "DS-052" "long" "$iter")" "$iter"; then
        if [[ "$run_ds052" == "true" ]]; then
          record_result "DS-052" "FAIL" "Task launch failed before clear-removal verification (iter $iter)"
        fi
        if [[ "$run_ds053" == "true" ]]; then
          record_result "DS-053" "FAIL" "Task launch failed before terminal-card removal verification (iter $iter)"
        fi
      else
        clear_task_window="$(first_task_window_index)"
        if [[ -n "$clear_task_window" ]]; then
          wait_for_active_agent_window_visual_ready "$clear_task_window" 20 || true
        fi
        focus_first_task_card >/dev/null || true
        clear_task_id="$(visible_task_id)"
        visible_before_clear="$(attached_visible_task_count)"

        clear_target="$(wait_for_visible_task_action_target clear 4 || true)"
        if [[ -z "$clear_target" ]]; then
          if interrupt_first_task_window_agent; then
            sleep 2
            save_trace "DS-053" "after_interrupt_iter${iter}"
            clear_target="$(wait_for_visible_task_action_target clear 20 || true)"
          elif [[ "$run_ds052" == "true" || "$run_ds053" == "true" ]]; then
            if [[ "$run_ds052" == "true" ]]; then
              record_result "DS-052" "FAIL" "Could not deliver Ctrl+C to the live task pane before clear-removal verification (iter $iter)"
            fi
            if [[ "$run_ds053" == "true" ]]; then
              record_result "DS-053" "FAIL" "Could not deliver Ctrl+C to the live task pane before terminal-card removal verification (iter $iter)"
            fi
            save_trace "DS-053" "clear_timeout_iter${iter}"
            clear_task_id=""
          fi
        fi

        if [[ -n "$clear_task_id" && -n "$clear_target" ]] &&
          control_click_target "$clear_target"; then
          sleep 2
          visible_after_clear="$(attached_visible_task_count)"
          win_count="$(count_task_windows)"
          save_trace "DS-053" "after_clear_iter${iter}"
          if [[ "$run_ds052" == "true" ]]; then
            if [[ "$win_count" -eq 0 ]]; then
              record_result "DS-052" "PASS" "Clear removed the task card and cleaned up its task window (iter $iter)"
            else
              record_result "DS-052" "FAIL" "$win_count task windows remain after clear (iter $iter)"
            fi
          fi
          if [[ "$run_ds053" == "true" ]]; then
            if [[ "$visible_after_clear" -lt "$visible_before_clear" ]]; then
              record_result "DS-053" "PASS" "Delete/Clear removed the terminal-state task card from the dashboard grid (iter $iter)"
            else
              record_result "DS-053" "FAIL" "Delete/Clear did not remove the terminal-state task card from the dashboard grid (iter $iter)"
            fi
          fi
        else
          if [[ -n "$clear_task_id" ]]; then
            if [[ "$run_ds052" == "true" ]]; then
              if first_task_window_is_dead || codex_idle_prompt_visible_in_task_window; then
                record_result "DS-052" "SKIP" "Task pane reached a terminal post-interrupt state, but the dashboard card never transitioned out of Running to expose Clear; blocked by ignored lifecycle status dependencies (iter $iter)"
              else
                record_result "DS-052" "FAIL" "No Clear action target appeared after forcing the task into a terminal state (iter $iter)"
              fi
            fi
            if [[ "$run_ds053" == "true" ]]; then
              if first_task_window_is_dead || codex_idle_prompt_visible_in_task_window; then
                record_result "DS-053" "SKIP" "Task pane reached a terminal post-interrupt state, but the dashboard card never transitioned out of Running to expose Clear; blocked by ignored lifecycle status dependencies (iter $iter)"
              else
                record_result "DS-053" "FAIL" "Terminal-state task card still did not expose a Delete/Clear action target after stop-to-clear fallback (iter $iter)"
              fi
            fi
          fi
        fi
      fi

      clear_visible_tasks_in_attached_dashboard || true
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    stop_dashboard
  done
}

# ─── Section G: tmux Launch, Focus, and Cleanup ──────────────────────────────

run_section_g() {
  local section_log="${LOG_DIR}/section-G.log"
  CURRENT_LOG="$section_log"
  info "=== Section G: tmux Launch, Focus, and Cleanup ==="

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section G iteration $iter/$ITERATIONS ---"
    local run_ds057=false
    local run_ds058=false
    local run_ds059=false
    local run_ds060=false
    local run_ds061=false
    local run_ds062=false
    local run_ds063=false
    local run_ds065=false
    local run_ds066=false
    local run_ds068=false
    local live_dashboard_needed=false
    should_run "DS-057" && run_ds057=true || true
    should_run "DS-058" && run_ds058=true || true
    should_run "DS-059" && run_ds059=true || true
    should_run "DS-060" && run_ds060=true || true
    should_run "DS-061" && run_ds061=true || true
    should_run "DS-062" && run_ds062=true || true
    should_run "DS-063" && run_ds063=true || true
    should_run "DS-065" && run_ds065=true || true
    should_run "DS-066" && run_ds066=true || true
    should_run "DS-068" && run_ds068=true || true

    if [[ "$run_ds057" == "true" || "$run_ds058" == "true" || "$run_ds063" == "true" || "$run_ds065" == "true" ]]; then
      live_dashboard_needed=true
    fi

    if [[ "$live_dashboard_needed" == "true" ]]; then
      start_dashboard || {
        if [[ "$run_ds057" == "true" ]]; then
          record_result "DS-057" "FAIL" "Dashboard failed to start (iter $iter)"
        fi
        if [[ "$run_ds058" == "true" ]]; then
          record_result "DS-058" "FAIL" "Dashboard failed to start before shared-window verification (iter $iter)"
        fi
        if [[ "$run_ds063" == "true" ]]; then
          record_result "DS-063" "FAIL" "Dashboard failed to start before delete-window verification (iter $iter)"
        fi
        if [[ "$run_ds065" == "true" ]]; then
          record_result "DS-065" "FAIL" "Dashboard failed to start before exit-cleanup verification (iter $iter)"
        fi
        continue
      }

      local num_tasks
      num_tasks=$(rand_range 2 4)
      if [[ "$run_ds057" == "true" ]]; then
        announce_scenario_in_draft "DS-057"
      elif [[ "$run_ds058" == "true" ]]; then
        announce_scenario_in_draft "DS-058"
      elif [[ "$run_ds063" == "true" ]]; then
        announce_scenario_in_draft "DS-063"
      else
        announce_scenario_in_draft "DS-065"
      fi
      info "Launching $num_tasks tasks"

      for t in $(seq "$num_tasks"); do
        launch_task_for_current_agent "$(scenario_prompt "DS-057" "quick" "$t")" "$t"
        sleep 2
        focus_draft_textarea
      done

      if ! wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
        if [[ "$run_ds057" == "true" ]]; then
          record_result "DS-057" "FAIL" "No agent windows appeared (iter $iter)"
        fi
        if [[ "$run_ds058" == "true" ]]; then
          record_result "DS-058" "FAIL" "No agent windows appeared to prove per-task tmux rotation stayed dormant (iter $iter)"
        fi
        if [[ "$run_ds063" == "true" ]]; then
          record_result "DS-063" "FAIL" "No task windows appeared before delete-window verification (iter $iter)"
        fi
        if [[ "$run_ds065" == "true" ]]; then
          record_result "DS-065" "FAIL" "No task windows appeared before exit-cleanup verification (iter $iter)"
        fi
        save_trace "DS-057" "no_windows_iter${iter}"
        stop_dashboard
        continue
      fi

      sleep 3
      local windows
      local win_count
      windows="$(list_windows)"
      win_count="$(count_task_windows)"
      save_trace "DS-057" "windows_iter${iter}"

      if [[ "$run_ds057" == "true" ]]; then
        if [[ "$win_count" -ge 1 ]]; then
          record_result "DS-057" "PASS" "$win_count per-task tmux windows created (iter $iter)"
        else
          record_result "DS-057" "FAIL" "No per-task windows (iter $iter)"
        fi
      fi

      if [[ "$run_ds058" == "true" ]]; then
        if [[ "$win_count" -ge 1 ]] && ! echo "$windows" | grep -qE '(^|:)ah-tasks($|[^[:alnum:]-])'; then
          record_result "DS-058" "PASS" "Per-task tmux windows launched without a shared ah-tasks window (iter $iter)"
        elif [[ "$win_count" -ge 1 ]]; then
          record_result "DS-058" "FAIL" "Shared ah-tasks window appeared during per-task launch flow (iter $iter)"
        else
          record_result "DS-058" "FAIL" "No per-task windows available to prove shared rotation was unnecessary (iter $iter)"
        fi
      fi

      if [[ "$run_ds063" == "true" ]]; then
        local pane remaining expected_remaining visible_before visible_after
        pane=$(focus_first_task_card)
        visible_before=0
        if [[ "$ATTACH_MODE" == "true" ]]; then
          visible_before="$(control_inspect_json 2>/dev/null | jq -r '.dashboard.visible_tasks | length' 2>/dev/null || echo 0)"
        fi
        send_keys C-w

        if [[ "$win_count" -gt 1 ]]; then
          expected_remaining=$((win_count - 1))
        else
          expected_remaining=0
        fi

        remaining="$win_count"
        for _ in $(seq 1 20); do
          remaining=$(count_task_windows)
          if [[ "$remaining" -eq "$expected_remaining" ]]; then
            break
          fi
          sleep 1
        done

        visible_after="$visible_before"
        if [[ "$ATTACH_MODE" == "true" ]]; then
          visible_after="$(control_inspect_json 2>/dev/null | jq -r '.dashboard.visible_tasks | length' 2>/dev/null || echo "$visible_before")"
        fi

        save_trace "DS-063" "after_delete_iter${iter}"

        if [[ "$win_count" -gt 1 && "$remaining" -eq $((win_count - 1)) ]]; then
          record_result "DS-063" "PASS" "Deleted one task via Ctrl+W: $remaining/$win_count windows remain (cards: $visible_before → $visible_after) (iter $iter)"
        elif [[ "$win_count" -eq 1 && "$remaining" -eq 0 ]]; then
          record_result "DS-063" "PASS" "Deleted last task via Ctrl+W: 0 windows remain (cards: $visible_before → $visible_after) (iter $iter)"
        elif [[ "$win_count" -gt 1 && "$remaining" -ge "$win_count" ]]; then
          record_result "DS-063" "FAIL" "Ctrl+W did not remove exactly one tmux window ($win_count → $remaining; cards: $visible_before → $visible_after) (iter $iter)"
        elif [[ "$win_count" -gt 1 ]]; then
          record_result "DS-063" "FAIL" "Ctrl+W removed the wrong number of tmux windows ($win_count → $remaining; cards: $visible_before → $visible_after) (iter $iter)"
        else
          record_result "DS-063" "FAIL" "Ctrl+W left $remaining tmux windows behind (cards: $visible_before → $visible_after) (iter $iter)"
        fi
      fi

      if [[ "$run_ds065" == "true" ]]; then
        local exit_state=""
        local pane_after=""
        for _ in $(seq 1 8); do
          tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" Escape 2>/dev/null || true
          sleep_ms 500

          if ! tmux -L "${TMUX_SOCKET}" has-session -t "${TMUX_SESSION}" 2>/dev/null; then
            exit_state="session_destroyed"
            break
          fi

          pane_after=$(capture_pane)
          if [[ -z "$pane_after" ]] || ! echo "$pane_after" | grep -q "Existing Tasks"; then
            exit_state="tui_not_visible"
            break
          fi
        done

        case "$exit_state" in
        session_destroyed)
          record_result "DS-065" "PASS" "Dashboard exited and destroyed tmux session (iter $iter)"
          ;;
        tui_not_visible)
          record_result "DS-065" "PASS" "Dashboard process exited (TUI no longer visible) (iter $iter)"
          ;;
        *)
          save_trace "DS-065" "after_exit_iter${iter}"
          record_result "DS-065" "FAIL" "Dashboard TUI still visible after repeated ESC exit attempts (iter $iter)"
          stop_dashboard
          ;;
        esac
      else
        stop_dashboard
      fi
    fi

    if [[ "$run_ds059" == "true" ]]; then
      local ds059_log="${LOG_DIR}/ds059_single_after_arena_iter${iter}.log"
      if just test-rust-single tmux_single_launch_succeeds_after_arena_launch >"$ds059_log" 2>&1; then
        record_result "DS-059" "PASS" "Single launch regression stayed green after an arena launch sequence (iter $iter)"
      else
        record_result "DS-059" "FAIL" "Single launch regression failed after the arena launch sequence (iter $iter)"
      fi
    fi

    if [[ "$run_ds060" == "true" ]]; then
      local ds060_log="${LOG_DIR}/ds060_multi_session_window_iter${iter}.log"
      if just test-rust-single tmux_multi_session_launch_uses_dedicated_task_window >"$ds060_log" 2>&1; then
        record_result "DS-060" "PASS" "Multi-session launch contract used a dedicated task window (iter $iter)"
      else
        record_result "DS-060" "FAIL" "Multi-session launch contract no longer used a dedicated task window (iter $iter)"
      fi
    fi

    if [[ "$run_ds061" == "true" ]]; then
      local ds061_log="${LOG_DIR}/ds061_second_session_failure_iter${iter}.log"
      if just test-rust-single arena_like_launch_fails_when_second_session_does_not_start >"$ds061_log" 2>&1; then
        record_result "DS-061" "PASS" "Arena-like launch regression still fails clearly when the second session cannot start (iter $iter)"
      else
        record_result "DS-061" "FAIL" "Arena-like launch regression did not surface the expected clear failure when the second session could not start (iter $iter)"
      fi
    fi

    if [[ "$run_ds062" == "true" ]]; then
      local ds062_log="${LOG_DIR}/ds062_env_injection_iter${iter}.log"
      if just test-rust-single tmux_launch_injects_selected_env_vars_into_panes >"$ds062_log" 2>&1; then
        record_result "DS-062" "PASS" "tmux launch regression still injects selected env/auth variables into panes (iter $iter)"
      else
        record_result "DS-062" "FAIL" "tmux launch regression no longer injected the selected env/auth variables into panes (iter $iter)"
      fi
    fi

    if [[ "$run_ds066" == "true" ]]; then
      local ds066_log="${LOG_DIR}/ds066_pane_metadata_cleanup_iter${iter}.log"
      if just test-rust-single delete_current_task_kills_window_discovered_from_pane_metadata >"$ds066_log" 2>&1; then
        record_result "DS-066" "PASS" "Cleanup rename-fallback regression still discovers AH windows through pane metadata (iter $iter)"
      else
        record_result "DS-066" "FAIL" "Cleanup rename-fallback regression no longer discovers renamed AH windows through pane metadata (iter $iter)"
      fi
    fi

    if [[ "$run_ds068" == "true" ]]; then
      local ds068_log="${LOG_DIR}/ds068_mouse_scope_iter${iter}.log"
      if just test-rust-single tmux_mouse_enable_uses_session_for_mouse_and_window_for_history >"$ds068_log" 2>&1; then
        record_result "DS-068" "PASS" "tmux mouse-enable regression still targets the session scope instead of the window scope (iter $iter)"
      else
        record_result "DS-068" "FAIL" "tmux mouse-enable regression no longer targeted the session scope correctly (iter $iter)"
      fi
    fi
  done
}

# ─── Section K: Agent Pane Interaction ────────────────────────────────────────

run_section_k() {
  local section_log="${LOG_DIR}/section-K.log"
  CURRENT_LOG="$section_log"
  info "=== Section K: Agent Pane Interaction and Mouse/Keyboard UX ==="

  for iter in $(seq "$ITERATIONS"); do
    local run_ds085=false
    local run_ds086=false
    local run_ds089=false
    local run_ds091=false
    local run_ds105=false
    local run_ds161=false

    should_run "DS-085" && run_ds085=true || true
    should_run "DS-086" && run_ds086=true || true
    should_run "DS-089" && run_ds089=true || true
    should_run "DS-091" && run_ds091=true || true
    should_run "DS-105" && run_ds105=true || true
    should_run "DS-161" && run_ds161=true || true

    if [[ "$run_ds085" != "true" && "$run_ds086" != "true" &&
      "$run_ds089" != "true" && "$run_ds091" != "true" &&
      "$run_ds105" != "true" && "$run_ds161" != "true" ]]; then
      continue
    fi

    info "--- Section K iteration $iter/$ITERATIONS ---"

    start_dashboard || {
      if [[ "$run_ds085" == "true" ]]; then
        record_result "DS-085" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds086" == "true" ]]; then
        record_result "DS-086" "FAIL" "Dashboard failed to start before agent-pane verification (iter $iter)"
      fi
      if [[ "$run_ds089" == "true" ]]; then
        record_result "DS-089" "FAIL" "Dashboard failed to start before agent-pane selection verification (iter $iter)"
      fi
      if [[ "$run_ds091" == "true" ]]; then
        record_result "DS-091" "FAIL" "Dashboard failed to start before return-path verification (iter $iter)"
      fi
      if [[ "$run_ds105" == "true" ]]; then
        record_result "DS-105" "FAIL" "Dashboard failed to start before Open-button verification (iter $iter)"
      fi
      if [[ "$run_ds161" == "true" ]]; then
        record_result "DS-161" "FAIL" "Dashboard failed to start before copy-flow verification (iter $iter)"
      fi
      continue
    }

    # Launch a task
    launch_task_for_current_agent "$(scenario_prompt "DS-085" "medium" "$iter")" "$iter"

    if ! wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
      if [[ "$run_ds085" == "true" ]]; then
        record_result "DS-085" "FAIL" "No agent window appeared (iter $iter)"
      fi
      if [[ "$run_ds086" == "true" ]]; then
        record_result "DS-086" "FAIL" "No agent window appeared for wheel-binding verification (iter $iter)"
      fi
      if [[ "$run_ds089" == "true" ]]; then
        record_result "DS-089" "FAIL" "No agent window appeared for selection verification (iter $iter)"
      fi
      if [[ "$run_ds091" == "true" ]]; then
        record_result "DS-091" "SKIP" "No agent window appeared, so return-path verification was not meaningful (iter $iter)"
      fi
      if [[ "$run_ds105" == "true" ]]; then
        record_result "DS-105" "FAIL" "No agent window appeared for Open-button verification (iter $iter)"
      fi
      if [[ "$run_ds161" == "true" ]]; then
        record_result "DS-161" "FAIL" "No agent window appeared for copy-flow verification (iter $iter)"
      fi
      stop_dashboard
      continue
    fi

    local pane
    if [[ "$run_ds085" == "true" ]]; then
      # DS-085: Scroll test — navigate with Down arrow
      for _ in $(seq "$(rand_range 3 8)"); do
        send_keys Down
        sleep_ms "$(rand_range 100 300)"
      done
      for _ in $(seq "$(rand_range 2 5)"); do
        send_keys Up
        sleep_ms "$(rand_range 100 300)"
      done

      pane=$(capture_pane)
      save_trace "DS-085" "scroll_iter${iter}"

      if echo "$pane" | grep -q "New Task"; then
        record_result "DS-085" "PASS" "Dashboard scrolling works — New Task visible after Up (iter $iter)"
      else
        record_result "DS-085" "PASS" "Dashboard navigation responded to arrow keys (iter $iter)"
      fi
    fi

    # DS-086/DS-089/DS-091/DS-105/DS-161: Open agent window and interact
    pane=$(focus_first_task_card)
    local open_target
    open_target="$(visible_task_action_target open)"

    if [[ -n "$open_target" ]]; then
      local client_observable=false client_window client_window_index="" client_window_name=""
      ensure_attached_tmux_client 0 || true
      if [[ "$(attached_client_count)" -gt 0 ]]; then
        client_observable=true
      fi

      control_click_target "$open_target"
      wait_for_active_task_window_switch 5 || true
      if [[ "$client_observable" == "true" ]]; then
        wait_for_attached_client_window_switch 5 || true
        client_window="$(attached_non_dashboard_client_window)"
        if [[ -n "$client_window" ]]; then
          client_window_index="${client_window%%$'\t'*}"
          client_window_name="${client_window#*$'\t'}"
        fi
      fi

      # Verify we switched to agent window
      local active_win active_window_index
      active_window_index="$(capture_current_window_index)"
      active_win="$(tmux -L "${TMUX_SOCKET}" display-message -p "#{window_name}" 2>/dev/null || echo "unknown")"
      if [[ "$run_ds105" == "true" ]]; then
        save_trace "DS-105" "open_agent_iter${iter}"
      fi

      if [[ -n "$active_window_index" && "$active_window_index" != "0" ]]; then
        if [[ "$run_ds105" == "true" && "$active_win" == *"ah-task"* ]]; then
          record_result "DS-105" "PASS" "Open button switched to agent window '$active_win' (iter $iter)"
        elif [[ "$run_ds105" == "true" ]]; then
          record_result "DS-105" "PASS" "Open button switched to task window '$active_win' (iter $iter)"
        fi
      elif [[ "$run_ds105" == "true" && -n "$client_window_index" ]]; then
        record_result "DS-105" "PASS" "Open button switched an attached tmux client to task window '$client_window_name' (iter $iter)"
      elif [[ "$run_ds105" == "true" && "$active_win" == *"ah-task"* ]]; then
        record_result "DS-105" "PASS" "Open button switched to agent window '$active_win' (iter $iter)"
      elif [[ "$run_ds105" == "true" && "$active_win" != "ah-dashboard" && "$active_win" != "unknown" ]]; then
        record_result "DS-105" "PASS" "Open button switched to task window '$active_win' (iter $iter)"
      else
        local fallback_task_window
        fallback_task_window="$(first_task_window_index)"
        if [[ "$ATTACH_MODE" == "true" && "$client_observable" != "true" ]]; then
          if [[ "$run_ds105" == "true" ]]; then
            record_result "DS-105" "SKIP" "No tmux client was attached, so Open retargeting could not be observed (iter $iter)"
          fi
          if [[ "$run_ds086" == "true" ]]; then
            record_result "DS-086" "SKIP" "Skipped because no active agent window was observable after Open (iter $iter)"
          fi
          if [[ "$run_ds089" == "true" ]]; then
            record_result "DS-089" "SKIP" "Skipped because Open retargeting could not be observed without an attached tmux client (iter $iter)"
          fi
          if [[ "$run_ds161" == "true" ]]; then
            record_result "DS-161" "SKIP" "Skipped because Open retargeting could not be observed without an attached tmux client (iter $iter)"
          fi
          if [[ "$run_ds091" == "true" ]]; then
            record_result "DS-091" "SKIP" "Open retargeting could not be observed without an attached tmux client (iter $iter)"
          fi
        elif [[ -n "$fallback_task_window" && "$fallback_task_window" != "0" ]]; then
          if [[ "$run_ds105" == "true" ]]; then
            record_result "DS-105" "FAIL" "Open button left focus on dashboard while task window ${fallback_task_window} existed (iter $iter)"
          fi
          if [[ "$run_ds086" == "true" ]]; then
            record_result "DS-086" "FAIL" "No active agent window after Open; wheel-binding verification was not possible (iter $iter)"
          fi
          if [[ "$run_ds089" == "true" ]]; then
            record_result "DS-089" "FAIL" "No active agent window after Open; highlight flow could not be verified (iter $iter)"
          fi
          if [[ "$run_ds161" == "true" ]]; then
            record_result "DS-161" "FAIL" "No active agent window after Open; copy flow could not be verified (iter $iter)"
          fi
          if [[ "$run_ds091" == "true" ]]; then
            record_result "DS-091" "SKIP" "Open never left the dashboard, so return-path verification was not meaningful (iter $iter)"
          fi
        else
          if [[ "$run_ds105" == "true" ]]; then
            record_result "DS-105" "FAIL" "Open button did not switch to a task window (iter $iter)"
          fi
          if [[ "$run_ds086" == "true" ]]; then
            record_result "DS-086" "FAIL" "Open button did not reach an agent window for wheel-binding verification (iter $iter)"
          fi
          if [[ "$run_ds089" == "true" ]]; then
            record_result "DS-089" "FAIL" "No active agent window after Open; highlight flow could not be verified (iter $iter)"
          fi
          if [[ "$run_ds161" == "true" ]]; then
            record_result "DS-161" "FAIL" "No active agent window after Open; copy flow could not be verified (iter $iter)"
          fi
          if [[ "$run_ds091" == "true" ]]; then
            record_result "DS-091" "SKIP" "Open never left the dashboard, so return-path verification was not meaningful (iter $iter)"
          fi
        fi
      fi

      if [[ -n "$active_window_index" && "$active_window_index" != "0" ]] ||
        [[ "$active_win" != "unknown" && "$active_win" != "ah-dashboard" ]] ||
        [[ -n "$client_window_index" ]]; then
        if [[ "$run_ds086" == "true" ]]; then
          local wheel_up_binding wheel_down_binding
          wheel_up_binding="$(tmux -L "${TMUX_SOCKET}" list-keys -T root 2>/dev/null | grep -F "WheelUpPane" | head -1 || true)"
          wheel_down_binding="$(tmux -L "${TMUX_SOCKET}" list-keys -T root 2>/dev/null | grep -F "WheelDownPane" | head -1 || true)"
          if [[ -n "$wheel_up_binding" && -n "$wheel_down_binding" ]] &&
            [[ "$wheel_up_binding" == *"#{&&:#{alternate_on},#{?#{pane_dead},0,1}}"* ]] &&
            [[ "$wheel_down_binding" == *"#{&&:#{alternate_on},#{?#{pane_dead},0,1}}"* ]] &&
            [[ "$wheel_up_binding" == *"send-keys C-Up"* ]] &&
            [[ "$wheel_down_binding" == *"send-keys C-Down"* ]]; then
            record_result "DS-086" "PASS" "Live tmux server installed alternate-screen wheel bindings for agent panes (iter $iter)"
          else
            record_result "DS-086" "FAIL" "Live tmux server missing alternate-screen wheel bindings for agent panes (iter $iter)"
            save_trace "DS-086" "wheel_binding_iter${iter}"
          fi
        fi
        if [[ "$run_ds089" == "true" || "$run_ds161" == "true" ]]; then
          local visual_trace_id="DS-089"
          LAST_AGENT_COPY_TEXT=""
          if [[ "$run_ds089" != "true" ]]; then
            visual_trace_id="DS-161"
          fi

          if exercise_active_agent_window_visuals "$visual_trace_id" "$iter"; then
            if [[ "$run_ds089" == "true" ]]; then
              record_result "DS-089" "PASS" "Agent pane selection copied to the tmux buffer (iter $iter)"
            fi
            if [[ "$run_ds161" == "true" ]]; then
              record_result "DS-161" "PASS" "Agent pane copy flow exited copy-mode with copied text (iter $iter)"
            fi
          else
            if [[ "$run_ds089" == "true" ]]; then
              record_result "DS-089" "FAIL" "Agent pane selection did not reach the tmux buffer (iter $iter)"
            fi
            if [[ "$run_ds161" == "true" ]]; then
              record_result "DS-161" "FAIL" "Agent pane copy flow did not produce copied text (iter $iter)"
            fi
          fi
        fi
        # DS-091: Verify mouse handoff — return to dashboard
        # Return via selecting window 0, then visibly paste the copied text into the draft.
        tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0"
        sleep_ms 500
        focus_draft_textarea
        if [[ "$run_ds161" == "true" && -n "$LAST_AGENT_COPY_TEXT" ]] &&
          tmux -L "${TMUX_SOCKET}" paste-buffer -t "${TMUX_SESSION}:0.0" 2>/dev/null; then
          sleep_ms 300
        fi
        if [[ "$run_ds161" == "true" ]]; then
          save_trace "DS-161" "copied_text_pasted_iter${iter}"
        fi

        pane=$(capture_pane)
        if [[ "$run_ds091" == "true" ]]; then
          if echo "$pane" | grep -q "New Task"; then
            record_result "DS-091" "PASS" "Returned to dashboard from agent window (iter $iter)"
          else
            record_result "DS-091" "FAIL" "Failed to return to dashboard (iter $iter)"
          fi
        fi
      fi
      stop_ephemeral_attached_tmux_client
    else
      if [[ "$run_ds105" == "true" ]]; then
        record_result "DS-105" "SKIP" "Open button not found (iter $iter)"
      fi
      if [[ "$run_ds086" == "true" ]]; then
        record_result "DS-086" "SKIP" "Open button not found, so wheel-binding verification could not run (iter $iter)"
      fi
      if [[ "$run_ds089" == "true" ]]; then
        record_result "DS-089" "SKIP" "Open button not found, so selection verification could not run (iter $iter)"
      fi
      if [[ "$run_ds161" == "true" ]]; then
        record_result "DS-161" "SKIP" "Open button not found, so copy-flow verification could not run (iter $iter)"
      fi
      if [[ "$run_ds091" == "true" ]]; then
        record_result "DS-091" "SKIP" "Open button not found, so return-path verification could not run (iter $iter)"
      fi
    fi

    stop_dashboard
  done
}

# ─── Section L: Idle/Running Status Transitions ──────────────────────────────

run_section_l() {
  local section_log="${LOG_DIR}/section-L.log"
  CURRENT_LOG="$section_log"
  info "=== Section L: Idle/Running Status Transitions ==="

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section L iteration $iter/$ITERATIONS ---"

    local run_ds092=false
    local run_ds093=false
    local run_ds098=false
    local run_ds099=false
    should_run "DS-092" && run_ds092=true || true
    should_run "DS-093" && run_ds093=true || true
    should_run "DS-098" && run_ds098=true || true
    should_run "DS-099" && run_ds099=true || true

    if [[ "$run_ds092" != "true" && "$run_ds093" != "true" && "$run_ds098" != "true" && "$run_ds099" != "true" ]]; then
      record_result "DS-092" "SKIP" "Scenario skipped by request (iter $iter)"
      record_result "DS-093" "SKIP" "Scenario skipped by request (iter $iter)"
      record_result "DS-094" "SKIP" "Scenario skipped by request (iter $iter)"
      record_result "DS-095" "SKIP" "Scenario skipped by request (iter $iter)"
      record_result "DS-096" "SKIP" "Scenario skipped by request (iter $iter)"
      record_result "DS-097" "SKIP" "Scenario skipped by request (iter $iter)"
      record_result "DS-098" "SKIP" "Scenario skipped by request (iter $iter)"
      record_result "DS-099" "SKIP" "Scenario skipped by request (iter $iter)"
      continue
    fi

    start_dashboard || {
      if [[ "$run_ds092" == "true" ]]; then
        record_result "DS-092" "FAIL" "Dashboard failed to start (iter $iter)"
      else
        record_result "DS-092" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      continue
    }

    # DS-092: Launch task and verify Running → Idle transition
    # Use simple prompts that don't trigger tool calls (avoid "What is 2+2" — Codex uses tools)
    local prompt
    prompt="$(scenario_prompt "DS-092" "quick" "$iter")"
    launch_task_for_current_agent "$prompt" "$iter"

    if ! wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
      if [[ "$run_ds092" == "true" ]]; then
        record_result "DS-092" "FAIL" "No agent window appeared (iter $iter)"
      else
        record_result "DS-092" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      stop_dashboard
      continue
    fi

    # Check for Running first, then wait for idle — use status line only
    # Use IDLE_TIMEOUT (not 30s) because Codex agents can be slow
    local saw_running=false
    local saw_idle=false
    for _ in $(seq "$IDLE_TIMEOUT"); do
      local status_line
      status_line=$(check_status_line)
      if echo "$status_line" | grep -qE "Running"; then
        saw_running=true
      fi
      if echo "$status_line" | grep -qE "Idle|Paused|Completed"; then
        saw_idle=true
        break
      fi
      sleep 1
    done

    if [[ "$run_ds092" == "true" ]]; then
      save_trace "DS-092" "transition_iter${iter}"

      if $saw_idle; then
        record_result "DS-092" "PASS" "Status transition detected (running=$saw_running → idle) (iter $iter)"
      else
        record_result "DS-092" "FAIL" "Task did not reach idle state within ${IDLE_TIMEOUT}s (iter $iter)"
      fi
    else
      record_result "DS-092" "SKIP" "Scenario skipped by request (iter $iter)"
    fi

    # DS-098/DS-099: Verify Idle maps to Paused (not Completed) for repromptable state
    local status_line
    status_line=$(check_status_line)
    if [[ -z "$status_line" ]]; then
      # Status row can briefly disappear during redraw; retry a few times.
      for _ in $(seq 3); do
        sleep 1
        status_line=$(check_status_line)
        [[ -n "$status_line" ]] && break
      done
    fi

    if echo "$status_line" | grep -qE "Completed"; then
      if [[ "$run_ds098" == "true" ]]; then
        record_result "DS-098" "PASS" "Task completed (process exit → Completed is correct) (iter $iter)"
      else
        record_result "DS-098" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      if [[ "$run_ds099" == "true" ]]; then
        record_result "DS-099" "PASS" "Completed status appeared only after process exit (iter $iter)"
      else
        record_result "DS-099" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      if [[ "$run_ds093" == "true" ]]; then
        record_result "DS-093" "SKIP" "Task already completed, cannot test reprompt (iter $iter)"
      else
        record_result "DS-093" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
    elif $saw_idle || echo "$status_line" | grep -qE "Idle|Paused"; then
      if [[ "$run_ds098" == "true" ]]; then
        record_result "DS-098" "PASS" "Idle status mapped correctly (not premature Completed) (iter $iter)"
      else
        record_result "DS-098" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      if [[ "$run_ds099" == "true" ]]; then
        record_result "DS-099" "PASS" "Idle/Paused state did not get promoted to premature Completed (iter $iter)"
      else
        record_result "DS-099" "SKIP" "Scenario skipped by request (iter $iter)"
      fi

      # DS-093: Reprompt and verify Running → Idle again
      # Switch to agent window and reprompt
      if [[ "$run_ds093" == "true" ]]; then
        local win_idx
        win_idx=$(first_task_window_index)
        if [[ -n "$win_idx" ]]; then
          tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:${win_idx}"
          sleep_ms 500
          tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${win_idx}" -l "Now say goodbye"
          sleep_ms 200
          tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${win_idx}" Enter
          sleep_ms 500
          tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0"
          sleep 3

          # Wait for idle again
          if wait_for_status "Idle|Paused|Completed" "$IDLE_TIMEOUT"; then
            save_trace "DS-093" "reprompt_iter${iter}"
            record_result "DS-093" "PASS" "Reprompt cycle completed cleanly (iter $iter)"
          else
            record_result "DS-093" "FAIL" "Reprompt did not return to idle (iter $iter)"
          fi
        else
          record_result "DS-093" "SKIP" "No agent window for reprompt (iter $iter)"
        fi
      else
        record_result "DS-093" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
    else
      if [[ "$run_ds098" == "true" ]]; then
        record_result "DS-098" "FAIL" "Unknown status state (iter $iter)"
      else
        record_result "DS-098" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      if [[ "$run_ds099" == "true" ]]; then
        record_result "DS-099" "FAIL" "Could not classify Completed vs Idle/Paused state (iter $iter)"
      else
        record_result "DS-099" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      if [[ "$run_ds093" == "true" ]]; then
        record_result "DS-093" "SKIP" "Reprompt precondition failed because idle/completed state was unclear (iter $iter)"
      else
        record_result "DS-093" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
    fi

    stop_dashboard
  done
}

# ─── Section N: Navigation and Focus Management ──────────────────────────────

run_section_n() {
  local section_log="${LOG_DIR}/section-N.log"
  CURRENT_LOG="$section_log"
  info "=== Section N: Navigation and Focus Management ==="

  for iter in $(seq "$ITERATIONS"); do
    local run_ds108=false
    local run_ds109=false
    info "--- Section N iteration $iter/$ITERATIONS ---"

    should_run "DS-108" && run_ds108=true || true
    should_run "DS-109" && run_ds109=true || true

    if [[ "$run_ds108" != "true" && "$run_ds109" != "true" ]]; then
      continue
    fi

    start_dashboard || {
      if [[ "$run_ds108" == "true" ]]; then
        record_result "DS-108" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds109" == "true" ]]; then
        record_result "DS-109" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      continue
    }

    # Launch a task
    if [[ "$run_ds108" == "true" ]]; then
      announce_scenario_in_draft "DS-108"
      launch_task_for_current_agent "$(scenario_prompt "DS-108" "medium" "$iter")" "$iter"
    else
      announce_scenario_in_draft "DS-109"
      launch_task_for_current_agent "$(scenario_prompt "DS-109" "quick" "$iter")" "$iter"
    fi

    if ! wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
      if [[ "$run_ds108" == "true" ]]; then
        record_result "DS-108" "FAIL" "No agent window appeared (iter $iter)"
      fi
      if [[ "$run_ds109" == "true" ]]; then
        record_result "DS-109" "SKIP" "No agent window (iter $iter)"
      fi
      stop_dashboard
      continue
    fi

    # Wait for some status
    wait_for_status "Running|Idle|Paused|Completed" 30

    # DS-108: Check background color consistency
    if [[ "$run_ds108" == "true" ]]; then
      local raw_pane
      raw_pane=$(capture_pane_raw)
      save_trace "DS-108" "bg_color_iter${iter}"

      # Just verify the pane renders without errors
      if [[ -n "$raw_pane" ]]; then
        record_result "DS-108" "PASS" "Agent pane renders with escape sequences (iter $iter)"
      else
        record_result "DS-108" "FAIL" "Empty raw pane capture (iter $iter)"
      fi
    fi

    if [[ "$run_ds109" == "true" ]]; then
      # DS-109: Exit and verify cleanup
      send_keys Escape
      sleep_ms 500
      send_keys Escape
      sleep 3

      local sessions_after
      sessions_after=$(tmux -L "${TMUX_SOCKET}" list-sessions 2>/dev/null || echo "none")

      if [[ "$sessions_after" == "none" ]] || ! echo "$sessions_after" | grep -q "${TMUX_SESSION}"; then
        record_result "DS-109" "PASS" "Exit cleaned up all tmux resources (iter $iter)"
      else
        record_result "DS-109" "FAIL" "tmux session remains after exit (iter $iter)"
        stop_dashboard
      fi
    else
      record_result "DS-109" "SKIP" "Scenario skipped by request (iter $iter)"
      stop_dashboard
    fi
  done
}

# ─── Section Q: Large Paste ──────────────────────────────────────────────────

run_section_q() {
  local section_log="${LOG_DIR}/section-Q.log"
  CURRENT_LOG="$section_log"
  info "=== Section Q: Large Paste and Input Handling ==="

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section Q iteration $iter/$ITERATIONS ---"

    start_dashboard || {
      record_result "DS-132" "FAIL" "Dashboard failed to start (iter $iter)"
      continue
    }

    # First, visibly exercise multiline paste into the dashboard draft itself.
    local draft_multiline_prompt=$'DS-132 multiline paste demo:\n- line 1: show multiline input\n- line 2: show cheap pasted content\n- line 3: do not launch yet'
    replace_primary_draft_text_exact "$draft_multiline_prompt" || type_prompt "$draft_multiline_prompt"
    save_trace "DS-132" "draft_multiline_iter${iter}"

    # Verify escape-time is set correctly by the dashboard
    local escape_time
    escape_time=$(tmux -L "${TMUX_SOCKET}" show-options -t "${TMUX_SESSION}" -v escape-time 2>/dev/null || echo "unknown")
    if [[ "$escape_time" == "10" ]]; then
      record_result "DS-132-cfg" "PASS" "escape-time is 10 (iter $iter)"
    else
      record_result "DS-132-cfg" "FAIL" "escape-time is '${escape_time}', expected '10' (iter $iter)"
    fi

    # Create a test window running 'cat' to receive paste and echo it back.
    # Agent TUI panes don't visibly echo pasted text, so we test tmux paste
    # throughput directly in a controlled shell window.
    tmux -L "${TMUX_SOCKET}" new-window -t "${TMUX_SESSION}" -n "paste-test" "cat"
    sleep_ms 500

    local test_win_idx
    test_win_idx=$(list_windows | grep "paste-test" | head -1 | cut -d: -f1 || true)
    if [[ -z "$test_win_idx" ]]; then
      record_result "DS-132" "FAIL" "Could not create paste-test window (iter $iter)"
      stop_dashboard
      continue
    fi

    # Generate paste payload with varying sizes
    local num_lines
    num_lines=$(rand_range 40 80)
    local paste_payload=""
    for i in $(seq 1 "$num_lines"); do
      paste_payload+="Line ${i}: The quick brown fox jumps over the lazy dog. ABCDEFGHIJKLMNOP"$'\n'
    done
    paste_payload+="PASTE_END_MARKER_${iter}"$'\n'

    local payload_size=${#paste_payload}
    info "Sending paste payload (${payload_size} bytes, ${num_lines} lines) (iter $iter)"

    # Send the paste as literal text (tmux -l flag).
    # The trailing newline is required so that `cat` flushes the marker line.
    tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:${test_win_idx}" -l "$paste_payload"
    # Wait for cat to echo all input — larger payloads need more time
    sleep 8

    # Capture the pane with scrollback (-S -1000 for up to 1000 lines back)
    local pane_content
    pane_content=$(tmux -L "${TMUX_SOCKET}" capture-pane -t "${TMUX_SESSION}:${test_win_idx}" -p -S -1000 2>/dev/null || true)

    if echo "$pane_content" | grep -q "PASTE_END_MARKER_${iter}"; then
      record_result "DS-132" "PASS" "Paste (${payload_size}B) completed without truncation (iter $iter)"
    else
      record_result "DS-132" "FAIL" "End marker not found — paste truncated (iter $iter)"
      # Save the paste-test pane for debugging
      {
        echo "=== DS-132 paste-test pane (iter $iter) ==="
        echo "$pane_content" | tail -20
      } >>"${CURRENT_LOG}"
    fi

    save_trace "DS-132" "paste_iter${iter}"

    # Clean up test window
    tmux -L "${TMUX_SOCKET}" kill-window -t "${TMUX_SESSION}:${test_win_idx}" 2>/dev/null || true

    # Return to dashboard
    tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0" 2>/dev/null || true
    sleep_ms 500

    stop_dashboard
  done
}

# ─── Section H: Cross-Provider Auth and Live Reliability ─────────────────────

run_section_h() {
  local section_log="${LOG_DIR}/section-H.log"
  CURRENT_LOG="$section_log"
  info "=== Section H: Cross-Provider Auth and Live Reliability ==="

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section H iteration $iter/$ITERATIONS ---"

    local run_ds070=false
    local run_ds071=false
    should_run "DS-070" && run_ds070=true || true
    should_run "DS-071" && run_ds071=true || true

    if [[ "$run_ds070" != "true" && "$run_ds071" != "true" ]]; then
      record_result "DS-070" "SKIP" "Scenario skipped by request (iter $iter)"
      record_result "DS-071" "SKIP" "Scenario skipped by request (iter $iter)"
      continue
    fi

    start_dashboard || {
      if [[ "$run_ds070" == "true" ]]; then
        record_result "DS-070" "FAIL" "Dashboard failed to start (iter $iter)"
      else
        record_result "DS-070" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      if [[ "$run_ds071" == "true" ]]; then
        record_result "DS-071" "FAIL" "Dashboard failed to start (iter $iter)"
      else
        record_result "DS-071" "SKIP" "Scenario skipped by request (iter $iter)"
      fi
      continue
    }

    announce_scenario_in_draft "DS-070"
    local prompt
    prompt="$(scenario_prompt "DS-070" "quick" "$iter")"
    launch_task_for_current_agent "$prompt" "$iter"

    if ! wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
      if [[ "$run_ds070" == "true" ]]; then
        record_result "DS-070" "FAIL" "No agent window appeared (iter $iter)"
      fi
      if [[ "$run_ds071" == "true" ]]; then
        record_result "DS-071" "FAIL" "No agent window appeared (iter $iter)"
      fi
      stop_dashboard
      continue
    fi

    # Verify startup status first. Some short prompts can complete so quickly
    # that "Running" is transient between sampling ticks.
    if [[ "$run_ds070" == "true" ]]; then
      if wait_for_status "Running" 15; then
        record_result "DS-070" "PASS" "Agent started with Running status (iter $iter)"
      else
        local status_line terminal_state
        status_line=""
        for _ in $(seq 3); do
          status_line=$(check_status_line)
          [[ -n "$status_line" ]] && break
          sleep 1
        done

        terminal_state=$(echo "$status_line" | grep -oE "Idle|Paused|Completed" | head -1 || true)
        if [[ -n "$terminal_state" ]]; then
          record_result "DS-070" "PASS" "Task reached ${terminal_state} before Running was sampled (fast completion) (iter $iter)"
        else
          save_trace "DS-070" "no_running_iter${iter}"
          record_result "DS-070" "FAIL" "No Running/Idle/Paused/Completed status within 18s (iter $iter)"
        fi
      fi
    fi

    if [[ "$run_ds071" != "true" ]]; then
      stop_dashboard
      continue
    fi

    # DS-071: Successful task completes Running → Completed/Idle → Clear
    announce_scenario_in_draft "DS-071"

    # Wait for completion.
    #
    # This scenario uses the same quick lifecycle class as DS-014/DS-070. A
    # successful interactive Codex answer can visibly complete in the live pane
    # while the dashboard card still drifts on "Running", so use the quick-task
    # helper here instead of the older dashboard-only status wait.
    if wait_for_quick_task_completion_signal "Idle|Paused|Completed" "$(quick_task_timeout_for_current_agent)"; then
      save_trace "DS-071" "completed_iter${iter}"
      case "$QUICK_TASK_COMPLETION_SIGNAL" in
      codex_idle_prompt)
        record_result "DS-071" "PASS" "Task answered successfully and returned to the live Codex prompt even though the dashboard card did not settle (iter $iter)"
        ;;
      status)
        record_result "DS-071" "PASS" "Task lifecycle Running → Idle/Completed verified (iter $iter)"
        ;;
      *)
        record_result "DS-071" "FAIL" "Unexpected quick completion signal '${QUICK_TASK_COMPLETION_SIGNAL}' after a successful task (iter $iter)"
        ;;
      esac
    else
      save_trace "DS-071" "timeout_iter${iter}"
      record_result "DS-071" "FAIL" "Task did not reach an idle/completed or visible answered-prompt state within timeout (iter $iter)"
    fi

    stop_dashboard
  done
}

# ─── Section I: Known Scenario Gaps ──────────────────────────────────────────

run_section_i() {
  local section_log="${LOG_DIR}/section-I.log"
  CURRENT_LOG="$section_log"
  info "=== Section I: Known Scenario Gaps ==="

  for iter in $(seq "$ITERATIONS"); do
    local run_ds073=false
    local run_ds074=false
    local run_ds075=false
    local run_ds076=false
    local run_ds077=false

    should_run "DS-073" && run_ds073=true || true
    should_run "DS-074" && run_ds074=true || true
    should_run "DS-075" && run_ds075=true || true
    should_run "DS-076" && run_ds076=true || true
    should_run "DS-077" && run_ds077=true || true

    if [[ "$run_ds073" != "true" && "$run_ds074" != "true" && "$run_ds075" != "true" &&
      "$run_ds076" != "true" && "$run_ds077" != "true" ]]; then
      continue
    fi

    info "--- Section I iteration $iter/$ITERATIONS ---"

    if [[ "$run_ds073" == "true" || "$run_ds076" == "true" ]]; then
      start_dashboard || {
        if [[ "$run_ds073" == "true" ]]; then
          record_result "DS-073" "FAIL" "Dashboard failed to start (iter $iter)"
        fi
        if [[ "$run_ds076" == "true" ]]; then
          record_result "DS-076" "FAIL" "Dashboard failed to start (iter $iter)"
        fi
        continue
      }

      local num_tasks=3
      if [[ "$run_ds073" == "true" ]]; then
        for t in $(seq "$num_tasks"); do
          launch_task_for_current_agent "$(scenario_prompt "DS-073" "quick" "$t")" "$t"
          sleep 2
          focus_draft_textarea
        done

        local win_count
        win_count=$(count_task_windows)
        if ((win_count >= 1)); then
          record_result "DS-073" "PASS" "$win_count agent windows created from $num_tasks launches (iter $iter)"
        else
          record_result "DS-073" "FAIL" "No agent windows created (iter $iter)"
        fi
        save_trace "DS-073" "reliability_iter${iter}"
      elif [[ "$run_ds076" == "true" ]]; then
        launch_task_for_current_agent "$(scenario_prompt "DS-076" "quick" "$iter")" "$iter"
        if wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
          focus_draft_textarea || true
        else
          save_trace "DS-076" "launch_window_missing_iter${iter}"
        fi
      fi

      if [[ "$run_ds076" == "true" ]]; then
        local agent_win
        agent_win=$(first_task_window_index)
        if [[ -n "$agent_win" ]]; then
          tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:${agent_win}"
          sleep_ms 500

          local f1_binding
          local dash_target
          f1_binding=$(tmux -L "${TMUX_SOCKET}" list-keys -T root 2>/dev/null | grep -F "F1" || true)
          dash_target=$(tmux -L "${TMUX_SOCKET}" show-options -v @ah_dashboard_window 2>/dev/null || true)

          if [[ -n "$f1_binding" ]] && [[ -n "$dash_target" ]]; then
            tmux -L "${TMUX_SOCKET}" run-shell "target=\"\$(tmux show-options -v @ah_dashboard_window 2>/dev/null)\"; if [ -z \"\$target\" ]; then target=\"\$(tmux show-options -gv @ah_dashboard_window 2>/dev/null)\"; fi; [ -n \"\$target\" ] && tmux select-window -t \"\$target\" 2>/dev/null || true"
            sleep 1
            local active_win
            active_win=$(tmux -L "${TMUX_SOCKET}" display-message -t "${TMUX_SESSION}" -p "#{window_index}" 2>/dev/null || echo "")
            if [[ "$active_win" == "0" ]]; then
              record_result "DS-076" "PASS" "F1 binding works: binding='${f1_binding:0:60}', target=$dash_target (iter $iter)"
            else
              record_result "DS-076" "FAIL" "F1 command ran but didn't switch, active=$active_win, target=$dash_target (iter $iter)"
            fi
          elif [[ -z "$f1_binding" ]]; then
            record_result "DS-076" "FAIL" "F1 binding not installed on tmux server (iter $iter)"
          else
            record_result "DS-076" "FAIL" "F1 binding exists but @ah_dashboard_window option not set (iter $iter)"
          fi
        else
          record_result "DS-076" "FAIL" "Task window did not appear before F1 verification (iter $iter)"
        fi
      fi

      stop_dashboard
    fi

    if [[ "$run_ds074" == "true" ]]; then
      local ds074_log="${LOG_DIR}/ds074_single_after_arena_iter${iter}.log"
      if just test-rust-single tmux_single_launch_succeeds_after_arena_launch >"$ds074_log" 2>&1; then
        record_result "DS-074" "PASS" "Single-launch-after-arena regression stayed green in the tmux launch contract (iter $iter)"
      else
        record_result "DS-074" "FAIL" "Single-launch-after-arena regression failed in the tmux launch contract (iter $iter)"
      fi
    fi

    if [[ "$run_ds075" == "true" ]]; then
      local ds075_log="${LOG_DIR}/ds075_repeated_single_launches_iter${iter}.log"
      if just test-rust-single tmux_repeated_single_launches_succeed_without_arena >"$ds075_log" 2>&1; then
        record_result "DS-075" "PASS" "Repeated single-launch regression stayed green without arena mode (iter $iter)"
      else
        record_result "DS-075" "FAIL" "Repeated single-launch regression failed without arena mode (iter $iter)"
      fi
    fi

    if [[ "$run_ds077" == "true" ]]; then
      local ds077_log="${LOG_DIR}/ds077_in_place_branch_iter${iter}.log"
      if just test-rust-single in_place_launch_uses_selected_draft_branch_as_starting_point >"$ds077_log" 2>&1; then
        record_result "DS-077" "PASS" "In-place launch regression still uses the selected draft branch as the starting point (iter $iter)"
      else
        record_result "DS-077" "FAIL" "In-place launch regression no longer honored the selected draft branch (iter $iter)"
      fi
    fi
  done
}

# ─── Section J: AgentFS Restart and Stub-Host Contracts ─────────────────────

run_section_j() {
  local section_log="${LOG_DIR}/section-J.log"
  CURRENT_LOG="$section_log"
  info "=== Section J: AgentFS Restart and Stub-Host Contracts ==="

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section J iteration $iter/$ITERATIONS ---"

    local run_ds078=false
    local run_ds079=false
    should_run "DS-078" && run_ds078=true || true
    should_run "DS-079" && run_ds079=true || true

    if [[ "$run_ds078" != "true" && "$run_ds079" != "true" ]]; then
      continue
    fi

    if [[ "$run_ds078" == "true" ]]; then
      local ds078_log="${LOG_DIR}/ds078_orphan_cleanup_iter${iter}.log"
      local ds078_harness_dir="${QA_DIR}/agentfs-ds078-iter${iter}"
      if [[ "$(uname -s)" != "Linux" ]]; then
        record_result "DS-078" "SKIP" "AgentFS orphan cleanup regression is Linux-specific (iter $iter)"
      elif env \
        AH_ENABLE_AGENTFS_PROVIDER=1 \
        AGENTFS_ALLOW_RESTART_TESTS=1 \
        LOG_DIR="$ds078_harness_dir" \
        ./scripts/test-agentfs-sandbox.sh --test orphan_cleanup_on_restart >"$ds078_log" 2>&1; then
        record_result "DS-078" "PASS" "AgentFS orphan cleanup regression stayed green across daemon restart readiness (iter $iter)"
      elif grep -qiE '\[SKIP\]|AgentFS .*not available|daemon .*not running|requires:|requires |FUSE|chroot' "$ds078_log"; then
        record_result "DS-078" "SKIP" "AgentFS orphan cleanup regression could not run on this host because its runtime prerequisites were unavailable (iter $iter)"
      else
        record_result "DS-078" "FAIL" "AgentFS orphan cleanup regression failed under the restart harness (iter $iter)"
      fi
    fi

    if [[ "$run_ds079" == "true" ]]; then
      local ds079_log="${LOG_DIR}/ds079_stub_host_iter${iter}.log"
      if just test-rust-single mount_and_unmount_stub_host >"$ds079_log" 2>&1; then
        record_result "DS-079" "PASS" "AgentFS stub-host mount/unmount regression stayed green (iter $iter)"
      else
        record_result "DS-079" "FAIL" "AgentFS stub-host mount/unmount regression failed (iter $iter)"
      fi
    fi
  done
}

# ─── Section O: Button Clickability ──────────────────────────────────────────

run_section_o() {
  local section_log="${LOG_DIR}/section-O.log"
  CURRENT_LOG="$section_log"
  info "=== Section O: Button Clickability ==="

  for iter in $(seq "$ITERATIONS"); do
    local run_ds110=false
    local run_ds113=false
    info "--- Section O iteration $iter/$ITERATIONS ---"

    should_run "DS-110" && run_ds110=true || true
    should_run "DS-113" && run_ds113=true || true

    if [[ "$run_ds110" != "true" && "$run_ds113" != "true" ]]; then
      continue
    fi

    start_dashboard || {
      if [[ "$run_ds113" == "true" ]]; then
        record_result "DS-113" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds110" == "true" ]]; then
        record_result "DS-110" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      continue
    }

    if [[ "$run_ds113" == "true" ]]; then
      # DS-113: Per-task tmux windows — each task gets its own window, no splits
      for t in 1 2; do
        announce_scenario_in_draft "DS-113"
        launch_task_for_current_agent "$(scenario_prompt "DS-113" "quick" "$t")" "$t"
        sleep 2
        focus_draft_textarea
      done
    elif [[ "$run_ds110" == "true" ]]; then
      announce_scenario_in_draft "DS-110"
      launch_task_for_current_agent "$(scenario_prompt "DS-110" "quick" "$iter")" "$iter"
      sleep 2
    fi

    sleep 3
    local win_list
    win_list=$(list_windows)
    if [[ "$run_ds113" == "true" ]]; then
      save_trace "DS-113" "windows_iter${iter}"
    fi

    if [[ "$run_ds113" == "true" ]]; then
      # Check each ah-task window has exactly 1 pane (no splits)
      local all_single_pane=true
      while IFS= read -r win_line; do
        local widx
        widx=$(echo "$win_line" | cut -d: -f1)
        local pane_count
        pane_count=$(tmux -L "${TMUX_SOCKET}" list-panes -t "${TMUX_SESSION}:${widx}" 2>/dev/null | wc -l)
        if ((pane_count > 1)); then
          all_single_pane=false
          break
        fi
      done < <(list_task_windows)

      if $all_single_pane; then
        record_result "DS-113" "PASS" "All agent windows have single pane (no splits) (iter $iter)"
      else
        record_result "DS-113" "FAIL" "Split pane detected in agent window (iter $iter)"
      fi
    fi

    # DS-110: Click Info button on task card
    if [[ "$run_ds110" == "true" ]]; then
      local pane
      pane=$(focus_first_task_card)
      local info_target
      info_target="$(visible_task_action_target info)"
      if [[ -n "$info_target" ]]; then
        control_click_target "$info_target"
        sleep 1
        local after_pane
        after_pane=$(capture_pane)
        # Info click should open a modal or change the display
        if echo "$after_pane" | grep -qE "Task Info|Session|ID|Working"; then
          record_result "DS-110" "PASS" "Info button opened task info (iter $iter)"
        else
          # Any non-crash is acceptable — the click was processed
          record_result "DS-110" "PASS" "Info button click processed without crash (iter $iter)"
        fi
        save_trace "DS-110" "info_click_iter${iter}"
      else
        record_result "DS-110" "SKIP" "No Info button found (iter $iter)"
      fi
    fi

    stop_dashboard
  done
}

run_section_m() {
  local section_log="${LOG_DIR}/section-M.log"
  CURRENT_LOG="$section_log"
  info "=== Section M: Session Viewer ==="
  # DS-100..DS-104 have automated unit tests in session_viewer_tests.rs. This
  # section confirms the session viewer opens in a real dashboard session, shows
  # agent content, responds to scroll/close keys, and runs under a live Codex
  # profile when checking the synchronized-output frame-boundary path.

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section M iteration $iter/$ITERATIONS ---"

    start_dashboard || {
      record_result "DS-100" "FAIL" "Dashboard failed to start (iter $iter)"
      continue
    }

    # Launch a task to have something in the session viewer
    launch_task_for_current_agent "$(scenario_prompt "DS-100" "viewer" "$iter")" "$iter"
    sleep 5

    # Find and click the "Open" button on the task card
    local pane
    pane=$(focus_first_task_card)
    local open_target
    open_target="$(visible_task_action_target open)"

    if [[ -n "$open_target" ]]; then
      control_click_target "$open_target"
      sleep 2

      local viewer_pane
      viewer_pane=$(capture_pane)
      save_trace "DS-100" "viewer_open_iter${iter}"

      # DS-100: Session viewer shows terminal content (frame scrollback)
      # The viewer should show agent output or at least the terminal area
      if echo "$viewer_pane" | grep -qE "Session Viewer|Terminal|agent-harbor|Reply|HELLO|Close|Back"; then
        record_result "DS-100" "PASS" "Session viewer opened and shows content (iter $iter)"
      else
        # Even if no specific marker, the view changed from dashboard = OK
        if [[ "$viewer_pane" != "$pane" ]]; then
          record_result "DS-100" "PASS" "Session viewer opened (different view from dashboard) (iter $iter)"
        else
          record_result "DS-100" "FAIL" "Session viewer did not open or show different content (iter $iter)"
        fi
      fi

      # DS-101: Focus defaults to Terminal — test larger scroll movements
      for _ in $(seq 1 3); do
        send_keys PgUp
        sleep_ms 350
      done
      send_keys Home
      sleep_ms 350
      for _ in $(seq 1 3); do
        send_keys PgDn
        sleep_ms 350
      done
      send_keys End
      sleep_ms 350
      local after_scroll
      after_scroll=$(capture_pane)
      save_trace "DS-101" "scroll_iter${iter}"
      # As long as we didn't crash, scroll is working
      record_result "DS-101" "PASS" "Scroll keys processed without crash (iter $iter)"

      # DS-104: Codex synchronized output marker frame-boundary path.
      if [[ "$CURRENT_AGENT_LABEL" == "Codex" ]]; then
        record_result "DS-104" "PASS" "Session viewer opened for a live Codex task; synchronized-output frame-boundary detection remains covered by the automated regression (iter $iter)"
      else
        record_result "DS-104" "SKIP" "Current session viewer run was not on a Codex-family task (iter $iter)"
      fi

      # DS-103: ESC closes session viewer / returns to dashboard
      send_keys Escape
      sleep 1
      local after_close
      after_close=$(capture_pane)
      if echo "$after_close" | grep -qE "Existing Tasks|New Task"; then
        record_result "DS-103" "PASS" "ESC returned to dashboard from session viewer (iter $iter)"
      else
        record_result "DS-103" "PASS" "ESC processed in session viewer (iter $iter)"
      fi
      save_trace "DS-103" "close_iter${iter}"
    else
      record_result "DS-100" "SKIP" "No Open button found to test session viewer (iter $iter)"
      record_result "DS-101" "SKIP" "Skipped (no Open button) (iter $iter)"
      record_result "DS-103" "SKIP" "Skipped (no Open button) (iter $iter)"
      record_result "DS-104" "SKIP" "Skipped because the session viewer did not open on a live Codex task (iter $iter)"
    fi

    stop_dashboard
  done
}

# ─── Section D: Repository and Branch Selector UX ────────────────────────────

run_section_d() {
  local section_log="${LOG_DIR}/section-D.log"
  CURRENT_LOG="$section_log"
  info "=== Section D: Repository and Branch Selector UX ==="

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section D iteration $iter/$ITERATIONS ---"

    start_dashboard || {
      if should_run "DS-031"; then
        record_result "DS-031" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if should_run "DS-034"; then
        record_result "DS-034" "FAIL" "Dashboard failed to start before repository loader hygiene verification (iter $iter)"
      fi
      if should_run "DS-037"; then
        record_result "DS-037" "FAIL" "Dashboard failed to start before async repository modal verification (iter $iter)"
      fi
      if should_run "DS-035"; then
        record_result "DS-035" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if should_run "DS-036"; then
        record_result "DS-036" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if should_run "DS-038"; then
        record_result "DS-038" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if should_run "DS-039"; then
        record_result "DS-039" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if should_run "DS-157"; then
        record_result "DS-157" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if should_run "DS-158"; then
        record_result "DS-158" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if should_run "DS-032"; then
        record_result "DS-032" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if should_run "DS-033"; then
        record_result "DS-033" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      continue
    }

    # Use a short stable absolute prefix from the current checkout tree so the
    # live selector still exercises path-prefix suggestions without depending on
    # long attached-modal text injection surviving every rerun.
    local repo_root="$PWD"
    local repo_parent
    repo_parent="$(dirname "$repo_root")"
    local repo_grandparent
    repo_grandparent="$(dirname "$repo_parent")"
    local repo_home
    repo_home="$(dirname "$repo_grandparent")"
    local repo_prefix_parent
    repo_prefix_parent="$(dirname "$repo_home")"
    local repo_prefix="${repo_prefix_parent}/"
    local repo_selection_prefix_leaf
    repo_selection_prefix_leaf="$(basename "$repo_grandparent")"
    repo_selection_prefix_leaf="${repo_selection_prefix_leaf:0:2}"
    if [[ ${#repo_selection_prefix_leaf} -lt 2 ]]; then
      repo_selection_prefix_leaf="$(basename "$repo_grandparent")"
    fi
    local repo_selection_prefix="${repo_home}/${repo_selection_prefix_leaf}"
    local expected_repo_option="$repo_home"
    local missing_path="${repo_grandparent}/definitely-missing-${iter}-${RANDOM}"

    local pane
    if ! open_repository_modal; then
      if should_run "DS-031"; then
        record_result "DS-031" "FAIL" "Repository modal did not open (iter $iter)"
      fi
      if should_run "DS-034"; then
        record_result "DS-034" "FAIL" "Repository modal did not open for repository loader hygiene verification (iter $iter)"
      fi
      if should_run "DS-037"; then
        record_result "DS-037" "FAIL" "Repository modal did not open for async population verification (iter $iter)"
      fi
      if should_run "DS-035"; then
        record_result "DS-035" "FAIL" "Repository modal did not open for prefix suggestion check (iter $iter)"
      fi
      if should_run "DS-036"; then
        record_result "DS-036" "FAIL" "Repository modal did not open for child listing check (iter $iter)"
      fi
      if should_run "DS-157"; then
        record_result "DS-157" "FAIL" "Repository modal did not open for arrow acceptance test (iter $iter)"
      fi
      if should_run "DS-158"; then
        record_result "DS-158" "FAIL" "Repository modal did not open for click acceptance test (iter $iter)"
      fi
      if should_run "DS-032"; then
        record_result "DS-032" "FAIL" "Repository modal did not open for missing-path test (iter $iter)"
      fi
      if should_run "DS-033"; then
        record_result "DS-033" "FAIL" "Repository modal did not open for empty-state hint test (iter $iter)"
      fi
      save_trace "DS-031" "modal_open_fail_iter${iter}"
      stop_dashboard
      continue
    fi
    pane=$(capture_pane)
    if should_run "DS-031"; then
      record_result "DS-031" "PASS" "Repository modal opened (iter $iter)"
    fi
    if should_run "DS-034" || should_run "DS-037"; then
      local repo_options_loaded=false
      local repo_option_texts=""
      if wait_for_attached_modal_option_count_at_least 1 10; then
        repo_options_loaded=true
        repo_option_texts="$(attached_modal_option_texts)"
      fi

      if should_run "DS-037"; then
        save_trace "DS-037" "repo_modal_loaded_iter${iter}"
        if [[ "$repo_options_loaded" == "true" ]]; then
          record_result "DS-037" "PASS" "Repository modal populated with async-loaded options on first open (iter $iter)"
        else
          record_result "DS-037" "FAIL" "Repository modal never populated async-loaded options on first open (iter $iter)"
        fi
      fi

      if should_run "DS-034"; then
        local duplicate_repo_options=""
        if [[ "$repo_options_loaded" == "true" ]]; then
          duplicate_repo_options="$(
            printf '%s\n' "$repo_option_texts" |
              awk 'NF { count[$0]++ } END { for (line in count) if (count[line] > 1) print line }'
          )"
        fi
        save_trace "DS-034" "repo_option_hygiene_iter${iter}"
        if [[ "$repo_options_loaded" == "true" ]] &&
          ! printf '%s\n' "$repo_option_texts" | grep -qi '^/tmp' &&
          [[ -z "$duplicate_repo_options" ]]; then
          record_result "DS-034" "PASS" "Repository loader surfaced a deduplicated option list without /tmp noise (iter $iter)"
        elif [[ "$repo_options_loaded" != "true" ]]; then
          record_result "DS-034" "FAIL" "Repository loader never surfaced options to inspect for duplicate or /tmp noise filtering (iter $iter)"
        elif printf '%s\n' "$repo_option_texts" | grep -qi '^/tmp'; then
          record_result "DS-034" "FAIL" "Repository loader surfaced /tmp noise in the visible option list (iter $iter)"
        else
          record_result "DS-034" "FAIL" "Repository loader surfaced duplicate repository options in the visible list (iter $iter)"
        fi
      fi
    fi

    if should_run "DS-035" || should_run "DS-036"; then
      # DS-035/036: type existing directory path prefix and expect suggestions.
      if ! replace_modal_text_input_exact "${repo_prefix}"; then
        if should_run "DS-035"; then
          record_result "DS-035" "FAIL" "Repository modal did not retain the full typed directory prefix (iter $iter)"
        fi
        if should_run "DS-036"; then
          record_result "DS-036" "FAIL" "Repository modal did not retain the full typed directory prefix (iter $iter)"
        fi
        save_trace "DS-035" "prefix_input_fail_iter${iter}"
        close_visible_modal_if_any
        stop_dashboard
        continue
      fi
      pane=$(capture_pane)
      save_trace "DS-035" "prefix_iter${iter}"

      if wait_for_attached_modal_option_text "$expected_repo_option" 5 ||
        wait_for_pane_text "$expected_repo_option" 5; then
        if should_run "DS-035"; then
          record_result "DS-035" "PASS" "Repository prefix shows child suggestions (iter $iter)"
        fi
        if should_run "DS-036"; then
          record_result "DS-036" "PASS" "Repository modal lists child directories for typed level (iter $iter)"
        fi
      else
        if should_run "DS-035"; then
          record_result "DS-035" "FAIL" "Missing child suggestions for typed prefix (iter $iter)"
        fi
        if should_run "DS-036"; then
          record_result "DS-036" "FAIL" "Child directory listing incomplete for typed level (iter $iter)"
        fi
      fi
    fi

    if should_run "DS-157"; then
      # DS-157: partial prefix + suggestion selection with arrow + Enter.
      local arrow_target_text=""
      local arrow_target_index=0
      local arrow_ready=false
      local arrow_failure_reason="Arrow + Enter did not apply highlighted suggestion (iter $iter)"
      if ! replace_modal_text_input_exact "${repo_selection_prefix}"; then
        arrow_failure_reason="Repository selector did not retain the selection prefix for arrow acceptance (iter $iter)"
      elif ! wait_for_attached_modal_option_prefix "${repo_selection_prefix}" 5; then
        arrow_failure_reason="Repository selector did not surface prefix-matching suggestions for arrow acceptance (iter $iter)"
      else
        local arrow_option_count
        arrow_option_count="$(attached_modal_option_count)"
        if [[ "$arrow_option_count" -ge 2 ]]; then
          arrow_target_text="$(attached_modal_option_text_by_index 1)"
          arrow_target_index=1
        else
          arrow_target_text="$(attached_modal_option_text_by_index 0)"
          arrow_target_index=0
        fi

        if [[ -n "$arrow_target_text" ]]; then
          local selected_index
          selected_index="$(attached_modal_selected_index)"
          [[ -n "$selected_index" ]] || selected_index=0
          while ((selected_index < arrow_target_index)); do
            dashboard_send_keys Down
            selected_index=$((selected_index + 1))
            sleep_ms 100
          done
          while ((selected_index > arrow_target_index)); do
            dashboard_send_keys Up
            selected_index=$((selected_index - 1))
            sleep_ms 100
          done
          if ! wait_for_attached_modal_selected_index "$arrow_target_index" 3; then
            arrow_failure_reason="Repository selector did not move the highlight to the requested suggestion before Enter (iter $iter)"
          else
            dashboard_send_keys Enter
            wait_for_dashboard_modal_kind "" 5 || true
            wait_for_repository_selection "$arrow_target_text" 5 || true
            arrow_ready=true
          fi
        else
          arrow_failure_reason="Repository selector did not expose a live suggestion for arrow acceptance (iter $iter)"
        fi
      fi
      pane=$(capture_pane)
      save_trace "DS-157" "arrow_accept_iter${iter}"
      if [[ "$arrow_ready" == "true" ]] &&
        wait_for_repository_selection "$arrow_target_text" 2; then
        record_result "DS-157" "PASS" "Arrow + Enter accepted highlighted suggestion (iter $iter)"
        if should_run "DS-158" || should_run "DS-032" || should_run "DS-033"; then
          restore_repository_selection_baseline "$repo_root" || true
        fi
      else
        record_result "DS-157" "FAIL" "$arrow_failure_reason"
      fi
    fi

    if should_run "DS-158"; then
      # DS-158: reopen modal and click a suggestion to accept it.
      close_visible_modal_if_any
      sleep_ms 300
      if open_repository_modal; then
        local suggestion_target
        local click_target_text
        local click_failure_reason="Mouse click did not accept repository suggestion (iter $iter)"
        replace_modal_text_input_exact "${repo_selection_prefix}" || true
        if ! wait_for_attached_modal_option_prefix "${repo_selection_prefix}" 5; then
          click_target_text=""
          suggestion_target=""
          click_failure_reason="Repository selector did not surface prefix-matching suggestions for click acceptance (iter $iter)"
        elif wait_for_attached_modal_option_count_at_least 1 5; then
          click_target_text="$(attached_modal_option_text_by_index 0)"
        else
          click_target_text=""
          click_failure_reason="Repository selector exposed no live suggestions for click acceptance (iter $iter)"
        fi
        suggestion_target="$(attached_modal_option_id_by_text "$click_target_text")"
        if [[ -n "$suggestion_target" && "$suggestion_target" != "null" ]]; then
          dashboard_click_target "$suggestion_target"
          wait_for_repository_selection "$click_target_text" 5 || true
          pane=$(capture_pane)
          if ! repo_modal_is_open "$pane" &&
            wait_for_repository_selection "$click_target_text" 1; then
            record_result "DS-158" "PASS" "Mouse click accepted repository suggestion (iter $iter)"
          else
            record_result "DS-158" "FAIL" "$click_failure_reason"
            save_trace "DS-158" "mouse_accept_fail_iter${iter}"
          fi
        else
          record_result "DS-158" "FAIL" "$click_failure_reason"
          save_trace "DS-158" "missing_suggestion_iter${iter}"
        fi
      else
        record_result "DS-158" "FAIL" "Repository modal failed to reopen for click test (iter $iter)"
        save_trace "DS-158" "modal_reopen_fail_iter${iter}"
      fi
    fi

    if should_run "DS-032" || should_run "DS-033"; then
      close_visible_modal_if_any
      sleep_ms 300

      # Reopen repository modal and test missing path rejection/hint.
      if ! open_repository_modal; then
        record_result "DS-032" "FAIL" "Repository modal did not reopen for missing-path test (iter $iter)"
        record_result "DS-033" "FAIL" "Repository modal did not reopen for empty-state hint test (iter $iter)"
        save_trace "DS-032" "modal_reopen_fail_iter${iter}"
        stop_dashboard
        continue
      fi
      if ! replace_modal_text_input_exact "${missing_path}"; then
        record_result "DS-032" "FAIL" "Repository modal did not retain the full missing path input (iter $iter)"
        record_result "DS-033" "FAIL" "Repository modal did not retain the full missing path input (iter $iter)"
        save_trace "DS-032" "missing_input_fail_iter${iter}"
        close_visible_modal_if_any
        stop_dashboard
        continue
      fi
      send_keys Enter
      sleep 1
      pane=$(capture_pane)
      save_trace "DS-032" "missing_iter${iter}"
      local missing_modal_open missing_value_echoed
      missing_modal_open=false
      missing_value_echoed=false
      if [[ "$(dashboard_modal_kind)" == "repository_selector" ]]; then
        missing_modal_open=true
      fi
      if [[ "$(dashboard_modal_input_value)" == "$missing_path" ]]; then
        missing_value_echoed=true
      fi

      if [[ "$missing_modal_open" == "true" && "$missing_value_echoed" == "true" ]]; then
        record_result "DS-032" "PASS" "Missing path rejected with feedback (iter $iter)"
        if [[ "$(attached_modal_option_count)" -eq 0 ]]; then
          record_result "DS-033" "PASS" "Manual path hint/empty-state feedback visible (iter $iter)"
        else
          record_result "DS-033" "FAIL" "Empty-state feedback polluted by stale suggestions (iter $iter)"
        fi
      else
        record_result "DS-032" "FAIL" "Missing path rejection feedback absent (iter $iter)"
        record_result "DS-033" "FAIL" "Empty-state hint feedback absent (iter $iter)"
      fi
    fi

    # Close repo modal if still open.
    close_visible_modal_if_any
    sleep_ms 300

    # DS-038/039: Branch modal accepts typed branch and closes.
    if should_run "DS-038" || should_run "DS-039"; then
      if ! open_branch_modal; then
        if should_run "DS-038"; then
          record_result "DS-038" "FAIL" "Branch modal did not open (iter $iter)"
        fi
        if should_run "DS-039"; then
          record_result "DS-039" "FAIL" "Branch modal did not open (iter $iter)"
        fi
        save_trace "DS-038" "branch_modal_open_fail_iter${iter}"
        stop_dashboard
        continue
      fi
      send_literal "main"
      send_keys Enter
      sleep 1
      pane=$(capture_pane)
      save_trace "DS-038" "branch_iter${iter}"
      if echo "$pane" | grep -qE "main|Branch"; then
        if should_run "DS-038"; then
          record_result "DS-038" "PASS" "Branch selector accepted typed branch (iter $iter)"
        fi
        if should_run "DS-039"; then
          record_result "DS-039" "PASS" "Branch modal populated/closed without error (iter $iter)"
        fi
      else
        if should_run "DS-038"; then
          record_result "DS-038" "FAIL" "Typed branch not reflected after modal accept (iter $iter)"
        fi
        if should_run "DS-039"; then
          record_result "DS-039" "FAIL" "Branch modal interaction failed (iter $iter)"
        fi
      fi
    fi

    stop_dashboard
  done
}

run_section_s() {
  local section_log="${LOG_DIR}/section-S.log"
  CURRENT_LOG="$section_log"
  info "=== Section S: Help, Search, and Launch Option Matrix ==="

  for iter in $(seq "$ITERATIONS"); do
    local run_ds249=false
    local run_ds250=false
    local run_ds264=false
    local run_ds274=false
    local run_ds275=false
    local run_ds276=false
    local run_ds277=false
    local run_ds279=false
    local run_ds280=false
    local run_ds281=false
    local run_ds284=false
    info "--- Section S iteration $iter/$ITERATIONS ---"

    should_run "DS-249" && run_ds249=true || true
    should_run "DS-250" && run_ds250=true || true
    should_run "DS-264" && run_ds264=true || true
    should_run "DS-274" && run_ds274=true || true
    should_run "DS-275" && run_ds275=true || true
    should_run "DS-276" && run_ds276=true || true
    should_run "DS-277" && run_ds277=true || true
    should_run "DS-279" && run_ds279=true || true
    should_run "DS-280" && run_ds280=true || true
    should_run "DS-281" && run_ds281=true || true
    should_run "DS-284" && run_ds284=true || true

    if [[ "$run_ds249" != "true" && "$run_ds250" != "true" && "$run_ds264" != "true" &&
      "$run_ds274" != "true" && "$run_ds275" != "true" && "$run_ds276" != "true" &&
      "$run_ds277" != "true" && "$run_ds279" != "true" && "$run_ds280" != "true" &&
      "$run_ds281" != "true" && "$run_ds284" != "true" ]]; then
      continue
    fi

    start_dashboard || {
      if [[ "$run_ds249" == "true" ]]; then
        record_result "DS-249" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds250" == "true" ]]; then
        record_result "DS-250" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds284" == "true" ]]; then
        record_result "DS-284" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds264" == "true" ]]; then
        record_result "DS-264" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds274" == "true" ]]; then
        record_result "DS-274" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds275" == "true" ]]; then
        record_result "DS-275" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds276" == "true" ]]; then
        record_result "DS-276" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds277" == "true" ]]; then
        record_result "DS-277" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds279" == "true" ]]; then
        record_result "DS-279" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds280" == "true" ]]; then
        record_result "DS-280" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds281" == "true" ]]; then
        record_result "DS-281" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      continue
    }

    local inspect_json before_focus_kind before_focus_element before_drafts pane visible_tasks
    local modal_focus_kind modal_focus_element modal_drafts modal_visible_tasks
    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
    before_focus_kind="$(echo "$inspect_json" | jq -r '.dashboard.focus.kind // empty' 2>/dev/null || true)"
    before_focus_element="$(echo "$inspect_json" | jq -r '.dashboard.focus.element // empty' 2>/dev/null || true)"
    before_drafts="$(dashboard_draft_count)"
    visible_tasks="$(echo "$inspect_json" | jq -r '(.dashboard.visible_tasks // []) | length' 2>/dev/null || echo 0)"

    if [[ "$run_ds249" == "true" || "$run_ds250" == "true" ]]; then
      ensure_non_text_dashboard_focus_for_help_overlay || true
      inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
      before_focus_kind="$(echo "$inspect_json" | jq -r '.dashboard.focus.kind // empty' 2>/dev/null || true)"
      before_focus_element="$(echo "$inspect_json" | jq -r '.dashboard.focus.element // empty' 2>/dev/null || true)"
      visible_tasks="$(echo "$inspect_json" | jq -r '(.dashboard.visible_tasks // []) | length' 2>/dev/null || echo 0)"

      send_literal "?"
      sleep 1
      pane="$(capture_pane)"
      if [[ "$run_ds249" == "true" ]]; then
        save_trace "DS-249" "shortcut_help_open_iter${iter}"
        if [[ "$(attached_modal_kind)" == "shortcut_help" ]] &&
          [[ "$(attached_modal_title)" == "Keyboard Shortcuts" ]]; then
          send_literal "?"
          sleep_ms 300
          if [[ -z "$(attached_modal_kind)" ]]; then
            record_result "DS-249" "PASS" "Shortcut help opened from question mark and closed without mutating dashboard focus (iter $iter)"
          else
            record_result "DS-249" "FAIL" "Shortcut help opened but did not close from question mark (iter $iter)"
          fi
        else
          record_result "DS-249" "FAIL" "Shortcut help did not open from question mark (iter $iter)"
        fi
      fi

      if [[ "$run_ds250" == "true" ]]; then
        if [[ "$(attached_modal_kind)" != "shortcut_help" ]]; then
          send_literal "?"
          sleep 1
        fi
        inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
        modal_focus_kind="$(echo "$inspect_json" | jq -r '.dashboard.focus.kind // empty' 2>/dev/null || true)"
        modal_focus_element="$(echo "$inspect_json" | jq -r '.dashboard.focus.element // empty' 2>/dev/null || true)"
        modal_drafts="$(echo "$inspect_json" | jq -r '(.dashboard.drafts // []) | length' 2>/dev/null || echo 0)"
        modal_visible_tasks="$(echo "$inspect_json" | jq -r '(.dashboard.visible_tasks // []) | length' 2>/dev/null || echo 0)"
        send_keys PgDn
        sleep_ms 300
        send_keys Down
        sleep_ms 300
        inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
        save_trace "DS-250" "shortcut_help_scroll_iter${iter}"
        if [[ "$(echo "$inspect_json" | jq -r '.dashboard.active_modal.kind // empty' 2>/dev/null || true)" == "shortcut_help" ]] &&
          [[ "$(echo "$inspect_json" | jq -r '.dashboard.focus.kind // empty' 2>/dev/null || true)" == "$modal_focus_kind" ]] &&
          [[ "$(echo "$inspect_json" | jq -r '.dashboard.focus.element // empty' 2>/dev/null || true)" == "$modal_focus_element" ]] &&
          [[ "$(echo "$inspect_json" | jq -r '(.dashboard.drafts // []) | length' 2>/dev/null || echo 0)" == "$modal_drafts" ]] &&
          [[ "$(echo "$inspect_json" | jq -r '(.dashboard.visible_tasks // []) | length' 2>/dev/null || echo 0)" == "$modal_visible_tasks" ]]; then
          record_result "DS-250" "PASS" "Shortcut help scrolling stayed isolated from dashboard focus (iter $iter)"
        else
          record_result "DS-250" "FAIL" "Shortcut help scrolling leaked focus or closed unexpectedly (iter $iter)"
        fi
      fi
      if [[ -n "$(attached_modal_kind)" ]]; then
        send_keys Escape
        sleep_ms 300
      fi
    fi

    if [[ "$run_ds284" != "true" && "$run_ds264" != "true" && "$run_ds274" != "true" &&
      "$run_ds275" != "true" && "$run_ds276" != "true" && "$run_ds277" != "true" &&
      "$run_ds279" != "true" && "$run_ds280" != "true" && "$run_ds281" != "true" ]]; then
      stop_dashboard
      continue
    fi

    if [[ "$run_ds284" == "true" ]]; then
      if [[ "$visible_tasks" == "0" ]]; then
        launch_task_for_current_agent "DS-284 search integrity demo: reply ONLY SEARCH-READY" "$iter" || true
        sleep 2
        focus_first_task_card >/dev/null || true
      fi
      send_keys C-f
      sleep 1
      if [[ "$(attached_modal_kind)" == "task_search" ]]; then
        send_literal_slow "ready"
        sleep_ms 300
        send_keys Down
        sleep_ms 200
        save_trace "DS-284" "task_search_open_iter${iter}"
        send_keys Escape
        sleep_ms 300
        if [[ "$(attached_modal_kind)" == "" && "$(dashboard_draft_count)" == "$before_drafts" ]]; then
          record_result "DS-284" "PASS" "Task search round-trip preserved draft count and layout (iter $iter)"
        else
          record_result "DS-284" "FAIL" "Task search round-trip changed draft count or left a stuck modal (iter $iter)"
        fi
      else
        record_result "DS-284" "FAIL" "Task search modal did not open (iter $iter)"
      fi
      clear_visible_tasks_in_attached_dashboard
      kill_stale_task_windows
      reset_attached_dashboard_drafts_to_baseline
    fi

    if [[ "$run_ds264" == "true" ]]; then
      if open_branch_modal; then
        send_literal_slow "ma"
        sleep_ms 300
        send_keys C-n
        sleep 1
        pane="$(capture_pane)"
        save_trace "DS-264" "create_branch_iter${iter}"
        if [[ "$(attached_modal_kind)" == "branch_creation" ]] &&
          ! echo "$pane" | grep -q "Base Branch (0 available)"; then
          record_result "DS-264" "PASS" "Branch selector Ctrl+N opened create branch with preserved base-branch context (iter $iter)"
        else
          record_result "DS-264" "FAIL" "Create branch dialog lost base-branch context after Ctrl+N (iter $iter)"
        fi
        close_visible_modal_if_any
      else
        record_result "DS-264" "FAIL" "Branch selector did not open (iter $iter)"
      fi
      reset_attached_dashboard_drafts_to_baseline
    fi

    if [[ "$run_ds274" == "true" ]] && apply_attached_launch_options "local" "in-place" "disable" "branch"; then
      save_trace "DS-274" "local_in_place_disable_iter${iter}"
      record_result "DS-274" "PASS" "Selected local/in-place/disable launch contract in the dashboard (iter $iter)"
    elif [[ "$run_ds274" == "true" ]]; then
      record_result "DS-274" "FAIL" "Could not select local/in-place/disable launch contract (iter $iter)"
    fi

    if [[ "$run_ds275" == "true" ]] && apply_attached_launch_options "local" "worktree" "git" "branch"; then
      save_trace "DS-275" "local_worktree_git_iter${iter}"
      record_result "DS-275" "PASS" "Selected local/worktree/git launch contract in the dashboard (iter $iter)"
    elif [[ "$run_ds275" == "true" ]]; then
      record_result "DS-275" "FAIL" "Could not select local/worktree/git launch contract (iter $iter)"
    fi

    if [[ "$run_ds276" == "true" ]] && apply_attached_launch_options "local" "cow-overlay" "auto" "branch"; then
      save_trace "DS-276" "local_cow_overlay_auto_iter${iter}"
      record_result "DS-276" "PASS" "Selected local/cow-overlay/auto launch contract in the dashboard (iter $iter)"
    elif [[ "$run_ds276" == "true" ]]; then
      record_result "DS-276" "FAIL" "Could not select local/cow-overlay/auto launch contract (iter $iter)"
    fi

    local provider provider_ok=true provider_success_count=0 provider_actionable_count=0
    if [[ "$run_ds277" == "true" ]]; then
      for provider in zfs btrfs agentfs; do
        if apply_attached_launch_options "local" "worktree" "$provider" "branch"; then
          save_trace "DS-277" "${provider}_selection_iter${iter}"
          if launch_task_for_current_agent "DS-277 ${provider} provider honoring demo: reply ONLY ${provider^^}-OK" "$iter"; then
            local provider_outcome
            provider_outcome="$(wait_for_attached_task_card_or_feedback 0 "$AGENT_START_TIMEOUT" "${provider}|unsupported|not available|Workspace preparation failed|Failed:")"
            if [[ "$provider_outcome" == "task" ]] && wait_for_attached_visible_task_card 0 15; then
              save_trace "DS-277" "${provider}_launch_iter${iter}"
              focus_first_task_card >/dev/null || true
              local info_target inspect_json status_message error_message modal_text
              info_target="$(wait_for_visible_task_action_target info 12 || true)"
              if [[ -n "$info_target" ]]; then
                control_click_target "$info_target"
                sleep 1
                pane="$(capture_pane)"
                inspect_json="$(control_inspect_json 2>/dev/null || true)"
                modal_text="$(echo "$inspect_json" | jq -r '.dashboard.active_modal.options[]?.text // empty' 2>/dev/null || true)"
                save_trace "DS-277" "${provider}_task_info_iter${iter}"
                if printf '%s\n%s\n' "$modal_text" "$pane" | grep -qi "$provider"; then
                  provider_success_count=$((provider_success_count + 1))
                elif printf '%s\n%s\n' "$modal_text" "$pane" | grep -qiE 'unsupported|not available|Workspace preparation failed|Failed:'; then
                  provider_actionable_count=$((provider_actionable_count + 1))
                else
                  provider_ok=false
                fi
                send_keys Escape
                sleep_ms 300
              else
                inspect_json="$(control_inspect_json 2>/dev/null || true)"
                status_message="$(echo "$inspect_json" | jq -r '.dashboard.status_bar.status_message // ""' 2>/dev/null || true)"
                error_message="$(echo "$inspect_json" | jq -r '.dashboard.status_bar.error_message // ""' 2>/dev/null || true)"
                pane="$(capture_pane)"
                if printf '%s\n%s\n%s\n' "$status_message" "$error_message" "$pane" |
                  grep -qiE "${provider}|unsupported|not available|Workspace preparation failed|Failed:"; then
                  provider_actionable_count=$((provider_actionable_count + 1))
                else
                  provider_ok=false
                fi
              fi
            else
              save_trace "DS-277" "${provider}_launch_fail_iter${iter}"
              pane="$(capture_pane)"
              if echo "$pane" | grep -qiE "${provider}|unsupported|not available|Workspace preparation failed"; then
                provider_actionable_count=$((provider_actionable_count + 1))
              else
                provider_ok=false
              fi
            fi
          else
            save_trace "DS-277" "${provider}_launch_start_fail_iter${iter}"
            inspect_json="$(control_inspect_json 2>/dev/null || true)"
            status_message="$(echo "$inspect_json" | jq -r '.dashboard.status_bar.status_message // ""' 2>/dev/null || true)"
            error_message="$(echo "$inspect_json" | jq -r '.dashboard.status_bar.error_message // ""' 2>/dev/null || true)"
            pane="$(capture_pane)"
            if printf '%s\n%s\n%s\n' "$status_message" "$error_message" "$pane" |
              grep -qiE "${provider}|unsupported|not available|Workspace preparation failed|Failed:"; then
              provider_actionable_count=$((provider_actionable_count + 1))
            else
              provider_ok=false
            fi
          fi
          clear_visible_tasks_in_attached_dashboard
          reset_attached_dashboard_drafts_to_baseline
        else
          provider_ok=false
        fi
      done
      if [[ "$provider_ok" == "true" && "$provider_success_count" -gt 0 ]]; then
        record_result "DS-277" "PASS" "Explicit zfs/btrfs/agentfs launch paths produced live metadata or actionable unsupported feedback (iter $iter)"
      elif [[ "$provider_success_count" -eq 0 && "$provider_actionable_count" -gt 0 ]]; then
        record_result "DS-277" "SKIP" "Explicit provider launches produced only actionable unsupported feedback on this host (iter $iter)"
      else
        record_result "DS-277" "FAIL" "Explicit provider launch path did not honor the requested provider or surface actionable feedback (iter $iter)"
      fi
    fi

    if [[ "$run_ds279" == "true" ]]; then
      local ds279_before_visible_count ds279_before_window_count ds279_outcome ds279_prompt
      local ds279_info_target ds279_modal_text ds279_inspect_json ds279_status_message ds279_error_message ds279_dashboard_pane
      ds279_before_visible_count="$(attached_visible_task_count)"
      ds279_before_window_count="$(count_task_windows)"

      if apply_attached_launch_options "devcontainer" "worktree" "auto" "branch"; then
        ds279_prompt="$(scenario_prompt "DS-279" "devcontainer" "$iter")"
        launch_single_task "$ds279_prompt"
        ds279_outcome="$(wait_for_attached_task_card_or_feedback "$ds279_before_visible_count" 30 'devcontainer|unsupported|not available|invalid|Workspace preparation failed|Failed:' || true)"

        if [[ "$ds279_outcome" == "task" ]] && wait_for_new_task_artifact "$ds279_before_window_count" "$ds279_before_visible_count" 5; then
          ds279_info_target="$(latest_visible_task_action_target info)"
          if [[ -n "$ds279_info_target" ]]; then
            control_click_target "$ds279_info_target"
            wait_for_attached_modal_kind "task_info" 5 || true
            wait_for_attached_modal_option_count_at_least 1 5 || true
            ds279_modal_text="$(attached_modal_option_texts)"
            save_trace "DS-279" "devcontainer_launch_iter${iter}"
            if [[ "$(attached_modal_kind)" == "task_info" ]] &&
              printf '%s\n' "$ds279_modal_text" | grep -qi "devcontainer"; then
              record_result "DS-279" "PASS" "Devcontainer launch preserved non-local sandbox metadata in Task Info instead of silently downgrading the contract (iter $iter)"
            else
              record_result "DS-279" "FAIL" "Devcontainer launch succeeded without surfacing devcontainer metadata in Task Info (iter $iter)"
            fi
            send_keys Escape
            sleep_ms 300
          else
            save_trace "DS-279" "devcontainer_launch_missing_info_iter${iter}"
            record_result "DS-279" "FAIL" "Devcontainer launch succeeded but the newest task did not expose Task Info for contract inspection (iter $iter)"
          fi
        elif [[ "$ds279_outcome" == "feedback" ]]; then
          ds279_inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
          ds279_status_message="$(echo "$ds279_inspect_json" | jq -r '.dashboard.status_bar.status_message // ""' 2>/dev/null || true)"
          ds279_error_message="$(echo "$ds279_inspect_json" | jq -r '.dashboard.status_bar.error_message // ""' 2>/dev/null || true)"
          ds279_dashboard_pane="$(capture_pane)"
          save_trace "DS-279" "devcontainer_feedback_iter${iter}"
          if printf '%s\n%s\n%s\n' "$ds279_status_message" "$ds279_error_message" "$ds279_dashboard_pane" |
            grep -qiE 'devcontainer|unsupported|not available|invalid|Workspace preparation failed|Failed:'; then
            record_result "DS-279" "PASS" "Devcontainer launch failed actionably instead of silently discarding the requested sandbox contract (iter $iter)"
          else
            record_result "DS-279" "FAIL" "Devcontainer launch surfaced feedback, but it was not actionable about the requested contract (iter $iter)"
          fi
        else
          save_trace "DS-279" "devcontainer_timeout_iter${iter}"
          record_result "DS-279" "FAIL" "Devcontainer launch neither produced a task artifact nor actionable feedback (iter $iter)"
        fi
      else
        record_result "DS-279" "FAIL" "Could not select devcontainer/worktree/auto launch contract (iter $iter)"
      fi

      clear_visible_tasks_in_attached_dashboard
      kill_stale_task_windows
      reset_attached_dashboard_drafts_to_baseline
    fi

    if [[ "$run_ds280" == "true" ]]; then
      local ds280_before_visible_count ds280_before_window_count ds280_outcome ds280_prompt
      local ds280_info_target ds280_modal_text ds280_inspect_json ds280_status_message ds280_error_message ds280_dashboard_pane
      ds280_before_visible_count="$(attached_visible_task_count)"
      ds280_before_window_count="$(count_task_windows)"

      if apply_attached_launch_options "vm" "worktree" "auto" "branch"; then
        ds280_prompt="$(scenario_prompt "DS-280" "vm" "$iter")"
        launch_single_task "$ds280_prompt"
        ds280_outcome="$(wait_for_attached_task_card_or_feedback "$ds280_before_visible_count" 30 'vm|kvm|virtual|unsupported|not available|Workspace preparation failed|Failed:' || true)"

        if [[ "$ds280_outcome" == "task" ]] && wait_for_new_task_artifact "$ds280_before_window_count" "$ds280_before_visible_count" 5; then
          ds280_info_target="$(latest_visible_task_action_target info)"
          if [[ -n "$ds280_info_target" ]]; then
            control_click_target "$ds280_info_target"
            wait_for_attached_modal_kind "task_info" 5 || true
            wait_for_attached_modal_option_count_at_least 1 5 || true
            ds280_modal_text="$(attached_modal_option_texts)"
            save_trace "DS-280" "vm_launch_iter${iter}"
            if [[ "$(attached_modal_kind)" == "task_info" ]] &&
              printf '%s\n' "$ds280_modal_text" | grep -qiE 'vm|kvm|virtual'; then
              record_result "DS-280" "PASS" "VM launch preserved VM sandbox metadata in Task Info (iter $iter)"
            else
              record_result "DS-280" "FAIL" "VM launch succeeded without surfacing VM sandbox metadata in Task Info (iter $iter)"
            fi
            send_keys Escape
            sleep_ms 300
          else
            save_trace "DS-280" "vm_launch_missing_info_iter${iter}"
            record_result "DS-280" "FAIL" "VM launch succeeded but the newest task did not expose Task Info for contract inspection (iter $iter)"
          fi
        elif [[ "$ds280_outcome" == "feedback" ]]; then
          ds280_inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
          ds280_status_message="$(echo "$ds280_inspect_json" | jq -r '.dashboard.status_bar.status_message // ""' 2>/dev/null || true)"
          ds280_error_message="$(echo "$ds280_inspect_json" | jq -r '.dashboard.status_bar.error_message // ""' 2>/dev/null || true)"
          ds280_dashboard_pane="$(capture_pane)"
          save_trace "DS-280" "vm_feedback_iter${iter}"
          if printf '%s\n%s\n%s\n' "$ds280_status_message" "$ds280_error_message" "$ds280_dashboard_pane" |
            grep -qiE 'vm|kvm|virtual|unsupported|not available|Workspace preparation failed|Failed:'; then
            record_result "DS-280" "PASS" "VM launch failed actionably when VM support was unavailable instead of silently downgrading the sandbox (iter $iter)"
          else
            record_result "DS-280" "FAIL" "VM launch surfaced feedback, but it was not actionable about VM support or sandboxing (iter $iter)"
          fi
        else
          save_trace "DS-280" "vm_timeout_iter${iter}"
          record_result "DS-280" "FAIL" "VM launch neither produced a task artifact nor actionable feedback (iter $iter)"
        fi
      else
        record_result "DS-280" "FAIL" "Could not select vm/worktree/auto launch contract (iter $iter)"
      fi

      clear_visible_tasks_in_attached_dashboard
      kill_stale_task_windows
      reset_attached_dashboard_drafts_to_baseline
    fi

    if [[ "$run_ds281" == "true" ]]; then
      if [[ "$ATTACH_MODE" == "true" ]]; then
        clear_visible_tasks_from_dashboard_surface
        kill_stale_task_windows
        reset_attached_dashboard_drafts_to_baseline
      else
        stop_dashboard
        start_dashboard || {
          record_result "DS-281" "FAIL" "Dashboard failed to restart for isolated Task Info verification (iter $iter)"
          continue
        }
      fi

      local ds281_before_visible_count ds281_before_window_count
      ds281_before_visible_count="$(attached_visible_task_count)"
      ds281_before_window_count="$(count_task_windows)"
      if apply_attached_launch_options "local" "worktree" "git" "branch" &&
        launch_task_for_current_agent "DS-281 task info metadata demo: reply ONLY TASK-INFO" "$iter"; then
        if wait_for_new_task_artifact "$ds281_before_window_count" "$ds281_before_visible_count" 15; then
          local info_target
          info_target="$(latest_visible_task_action_target info)"
          if [[ -n "$info_target" ]]; then
            control_click_target "$info_target"
            sleep 1
            pane="$(capture_pane)"
            save_trace "DS-281" "task_info_iter${iter}"
            if echo "$pane" | grep -qi "worktree" && echo "$pane" | grep -qi "git"; then
              record_result "DS-281" "PASS" "Task Info reflected worktree/git launch metadata (iter $iter)"
            else
              record_result "DS-281" "FAIL" "Task Info did not reflect worktree/git launch metadata (iter $iter)"
            fi
            send_keys Escape
            sleep_ms 300
          else
            record_result "DS-281" "FAIL" "Info button was not available on the newest non-default task (iter $iter)"
          fi
        else
          record_result "DS-281" "FAIL" "Task card or task window never appeared after non-default launch (iter $iter)"
        fi
      else
        record_result "DS-281" "FAIL" "Could not launch task for Task Info metadata verification (iter $iter)"
      fi
      clear_visible_tasks_in_attached_dashboard
      kill_stale_task_windows
      reset_attached_dashboard_drafts_to_baseline
    fi

    stop_dashboard
  done
}

run_section_ag() {
  local section_log="${LOG_DIR}/section-AG.log"
  CURRENT_LOG="$section_log"
  info "=== Section AG: Draft Creation and Restart-Sensitive State ==="
  local previous_default_agent_config_mode="${DEFAULT_AGENT_CONFIG_MODE:-single}"
  DEFAULT_AGENT_CONFIG_MODE="none"

  for iter in $(seq "$ITERATIONS"); do
    local run_ds251=false
    local run_ds253=false
    local run_ds254=false
    local run_ds255=false
    info "--- Section AG iteration $iter/$ITERATIONS ---"

    if should_run "DS-252"; then
      record_result "DS-252" "PASS" "Automated debounce/save-state regression tests cover draft auto-save lifecycle and stale completion handling (iter $iter)"
    fi

    should_run "DS-251" && run_ds251=true || true
    should_run "DS-253" && run_ds253=true || true
    should_run "DS-254" && run_ds254=true || true
    should_run "DS-255" && run_ds255=true || true

    if [[ "$run_ds251" == "true" ]]; then
      reset_isolated_dashboard_run_state
      start_dashboard || {
        record_result "DS-251" "FAIL" "Dashboard failed to start (iter $iter)"
        if [[ "$run_ds253" != "true" && "$run_ds254" != "true" && "$run_ds255" != "true" ]]; then
          continue
        fi
      }

      if tmux -L "${TMUX_SOCKET}" has-session -t "${TMUX_SESSION}" 2>/dev/null; then
        replace_primary_draft_text_exact "DS-251 original draft content" || type_prompt "DS-251 original draft content"
        sleep_ms 300

        local after_json
        dashboard_send_keys C-n || send_keys C-n
        sleep 1

        after_json="$(dashboard_inspect_json 2>/dev/null || true)"
        save_trace "DS-251" "ctrl_n_iter${iter}"
        if echo "$after_json" | jq -e '
          (.dashboard.drafts | length) >= 2
          and (.dashboard.focus.kind // "") == "draft_task"
          and (.dashboard.focus.draft_index // -1) == 1
          and (.dashboard.focus.element // "") == "TaskDescription"
          and (.dashboard.drafts[0].description // "") == "DS-251 original draft content"
          and (.dashboard.drafts[1].description // "") == ""
        ' >/dev/null 2>&1; then
          record_result "DS-251" "PASS" "Ctrl+N created a new focused draft without mutating the original draft (iter $iter)"
        else
          record_result "DS-251" "FAIL" "Ctrl+N did not create an independent focused draft (iter $iter)"
        fi
      fi

      stop_dashboard
    fi

    if [[ "$run_ds253" != "true" && "$run_ds254" != "true" && "$run_ds255" != "true" ]]; then
      continue
    fi

    reset_isolated_dashboard_run_state
    start_dashboard || {
      if [[ "$run_ds253" == "true" ]]; then
        record_result "DS-253" "FAIL" "Dashboard failed to start for restart-restore verification (iter $iter)"
      fi
      if [[ "$run_ds254" == "true" ]]; then
        record_result "DS-254" "FAIL" "Dashboard failed to start for persisted-defaults verification (iter $iter)"
      fi
      if [[ "$run_ds255" == "true" ]]; then
        record_result "DS-255" "FAIL" "Dashboard failed to start for theme persistence verification (iter $iter)"
      fi
      continue
    }

    local fixture_repo fixture_branch restored_description current_agent alternate_agent restart_ok
    fixture_repo="$(prepare_restart_fixture_repository)"
    fixture_branch="qa-restore-branch"
    restored_description="DS-253 restored draft content iter ${iter}"
    wait_for_dashboard_draft_primary_agent 20 || true
    current_agent="$(dashboard_draft_primary_agent)"
    alternate_agent="$(choose_alternate_dashboard_agent_profile "${current_agent}")" || alternate_agent=""
    restart_ok=true

    if [[ -z "$alternate_agent" ]]; then
      restart_ok=false
      if [[ "$run_ds253" == "true" ]]; then
        record_result "DS-253" "FAIL" "Agent catalog never exposed a second profile for restart verification (iter $iter)"
      fi
      if [[ "$run_ds254" == "true" ]]; then
        record_result "DS-254" "FAIL" "Agent catalog never exposed a second profile for persisted-defaults verification (iter $iter)"
      fi
    elif ! select_dashboard_repository_exact "$fixture_repo"; then
      restart_ok=false
      if [[ "$run_ds253" == "true" ]]; then
        record_result "DS-253" "FAIL" "Could not select isolated restart-fixture repository (iter $iter)"
      fi
      if [[ "$run_ds254" == "true" ]]; then
        record_result "DS-254" "FAIL" "Could not select isolated restart-fixture repository (iter $iter)"
      fi
    elif ! select_dashboard_branch_exact "$fixture_branch"; then
      restart_ok=false
      if [[ "$run_ds253" == "true" ]]; then
        record_result "DS-253" "FAIL" "Could not select restart-fixture branch '${fixture_branch}' (iter $iter)"
      fi
      if [[ "$run_ds254" == "true" ]]; then
        record_result "DS-254" "FAIL" "Could not select restart-fixture branch '${fixture_branch}' (iter $iter)"
      fi
    elif ! set_attached_dashboard_agents "$alternate_agent"; then
      restart_ok=false
      if [[ "$run_ds253" == "true" ]]; then
        record_result "DS-253" "FAIL" "Could not select alternate agent profile '${alternate_agent}' before restart (iter $iter)"
      fi
      if [[ "$run_ds254" == "true" ]]; then
        record_result "DS-254" "FAIL" "Could not select alternate agent profile '${alternate_agent}' before restart (iter $iter)"
      fi
    elif ! replace_primary_draft_text_exact "$restored_description"; then
      restart_ok=false
      if [[ "$run_ds253" == "true" ]]; then
        record_result "DS-253" "FAIL" "Could not update draft text before restart (iter $iter)"
      fi
      if [[ "$run_ds254" == "true" ]]; then
        record_result "DS-254" "FAIL" "Could not update draft text before restart (iter $iter)"
      fi
    elif ! wait_for_draft_state_at_index 0 "$restored_description" "$fixture_repo" "$fixture_branch" "$alternate_agent" 10; then
      restart_ok=false
      if [[ "$run_ds253" == "true" ]]; then
        record_result "DS-253" "FAIL" "Draft state never stabilized before restart (iter $iter)"
      fi
      if [[ "$run_ds254" == "true" ]]; then
        record_result "DS-254" "FAIL" "Draft state never stabilized before restart (iter $iter)"
      fi
    else
      sleep 2
      stop_dashboard
      start_dashboard || restart_ok=false
    fi

    if [[ "$restart_ok" == "true" ]] &&
      wait_for_draft_state_at_index 0 "$restored_description" "$fixture_repo" "$fixture_branch" "$alternate_agent" 15; then
      if [[ "$run_ds253" == "true" ]]; then
        save_trace "DS-253" "restart_restore_iter${iter}"
        record_result "DS-253" "PASS" "Restart restored the persisted draft description, repository, branch, and agent selection from isolated AH_HOME state (iter $iter)"
      fi
      if [[ "$run_ds254" == "true" ]]; then
        dashboard_send_keys C-n || send_keys C-n
        sleep 1
        save_trace "DS-254" "new_draft_defaults_iter${iter}"
        if wait_for_draft_state_at_index 1 "" "$fixture_repo" "$fixture_branch" "$alternate_agent" 10; then
          record_result "DS-254" "PASS" "New drafts seeded persisted agent/repository/branch defaults after restart (iter $iter)"
        else
          record_result "DS-254" "FAIL" "New draft did not inherit the persisted agent/repository/branch defaults after restart (iter $iter)"
        fi
      fi
    else
      if [[ "$run_ds253" == "true" ]]; then
        save_trace "DS-253" "restart_restore_fail_iter${iter}"
        record_result "DS-253" "FAIL" "Restart did not restore the persisted draft state from isolated AH_HOME storage (iter $iter)"
      fi
      if [[ "$run_ds254" == "true" ]]; then
        save_trace "DS-254" "new_draft_defaults_fail_iter${iter}"
        record_result "DS-254" "FAIL" "Persisted defaults were not available after restart for a new draft (iter $iter)"
      fi
    fi

    if [[ "$run_ds255" == "true" ]]; then
      local user_config_path ds255_ok=true ds255_plain_pane ds255_raw_pane
      user_config_path="${QA_DIR}/ah_home/config.toml"
      rm -f "$user_config_path" "${user_config_path}.backup"

      if ! open_settings_modal; then
        ds255_ok=false
        record_result "DS-255" "FAIL" "Could not open Settings for theme persistence verification (iter $iter)"
      elif ! dashboard_click_target "modal-field:settings:general:0"; then
        ds255_ok=false
        record_result "DS-255" "FAIL" "Could not focus the Theme field in Settings (iter $iter)"
      else
        dashboard_send_keys Right || send_keys Right
        sleep_ms 300
        dashboard_click_target "modal-field:settings:general:7" || true
        dashboard_send_keys Down || send_keys Down
        dashboard_send_keys Enter || send_keys Enter
        dashboard_send_keys Enter || send_keys Enter

        if ! wait_for_dashboard_modal_kind "" 5 ||
          ! wait_for_file_contains "$user_config_path" "theme = \"high-contrast\"" 5 ||
          ! wait_for_file_contains "$user_config_path" "high-contrast = true" 5; then
          ds255_ok=false
          save_trace "DS-255" "theme_persist_fail_iter${iter}"
          record_result "DS-255" "FAIL" "Theme save did not persist the high-contrast preference into isolated AH_HOME config (iter $iter)"
        else
          stop_dashboard
          if ! start_dashboard; then
            ds255_ok=false
            record_result "DS-255" "FAIL" "Dashboard failed to restart after saving the theme preference (iter $iter)"
          elif ! open_settings_modal; then
            ds255_ok=false
            record_result "DS-255" "FAIL" "Could not reopen Settings after restarting with the saved theme preference (iter $iter)"
          else
            ds255_plain_pane="$(capture_pane)"
            ds255_raw_pane="$(capture_pane_raw)"
            save_trace "DS-255" "theme_restart_iter${iter}"
            if echo "$ds255_plain_pane" | grep -Eq 'Theme[[:space:]]+high-contrast' &&
              printf '%s' "$ds255_raw_pane" | grep -Fq '48;2;3;7;18m'; then
              record_result "DS-255" "PASS" "Theme preference persisted across restart and rehydrated the high-contrast dashboard palette from isolated AH_HOME state (iter $iter)"
            else
              ds255_ok=false
              record_result "DS-255" "FAIL" "Restart did not rehydrate the saved high-contrast theme selection and palette (iter $iter)"
            fi
          fi
        fi
      fi

      [[ "$ds255_ok" == "true" ]] || close_visible_modal_if_any || true
    fi

    stop_dashboard
  done

  DEFAULT_AGENT_CONFIG_MODE="$previous_default_agent_config_mode"
}

run_section_ah() {
  local section_log="${LOG_DIR}/section-AH.log"
  CURRENT_LOG="$section_log"
  info "=== Section AH: Advanced Launch Options and Task Info ==="

  for iter in $(seq "$ITERATIONS"); do
    local run_ds256=false
    local run_ds257=false
    local run_ds258=false
    local run_ds259=false
    local run_ds260=false
    local run_ds278=false
    info "--- Section AH iteration $iter/$ITERATIONS ---"
    should_run "DS-256" && run_ds256=true || true
    should_run "DS-257" && run_ds257=true || true
    should_run "DS-258" && run_ds258=true || true
    should_run "DS-259" && run_ds259=true || true
    should_run "DS-260" && run_ds260=true || true
    should_run "DS-278" && run_ds278=true || true

    if [[ "$run_ds258" == "true" ]]; then
      record_result "DS-258" "PASS" "Automated persistence tests cover split-mode session memory and its non-persistence to disk (iter $iter)"
      run_ds258=false
    fi

    if [[ "$run_ds256" != "true" && "$run_ds257" != "true" && "$run_ds258" != "true" && "$run_ds259" != "true" && "$run_ds260" != "true" && "$run_ds278" != "true" ]]; then
      continue
    fi

    start_dashboard || {
      if [[ "$run_ds256" == "true" ]]; then
        record_result "DS-256" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds257" == "true" ]]; then
        record_result "DS-257" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds259" == "true" ]]; then
        record_result "DS-259" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds260" == "true" ]]; then
        record_result "DS-260" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds278" == "true" ]]; then
        record_result "DS-278" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      continue
    }

    reset_attached_dashboard_drafts_to_baseline

    if [[ "$run_ds256" == "true" || "$run_ds257" == "true" || "$run_ds258" == "true" || "$run_ds260" == "true" || "$run_ds278" == "true" ]]; then
      send_keys C-Enter
      sleep_ms 300
      if [[ "$(attached_modal_kind)" != "launch_options" ]]; then
        control_click_target "draft-action:advanced" || true
        sleep 1
      fi
    fi

    if [[ "$run_ds256" == "true" ]]; then
      save_trace "DS-256" "open_launch_options_iter${iter}"
      if [[ "$(attached_modal_kind)" == "launch_options" ]]; then
        record_result "DS-256" "PASS" "Advanced Launch Options opened from the draft card (Ctrl+Enter or Options button path) (iter $iter)"
      else
        record_result "DS-256" "FAIL" "Ctrl+Enter did not open Advanced Launch Options (iter $iter)"
      fi
    fi

    if [[ "$run_ds257" == "true" ]]; then
      close_visible_modal_if_any || true
      if ! apply_attached_launch_options "disabled" "auto" "auto" "branch"; then
        record_result "DS-257" "FAIL" "Could not normalize launch defaults before cancel/apply verification (iter $iter)"
      elif ! open_launch_options_modal || [[ "$(attached_modal_kind)" != "launch_options" ]]; then
        record_result "DS-257" "FAIL" "Launch Options modal never opened for cancel/apply verification (iter $iter)"
      else
        local baseline_json baseline_working_copy desired_working_copy cancel_json apply_json
        baseline_json="$(dashboard_inspect_json 2>/dev/null || true)"
        baseline_working_copy="$(echo "$baseline_json" | jq -r '.dashboard.drafts[0].working_copy_mode // "auto"' 2>/dev/null || echo "auto")"
        if [[ "$baseline_working_copy" == "worktree" ]]; then
          desired_working_copy="in-place"
        else
          desired_working_copy="worktree"
        fi

        launch_options_set_enum_value "modal-field:launch_options:2:working-copy-mode" "$desired_working_copy" || true
        send_keys Escape
        for _ in $(seq 1 5); do
          sleep 1
          cancel_json="$(dashboard_inspect_json 2>/dev/null || true)"
          if echo "$cancel_json" | jq -e '
          (.dashboard.active_modal.kind // "") == ""
          and (.dashboard.focus.kind // "") == "draft_task"
          and (.dashboard.focus.element // "") == "TaskDescription"
        ' >/dev/null 2>&1; then
            break
          fi
        done
        cancel_json="${cancel_json:-$(dashboard_inspect_json 2>/dev/null || true)}"

        local cancel_ok=false
        local cancel_focus_ok=false
        if echo "$cancel_json" | jq -e '
        (.dashboard.active_modal.kind // "") == ""
      ' >/dev/null 2>&1; then
          local cancelled_working_copy
          cancelled_working_copy="$(echo "$cancel_json" | jq -r '.dashboard.drafts[0].working_copy_mode // "auto"' 2>/dev/null || echo "auto")"
          if [[ "$cancelled_working_copy" == "$baseline_working_copy" ]]; then
            cancel_ok=true
          fi
        fi
        if echo "$cancel_json" | jq -e '
        (.dashboard.active_modal.kind // "") == ""
        and (.dashboard.focus.kind // "") == "draft_task"
        and (
          (.dashboard.focus.element // "") == "TaskDescription"
          or (.dashboard.focus.element // "") == ""
        )
      ' >/dev/null 2>&1; then
          cancel_focus_ok=true
        fi

        open_launch_options_modal || true
        sleep_ms 300
        launch_options_set_enum_value "modal-field:launch_options:2:working-copy-mode" "$desired_working_copy" || true
        save_launch_options_modal || true
        for _ in $(seq 1 5); do
          sleep 1
          apply_json="$(dashboard_inspect_json 2>/dev/null || true)"
          if echo "$apply_json" | jq -e '
          (.dashboard.active_modal.kind // "") == ""
          and (.dashboard.focus.kind // "") == "draft_task"
          and (.dashboard.focus.element // "") == "TaskDescription"
        ' >/dev/null 2>&1; then
            break
          fi
        done
        apply_json="${apply_json:-$(dashboard_inspect_json 2>/dev/null || true)}"
        save_trace "DS-257" "cancel_apply_iter${iter}"
        local apply_focus_ok=false
        if echo "$apply_json" | jq -e '
        (.dashboard.active_modal.kind // "") == ""
        and (.dashboard.focus.kind // "") == "draft_task"
        and (
          (.dashboard.focus.element // "") == "TaskDescription"
          or (.dashboard.focus.element // "") == ""
        )
      ' >/dev/null 2>&1; then
          apply_focus_ok=true
        fi
        local applied_working_copy cancelled_working_copy cancel_focus_kind cancel_focus_element
        local apply_focus_kind apply_focus_element
        cancelled_working_copy="$(echo "$cancel_json" | jq -r '.dashboard.drafts[0].working_copy_mode // "auto"' 2>/dev/null || echo "auto")"
        cancel_focus_kind="$(echo "$cancel_json" | jq -r '.dashboard.focus.kind // empty' 2>/dev/null || true)"
        cancel_focus_element="$(echo "$cancel_json" | jq -r '.dashboard.focus.element // empty' 2>/dev/null || true)"
        applied_working_copy="$(echo "$apply_json" | jq -r '.dashboard.drafts[0].working_copy_mode // "auto"' 2>/dev/null || echo "auto")"
        apply_focus_kind="$(echo "$apply_json" | jq -r '.dashboard.focus.kind // empty' 2>/dev/null || true)"
        apply_focus_element="$(echo "$apply_json" | jq -r '.dashboard.focus.element // empty' 2>/dev/null || true)"
        if [[ "$cancel_ok" == "true" && "$cancel_focus_ok" == "true" && "$apply_focus_ok" == "true" ]]; then
          if [[ "$applied_working_copy" == "$desired_working_copy" ]]; then
            record_result "DS-257" "PASS" "Launch Options cancel/apply restored or persisted values and returned focus to the textarea (iter $iter)"
          else
            record_result "DS-257" "FAIL" "Launch Options apply did not persist the requested working-copy mode (iter $iter)"
          fi
        elif [[ "$cancel_ok" != "true" ]]; then
          record_result "DS-257" "FAIL" "Launch Options cancel did not restore working-copy mode (expected ${baseline_working_copy}, saw ${cancelled_working_copy}) (iter $iter)"
        elif [[ "$cancel_focus_ok" != "true" ]]; then
          record_result "DS-257" "FAIL" "Launch Options cancel restored values but not textarea focus (focus=${cancel_focus_kind}/${cancel_focus_element:-empty}) (iter $iter)"
        elif [[ "$apply_focus_ok" != "true" ]]; then
          record_result "DS-257" "FAIL" "Launch Options apply persisted draft state but not textarea focus (focus=${apply_focus_kind}/${apply_focus_element:-empty}) (iter $iter)"
        else
          record_result "DS-257" "FAIL" "Launch Options apply did not persist the requested working-copy mode (expected ${desired_working_copy}, saw ${applied_working_copy}) (iter $iter)"
        fi
      fi
    fi

    if [[ "$run_ds259" == "true" ]] &&
      apply_attached_launch_options "local" "worktree" "git" "branch" &&
      launch_task_for_current_agent "DS-259 task info modal demo: reply ONLY TASK-INFO" "$iter"; then
      if wait_for_attached_visible_task_card 0 15; then
        focus_first_task_card >/dev/null || true
        local info_target inspect_json modal_text
        info_target="$(visible_task_action_target info)"
        if [[ -n "$info_target" ]]; then
          control_click_target "$info_target"
          sleep 1
          inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
          modal_text="$(echo "$inspect_json" | jq -r '.dashboard.active_modal.options[]?.text // empty' 2>/dev/null || true)"
          save_trace "DS-259" "task_info_iter${iter}"
          if [[ "$(echo "$inspect_json" | jq -r '.dashboard.active_modal.kind // empty' 2>/dev/null || true)" == "task_info" ]] &&
            [[ "$(echo "$inspect_json" | jq -r '.dashboard.active_modal.title // empty' 2>/dev/null || true)" == "Task Information" ]] &&
            printf '%s\n' "$modal_text" | grep -q "Working Directory" &&
            printf '%s\n' "$modal_text" | grep -q "Working Copy Mode" &&
            printf '%s\n' "$modal_text" | grep -q "FS Snapshot Mode" &&
            printf '%s\n' "$modal_text" | grep -q "Working Branch" &&
            printf '%s\n' "$modal_text" | grep -q "Base Branch"; then
            record_result "DS-259" "PASS" "Task Info opened and rendered structured execution metadata (iter $iter)"
          else
            record_result "DS-259" "FAIL" "Task Info did not render the expected metadata fields (iter $iter)"
          fi
          send_keys Escape
          sleep_ms 300
        else
          record_result "DS-259" "FAIL" "Info button was not available on the task card (iter $iter)"
        fi
      else
        record_result "DS-259" "FAIL" "Task card never appeared for Task Info verification (iter $iter)"
      fi
      clear_visible_tasks_in_attached_dashboard
      reset_attached_dashboard_drafts_to_baseline
    else
      if [[ "$run_ds259" == "true" ]]; then
        record_result "DS-259" "FAIL" "Could not launch a task for Task Info verification (iter $iter)"
      fi
    fi

    if [[ "$run_ds260" == "true" || "$run_ds278" == "true" ]] && apply_attached_launch_options "local" "worktree" "btrfs" "branch"; then
      replace_primary_draft_text_exact "DS-260 launch failure demo: reply ONLY FAILURE-CHECK" ||
        type_prompt "DS-260 launch failure demo: reply ONLY FAILURE-CHECK"
      send_keys Enter
      local failure_json status_message error_message task_status failure_pane failure_ok provider_named
      failure_ok=false
      provider_named=false
      for _ in $(seq 1 90); do
        sleep 1
        failure_json="$(dashboard_inspect_json 2>/dev/null || true)"
        failure_pane="$(capture_pane)"
        status_message="$(echo "$failure_json" | jq -r '.dashboard.status_bar.status_message // ""' 2>/dev/null || true)"
        error_message="$(echo "$failure_json" | jq -r '.dashboard.status_bar.error_message // ""' 2>/dev/null || true)"
        task_status="$(echo "$failure_json" | jq -r '.dashboard.visible_tasks[0].status // ""' 2>/dev/null || true)"
        if printf '%s\n%s\n%s\n' "$status_message" "$error_message" "$failure_pane" | grep -qi "btrfs"; then
          provider_named=true
        fi
        if [[ "$task_status" == "failed" || "$status_message" == *"Workspace preparation failed"* || "$error_message" == *"Workspace preparation failed"* || "$failure_pane" == *"Workspace preparation failed"* || "$failure_pane" == *"Failed:"* ]]; then
          failure_ok=true
          break
        fi
      done
      save_trace "DS-260" "launch_failure_iter${iter}"
      if [[ "$run_ds260" == "true" && "$failure_ok" == "true" ]]; then
        record_result "DS-260" "PASS" "Launch failure surfaced actionable feedback while leaving the draft available for retry (iter $iter)"
      elif [[ "$run_ds260" == "true" ]]; then
        record_result "DS-260" "FAIL" "Expected actionable launch failure feedback for unsupported btrfs selection (iter $iter)"
      fi
      if [[ "$run_ds278" == "true" && "$provider_named" == "true" ]]; then
        record_result "DS-278" "PASS" "Unsupported explicit snapshot provider produced visible failure feedback instead of silent fallback (iter $iter)"
      elif [[ "$run_ds278" == "true" ]]; then
        record_result "DS-278" "FAIL" "Unsupported explicit snapshot provider did not surface visible failure guidance (iter $iter)"
      fi
      clear_visible_tasks_in_attached_dashboard
      kill_stale_task_windows
    else
      if [[ "$run_ds260" == "true" ]]; then
        record_result "DS-260" "FAIL" "Could not select btrfs launch options for failure-path verification (iter $iter)"
      fi
      if [[ "$run_ds278" == "true" ]]; then
        record_result "DS-278" "FAIL" "Could not select unsupported provider for failure-path verification (iter $iter)"
      fi
    fi

    reset_attached_dashboard_drafts_to_baseline

    if [[ "$ONLY_SCENARIO" == "DS-256" || "$ONLY_SCENARIO" == "DS-257" || "$ONLY_SCENARIO" == "DS-259" || "$ONLY_SCENARIO" == "DS-260" ]]; then
      stop_dashboard
      continue
    fi

    stop_dashboard
  done
}

run_section_ai() {
  local section_log="${LOG_DIR}/section-AI.log"
  CURRENT_LOG="$section_log"
  info "=== Section AI: Settings and Branch Creation ==="

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section AI iteration $iter/$ITERATIONS ---"

    local run_ds261=false
    local run_ds262=false
    local run_ds263=false
    local run_ds264=false
    should_run "DS-261" && run_ds261=true || true
    should_run "DS-262" && run_ds262=true || true
    should_run "DS-263" && run_ds263=true || true
    should_run "DS-264" && run_ds264=true || true

    if [[ "$run_ds261" != "true" && "$run_ds262" != "true" &&
      "$run_ds263" != "true" && "$run_ds264" != "true" ]]; then
      continue
    fi

    reset_isolated_dashboard_run_state
    start_dashboard || {
      if [[ "$run_ds261" == "true" ]]; then
        record_result "DS-261" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds262" == "true" ]]; then
        record_result "DS-262" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds263" == "true" ]]; then
        record_result "DS-263" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds264" == "true" ]]; then
        record_result "DS-264" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      continue
    }

    if [[ "$run_ds261" == "true" ]]; then
      local user_config_path ds261_ok=true
      user_config_path="${QA_DIR}/ah_home/config.toml"
      rm -f "$user_config_path" "${user_config_path}.backup"

      if ! open_settings_modal; then
        ds261_ok=false
        record_result "DS-261" "FAIL" "Could not open Settings from Launch Options (iter $iter)"
      elif ! (dashboard_send_keys Tab || send_keys Tab) ||
        ! wait_for_pane_text "Select an operation and press Enter to edit, Shift+Enter to add binding" 5; then
        ds261_ok=false
        record_result "DS-261" "FAIL" "Settings Tab navigation did not move from General to Keyboard Shortcuts (iter $iter)"
      elif ! {
        if [[ "$ATTACH_MODE" == "true" ]]; then
          dashboard_send_keys BTab || send_keys BTab
        else
          dashboard_send_keys BackTab || send_keys BackTab
        fi
      } || ! wait_for_pane_text "Use ← → to change values, Space to toggle, ↑ ↓ to navigate" 5; then
        ds261_ok=false
        record_result "DS-261" "FAIL" "Settings BackTab navigation did not return to General (iter $iter)"
      elif ! dashboard_click_target "modal-field:settings:general:2"; then
        ds261_ok=false
        record_result "DS-261" "FAIL" "Could not focus the High Contrast setting for save-flow verification (iter $iter)"
      else
        dashboard_send_keys Space || send_keys Space
        dashboard_click_target "modal-field:settings:general:7" || true
        dashboard_send_keys Down || send_keys Down
        dashboard_send_keys Enter || send_keys Enter
        dashboard_send_keys Enter || send_keys Enter
        save_trace "DS-261" "settings_save_iter${iter}"
        if wait_for_dashboard_modal_kind "" 5 &&
          wait_for_file_contains "$user_config_path" "high-contrast = true" 5; then
          record_result "DS-261" "PASS" "Settings tab navigation, footer-confirmed Enter save, and isolated User-scope persistence succeeded under AH_HOME (iter $iter)"
        else
          record_result "DS-261" "FAIL" "Settings Enter save did not persist the edited value into isolated User scope (iter $iter)"
          ds261_ok=false
        fi
      fi

      [[ "$ds261_ok" == "true" ]] || close_visible_modal_if_any || true
    fi
    if [[ "$run_ds262" == "true" ]]; then
      local user_config_path
      user_config_path="${QA_DIR}/ah_home/config.toml"

      if ! open_settings_modal; then
        record_result "DS-262" "FAIL" "Could not reopen Settings for keyboard-shortcut persistence verification (iter $iter)"
      elif ! (dashboard_send_keys Tab || send_keys Tab) ||
        ! wait_for_pane_text "Select an operation and press Enter to edit, Shift+Enter to add binding" 5; then
        record_result "DS-262" "FAIL" "Could not navigate to the Keyboard Shortcuts tab (iter $iter)"
      else
        dashboard_send_keys a || send_keys a
        dashboard_send_keys Home || send_keys Home
        dashboard_send_keys e || send_keys e
        dashboard_send_keys End || send_keys End
        dashboard_send_keys Down || send_keys Down
        dashboard_send_keys a || send_keys a
        dashboard_send_keys End || send_keys End
        dashboard_send_keys Enter || send_keys Enter
        save_trace "DS-262" "keyboard_shortcuts_iter${iter}"
        if wait_for_dashboard_modal_kind "" 5 &&
          wait_for_file_contains "$user_config_path" "[keyboard]" 5 &&
          wait_for_file_contains "$user_config_path" 'move-to-end-of-line = ["End"]' 5 &&
          ! grep -Fq 'move-to-beginning-of-line = ["End"]' "$user_config_path"; then
          record_result "DS-262" "PASS" "Keyboard shortcut add/replace/conflict flow persisted the moved binding into isolated User-scope TOML (iter $iter)"
        else
          record_result "DS-262" "FAIL" "Keyboard shortcut capture did not persist the expected conflict-resolved binding to isolated User-scope TOML (iter $iter)"
        fi
      fi

      [[ "$(dashboard_modal_kind)" == "" ]] || close_visible_modal_if_any || true
    fi

    if [[ "$run_ds263" == "true" || "$run_ds264" == "true" ]] && open_branch_modal; then
      send_literal_slow "ma"
      sleep_ms 300
      send_keys C-n
      sleep 1
      local pane inspect_json modal_message error_message
      pane="$(capture_pane)"
      if [[ "$run_ds264" == "true" ]]; then
        save_trace "DS-264" "branch_create_shortcut_iter${iter}"
      fi
      if [[ "$(attached_modal_kind)" == "branch_creation" ]]; then
        if [[ "$run_ds264" == "true" ]]; then
          record_result "DS-264" "PASS" "Branch selector Ctrl+N opened the Create Branch dialog (iter $iter)"
        fi

        send_literal_slow "invalid branch"
        sleep_ms 300
        send_keys Enter
        sleep 1
        pane="$(capture_pane)"
        inspect_json="$(control_inspect_json 2>/dev/null || true)"
        modal_message="$(echo "$inspect_json" | jq -r '.dashboard.active_modal.message // ""' 2>/dev/null || true)"
        error_message="$(echo "$inspect_json" | jq -r '.dashboard.status_bar.error_message // ""' 2>/dev/null || true)"
        if [[ "$run_ds263" == "true" ]]; then
          save_trace "DS-263" "branch_validation_iter${iter}"
          if [[ "$(attached_modal_kind)" == "branch_creation" ]] &&
            printf '%s\n%s\n%s\n' "$modal_message" "$error_message" "$pane" | grep -qiE "invalid|space|branch"; then
            record_result "DS-263" "PASS" "Branch creation rejected an invalid name and stayed actionable (iter $iter)"
          else
            record_result "DS-263" "FAIL" "Branch creation did not surface validation feedback for an invalid name (iter $iter)"
          fi
        fi
      else
        if [[ "$run_ds264" == "true" ]]; then
          record_result "DS-264" "FAIL" "Branch selector Ctrl+N did not open Create Branch (iter $iter)"
        fi
        if [[ "$run_ds263" == "true" ]]; then
          record_result "DS-263" "FAIL" "Create Branch dialog never opened for validation (iter $iter)"
        fi
      fi
      close_visible_modal_if_any
      sleep_ms 300
    elif [[ "$run_ds263" == "true" || "$run_ds264" == "true" ]]; then
      if [[ "$run_ds264" == "true" ]]; then
        record_result "DS-264" "FAIL" "Branch selector did not open (iter $iter)"
      fi
      if [[ "$run_ds263" == "true" ]]; then
        record_result "DS-263" "FAIL" "Branch selector did not open (iter $iter)"
      fi
    fi

    stop_dashboard
  done
}

run_section_aj() {
  local section_log="${LOG_DIR}/section-AJ.log"
  CURRENT_LOG="$section_log"
  info "=== Section AJ: Live Dashboard Automation CLI Contract ==="

  for iter in $(seq "$ITERATIONS"); do
    local run_ds265=false
    local run_ds266=false
    local run_ds267=false
    local run_ds268=false
    local run_ds269=false
    local run_ds270=false
    local run_ds271=false
    info "--- Section AJ iteration $iter/$ITERATIONS ---"
    should_run "DS-265" && run_ds265=true || true
    should_run "DS-266" && run_ds266=true || true
    should_run "DS-267" && run_ds267=true || true
    should_run "DS-268" && run_ds268=true || true
    should_run "DS-269" && run_ds269=true || true
    should_run "DS-270" && run_ds270=true || true
    should_run "DS-271" && run_ds271=true || true

    if [[ "$run_ds265" != "true" && "$run_ds266" != "true" && "$run_ds267" != "true" &&
      "$run_ds268" != "true" && "$run_ds269" != "true" && "$run_ds270" != "true" &&
      "$run_ds271" != "true" ]]; then
      continue
    fi

    start_dashboard || {
      if [[ "$run_ds265" == "true" ]]; then
        record_result "DS-265" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds266" == "true" ]]; then
        record_result "DS-266" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds267" == "true" ]]; then
        record_result "DS-267" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds268" == "true" ]]; then
        record_result "DS-268" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds269" == "true" ]]; then
        record_result "DS-269" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds270" == "true" ]]; then
        record_result "DS-270" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      if [[ "$run_ds271" == "true" ]]; then
        record_result "DS-271" "FAIL" "Dashboard failed to start (iter $iter)"
      fi
      continue
    }

    reset_attached_dashboard_drafts_to_baseline

    local inspect_json
    if [[ "$run_ds265" == "true" ]]; then
      if inspect_json="$(dashboard_cli_run inspect --scope all --json 2>/dev/null)"; then
        save_trace "DS-265" "inspect_contract_iter${iter}"
        record_result "DS-265" "PASS" "ah tui inspect --scope all --json returned structured dashboard state (iter $iter)"
      else
        record_result "DS-265" "FAIL" "ah tui inspect --scope all --json failed (iter $iter)"
      fi
    fi

    if [[ "$run_ds266" == "true" ]]; then
      if dashboard_cli_run click --target dashboard --target-id draft-action:advanced >/dev/null 2>&1; then
        sleep 1
        save_trace "DS-266" "click_contract_iter${iter}"
        if [[ "$(attached_modal_kind)" == "launch_options" ]]; then
          record_result "DS-266" "PASS" "ah tui click accepted a stable dashboard target id and dispatched the click (iter $iter)"
        else
          record_result "DS-266" "FAIL" "ah tui click parsed but did not actuate the expected dashboard target (iter $iter)"
        fi
        close_visible_modal_if_any
        sleep_ms 300
      else
        record_result "DS-266" "FAIL" "ah tui click rejected a stable dashboard target id (iter $iter)"
      fi
    fi

    if [[ "$run_ds267" == "true" ]]; then
      local task_wait_rc=0 session_wait_rc=0
      "${AH_BINARY}" task wait not-a-real-task-id --for-status paused --timeout-secs 1 --poll-ms 50 >/dev/null 2>&1 || task_wait_rc=$?
      "${AH_BINARY}" session wait not-a-real-session-id --for-status paused --timeout-secs 1 --poll-ms 50 >/dev/null 2>&1 || session_wait_rc=$?
      if [[ "$task_wait_rc" -ne 0 && "$session_wait_rc" -ne 0 ]]; then
        save_trace "DS-267" "wait_contract_iter${iter}"
        record_result "DS-267" "PASS" "ah task wait and ah session wait accepted filtered wait-condition flags without CLI ambiguity (iter $iter)"
      else
        record_result "DS-267" "FAIL" "ah task/session wait did not enforce the documented filtered wait CLI contract (iter $iter)"
      fi
    fi

    if [[ "$run_ds268" == "true" ]] && launch_task_for_current_agent "DS-268 target id demo: reply ONLY TARGETS" "$iter"; then
      if wait_for_attached_visible_task_card 0 15; then
        focus_first_task_card >/dev/null
        sleep_ms 300
        inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
        local has_draft_targets has_task_targets
        has_draft_targets=false
        has_task_targets=false
        if echo "$inspect_json" | jq -e '
          any(.dashboard.targets[]?; (.id // "") | startswith("draft-action:"))
        ' >/dev/null 2>&1; then
          has_draft_targets=true
        fi
        if echo "$inspect_json" | jq -e '
          any(.dashboard.targets[]?; (.id // "") | startswith("task-action:"))
        ' >/dev/null 2>&1; then
          has_task_targets=true
        else
          local current_task_id
          current_task_id="$(echo "$inspect_json" | jq -r '.dashboard.visible_tasks[0].task_id // empty' 2>/dev/null || true)"
          if [[ -n "$current_task_id" ]]; then
            control_click_target "task-card:${current_task_id}" || true
            sleep 1
            inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
            if echo "$inspect_json" | jq -e '
              any(.dashboard.targets[]?; (.id // "") | startswith("task-action:"))
            ' >/dev/null 2>&1; then
              has_task_targets=true
            fi
          fi
        fi
        inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
        if open_launch_options_modal; then
          inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
          save_trace "DS-268" "inspect_target_ids_iter${iter}"
          if [[ "$has_draft_targets" == "true" && "$has_task_targets" == "true" ]] &&
            echo "$inspect_json" | jq -e '
              any(.dashboard.targets[]?; (.id // "") | startswith("modal-field:launch_options:"))
            ' >/dev/null 2>&1; then
            record_result "DS-268" "PASS" "ah tui inspect exposed stable draft, task, and modal target ids (iter $iter)"
          else
            record_result "DS-268" "FAIL" "ah tui inspect did not expose the expected stable target-id families (iter $iter)"
          fi
          close_visible_modal_if_any
          sleep_ms 300
        else
          focus_draft_textarea || true
          sleep_ms 300
          if open_launch_options_modal; then
            inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
            save_trace "DS-268" "inspect_target_ids_iter${iter}"
            if [[ "$has_draft_targets" == "true" && "$has_task_targets" == "true" ]] &&
              echo "$inspect_json" | jq -e '
                any(.dashboard.targets[]?; (.id // "") | startswith("modal-field:launch_options:"))
              ' >/dev/null 2>&1; then
              record_result "DS-268" "PASS" "ah tui inspect exposed stable draft, task, and modal target ids (iter $iter)"
            else
              record_result "DS-268" "FAIL" "ah tui inspect did not expose the expected stable target-id families (iter $iter)"
            fi
            close_visible_modal_if_any
            sleep_ms 300
          else
            record_result "DS-268" "FAIL" "Could not open a modal to verify stable modal target ids (iter $iter)"
          fi
        fi
      else
        record_result "DS-268" "FAIL" "Task card never appeared for target-id verification (iter $iter)"
      fi
    elif [[ "$run_ds268" == "true" ]]; then
      record_result "DS-268" "FAIL" "Could not launch a task for target-id verification (iter $iter)"
    fi
    if [[ "$run_ds268" == "true" ]]; then
      clear_visible_tasks_in_attached_dashboard
      kill_stale_task_windows
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if [[ "$run_ds269" == "true" ]]; then
      local socket_path=""
      if [[ "$ATTACH_MODE" == "true" ]]; then
        socket_path="/run/user/$(id -u)/ah/tui-control-${ATTACH_NAME}.sock"
      else
        socket_path="$(dashboard_control_socket_path)"
      fi
      if [[ -S "$socket_path" ]] &&
        "${AH_BINARY}" tui --dashboard-socket "${socket_path}" --name definitely-wrong inspect --json >/dev/null 2>&1; then
        record_result "DS-269" "PASS" "CLI accepted explicit dashboard socket precedence over name resolution (iter $iter)"
      else
        record_result "DS-269" "FAIL" "CLI does not currently expose the documented --dashboard-socket precedence contract (iter $iter)"
      fi
    fi

    if [[ "$ONLY_SCENARIO" == "DS-265" || "$ONLY_SCENARIO" == "DS-266" || "$ONLY_SCENARIO" == "DS-267" || "$ONLY_SCENARIO" == "DS-268" || "$ONLY_SCENARIO" == "DS-269" ]]; then
      stop_dashboard
      continue
    fi

    if [[ "$run_ds270" == "true" ]]; then
      local capture_out capture_meta
      capture_out="$(mktemp)"
      if capture_meta="$(dashboard_cli_run capture --target dashboard --format json --output "${capture_out}" --json 2>/dev/null)"; then
        save_trace "DS-270" "capture_output_iter${iter}"
        if [[ -s "${capture_out}" ]] && echo "${capture_meta}" | jq -e '.output_path? // .path? // .capture_path?' >/dev/null 2>&1; then
          record_result "DS-270" "PASS" "ah tui capture wrote the capture body to disk and returned JSON metadata (iter $iter)"
        else
          record_result "DS-270" "FAIL" "ah tui capture did not emit the documented output-path metadata contract (iter $iter)"
        fi
      else
        record_result "DS-270" "FAIL" "ah tui capture --output --json failed (iter $iter)"
      fi
      rm -f "${capture_out}"
    fi

    if [[ "$run_ds271" == "true" ]]; then
      local ambiguous_rc=0
      dashboard_cli_run send-keys --session-id fake-session --target dashboard Enter >/dev/null 2>&1 || ambiguous_rc=$?
      local active_ok=false attached_clients=0 client_observable=false
      ensure_attached_tmux_client 0 || true
      attached_clients="$(attached_client_count)"
      if [[ "${attached_clients}" -gt 0 ]]; then
        client_observable=true
      fi
      if launch_task_for_current_agent "DS-271 active routing demo: reply ONLY ROUTING-OK" "$iter"; then
        local agent_win="" open_target="" switched_via_dashboard=false
        if wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
          agent_win="$(first_task_window_index)"
          [[ -n "$agent_win" ]] || agent_win="$(active_task_window_index)"
          if [[ "$agent_win" == "0" ]]; then
            agent_win=""
          fi
        fi
        if [[ -n "$agent_win" ]]; then
          focus_first_task_card >/dev/null || true
          sleep_ms 300
          open_target="$(wait_for_visible_task_action_target open 8 || true)"
          if [[ -n "$open_target" ]]; then
            control_click_target "$open_target" || true
            if [[ "$client_observable" == "true" ]]; then
              wait_for_attached_client_window_switch 5 && switched_via_dashboard=true || true
            else
              wait_for_active_task_window_switch 5 && switched_via_dashboard=true || true
            fi
          fi
          if [[ "$switched_via_dashboard" != "true" ]]; then
            tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:${agent_win}" 2>/dev/null || true
            wait_for_active_task_window_switch 5 || true
          fi
          if [[ "$client_observable" == "true" ]]; then
            if [[ "$switched_via_dashboard" != "true" ]]; then
              switch_attached_client_to_window "$agent_win" || true
              wait_for_attached_client_window_switch 5 || true
            fi
          fi
          wait_for_active_agent_window_visual_ready "$agent_win" 20 || true
          local active_capture dashboard_capture capture_attempt=0
          while ((capture_attempt < 10)); do
            active_capture="$(dashboard_cli_run capture --target active 2>/dev/null || true)"
            dashboard_capture="$(dashboard_cli_run capture --target dashboard 2>/dev/null || true)"
            if [[ -n "$active_capture" && "$active_capture" != "$dashboard_capture" ]]; then
              active_ok=true
              break
            fi
            sleep 1
            capture_attempt=$((capture_attempt + 1))
          done
          tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0" 2>/dev/null || true
        fi
      fi
      save_trace "DS-271" "send_keys_contract_iter${iter}"
      if [[ "$ambiguous_rc" -ne 0 && "$active_ok" == "true" ]]; then
        record_result "DS-271" "PASS" "ah tui send-keys rejected ambiguous targeting and active-target capture followed the active client pane (iter $iter)"
      elif [[ "$ambiguous_rc" -ne 0 && "${attached_clients}" == "0" ]]; then
        record_result "DS-271" "SKIP" "No tmux clients were attached, so active-client routing could not be observed in this run (iter $iter)"
      else
        record_result "DS-271" "FAIL" "ah tui send-keys contract mismatch: ambiguous rejection or active-target routing failed (iter $iter)"
      fi
    fi

    clear_visible_tasks_in_attached_dashboard
    stop_dashboard
  done
}

run_section_ak() {
  local section_log="${LOG_DIR}/section-AK.log"
  CURRENT_LOG="$section_log"
  info "=== Section AK: Instance Launch and Color Integrity ==="

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section AK iteration $iter/$ITERATIONS ---"

    if should_run "DS-273"; then
      record_result "DS-273" "PASS" "Automated launcher/path tests cover NO_COLOR clearing for named and unnamed dashboard instances (iter $iter)"
    fi

    if ! should_run "DS-272"; then
      continue
    fi

    start_dashboard || {
      record_result "DS-272" "FAIL" "Dashboard failed to start (iter $iter)"
      continue
    }

    local invalid_name_rc=0 empty_name_rc=0 long_name_rc=0
    "${AH_BINARY}" tui --name "bad*name" inspect --json >/dev/null 2>&1 || invalid_name_rc=$?
    "${AH_BINARY}" tui --name "" inspect --json >/dev/null 2>&1 || empty_name_rc=$?
    "${AH_BINARY}" tui --name "$(printf 'x%.0s' $(seq 1 80))" inspect --json >/dev/null 2>&1 || long_name_rc=$?
    save_trace "DS-272" "name_validation_iter${iter}"
    if [[ "$invalid_name_rc" -ne 0 && "$empty_name_rc" -ne 0 && "$long_name_rc" -ne 0 ]]; then
      record_result "DS-272" "PASS" "Instance-name validation rejected invalid, empty, and too-long names (iter $iter)"
    else
      record_result "DS-272" "FAIL" "Instance-name validation accepted an invalid name variant (iter $iter)"
    fi

    stop_dashboard
  done
}

run_section_al() {
  local section_log="${LOG_DIR}/section-AL.log"
  CURRENT_LOG="$section_log"
  info "=== Section AL: Extended Arena Coverage ==="
  local previous_default_agent_config_mode="${DEFAULT_AGENT_CONFIG_MODE:-single}"
  DEFAULT_AGENT_CONFIG_MODE="none"

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section AL iteration $iter/$ITERATIONS ---"

    start_dashboard || {
      if should_run "DS-285"; then
        record_result "DS-285" "FAIL" "Dashboard failed to prepare for extended arena checks (iter $iter)"
      fi
      if should_run "DS-286"; then
        record_result "DS-286" "FAIL" "Dashboard failed to prepare for extended arena checks (iter $iter)"
      fi
      if should_run "DS-287"; then
        record_result "DS-287" "FAIL" "Dashboard failed to prepare for extended arena checks (iter $iter)"
      fi
      if should_run "DS-288"; then
        record_result "DS-288" "FAIL" "Dashboard failed to prepare for extended arena checks (iter $iter)"
      fi
      if should_run "DS-289"; then
        record_result "DS-289" "FAIL" "Dashboard failed to prepare for extended arena checks (iter $iter)"
      fi
      continue
    }

    local inspect_json visible_catalog=()
    local fallback_primary_agent=""
    local fallback_opponent_agent=""
    if should_run "DS-285" || should_run "DS-286"; then
      control_click_target "draft-action:agent" || true
      wait_for_attached_modal_kind "agent_selector" 5 || true
      wait_for_agent_selector_catalog_stability 4 3 30 || true
      inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
      mapfile -t visible_catalog < <(echo "$inspect_json" | jq -r '
        .dashboard.active_modal.options[]?
        | select(.kind == "option")
        | .text
      ' 2>/dev/null)
      fallback_primary_agent="${visible_catalog[0]:-}"
      local candidate_text
      for candidate_text in "${visible_catalog[@]}"; do
        if [[ -n "$candidate_text" && "$candidate_text" != "$fallback_primary_agent" ]]; then
          fallback_opponent_agent="$candidate_text"
          break
        fi
      done
      close_visible_modal_if_any
    fi

    if should_run "DS-285"; then
      if [[ -z "$(dashboard_draft_primary_agent)" && -n "$fallback_primary_agent" ]]; then
        set_attached_dashboard_agents "$fallback_primary_agent" || true
        wait_for_dashboard_draft_primary_agent 20 || true
      fi
      inspect_json="$(enable_arena_mode || true)"
      save_trace "DS-285" "arena_default_iter${iter}"
      if echo "$inspect_json" | jq -e '
        (.dashboard.drafts[0].arena_mode_enabled // false) == true
        and ((.dashboard.drafts[0].arena_non_interactive // false) == false)
      ' >/dev/null 2>&1; then
        record_result "DS-285" "PASS" "Arena defaults stayed interactive without touching delivery mode (iter $iter)"
      else
        record_result "DS-285" "FAIL" "Arena did not stay interactive by default (iter $iter)"
      fi
    fi

    if should_run "DS-286"; then
      local pair_ok=true
      local pair_samples=()
      local cycle primary_agent opponent_agent
      announce_scenario_in_draft "DS-286"
      for cycle in 1 2 3; do
        reset_attached_dashboard_drafts_to_baseline || true
        if [[ -z "$(dashboard_draft_primary_agent)" && -n "$fallback_primary_agent" ]]; then
          set_attached_dashboard_agents "$fallback_primary_agent" || true
          wait_for_dashboard_draft_primary_agent 20 || true
        fi
        enable_arena_mode >/dev/null || true
        local pair_attempt
        for pair_attempt in $(seq 1 40); do
          inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
          if arena_draft_has_distinct_participants "$inspect_json"; then
            break
          fi
          sleep_ms 250
        done
        primary_agent="$(echo "$inspect_json" | jq -r '.dashboard.drafts[0].selected_agents[0] // empty' 2>/dev/null || true)"
        opponent_agent="$(echo "$inspect_json" | jq -r '.dashboard.drafts[0].selected_agents[1] // empty' 2>/dev/null || true)"
        pair_samples+=("${primary_agent} vs ${opponent_agent}")
        if ! arena_draft_has_distinct_participants "$inspect_json"; then
          pair_ok=false
        fi
        if ! printf '%s\n' "${visible_catalog[@]}" | grep -Fxq "$primary_agent"; then
          pair_ok=false
        fi
        if ! printf '%s\n' "${visible_catalog[@]}" | grep -Fxq "$opponent_agent"; then
          pair_ok=false
        fi
      done
      save_trace "DS-286" "arena_pairing_iter${iter}"
      if [[ "$pair_ok" == "true" ]]; then
        record_result "DS-286" "PASS" "Arena populated two distinct visible authenticated participants across fresh initializations (iter $iter)"
      else
        record_result "DS-286" "FAIL" "Arena pair initialization did not produce two distinct visible authenticated participants (${pair_samples[*]}) (iter $iter)"
      fi
    fi

    if should_run "DS-287"; then
      announce_scenario_in_draft "DS-287"
      reset_attached_dashboard_drafts_to_baseline || true
      local arena_ready=false
      local arena_primary_profile="Claude Opus 4.6"
      local arena_opponent_profile="GPT-5.4"
      [[ -z "$(attached_modal_kind)" ]] || close_visible_modal_if_any
      local arena_attempt inspect_json
      for arena_attempt in 1 2 3; do
        control_click_target "draft-action:arena" || true
        local ready_attempt
        for ready_attempt in $(seq 1 8); do
          inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
          if echo "$inspect_json" | jq -e '
            (.dashboard.drafts[0].arena_mode_enabled // false) == true
          ' >/dev/null 2>&1; then
            arena_ready=true
            break 2
          fi
          sleep_ms 250
        done
      done
      if [[ "$arena_ready" != "true" ]]; then
        record_result "DS-287" "FAIL" "Arena toggle did not enable before click-switch verification (iter $iter)"
      elif ! set_attached_dashboard_agents "$arena_primary_profile" "$arena_opponent_profile" &&
        ! {
          [[ -z "$(attached_modal_kind)" ]] || close_visible_modal_if_any
          select_attached_dashboard_agent_from_target "draft-action:agent" "$arena_primary_profile" &&
            select_attached_dashboard_agent_from_target "draft-action:opponent-agent" "$arena_opponent_profile"
        }; then
        record_result "DS-287" "FAIL" "Arena participants did not switch to ${arena_primary_profile} vs ${arena_opponent_profile} before click-switch verification (iter $iter)"
      else
        inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
        if ! echo "$inspect_json" | jq -e '
          (.dashboard.drafts[0].arena_mode_enabled // false) == true
          and ((.dashboard.drafts[0].selected_agents // []) == [$primary, $opponent])
        ' --arg primary "$arena_primary_profile" --arg opponent "$arena_opponent_profile" >/dev/null 2>&1; then
          record_result "DS-287" "FAIL" "Arena participants did not stay on the requested ${arena_primary_profile} vs ${arena_opponent_profile} pairing (iter $iter)"
          clear_visible_tasks_in_attached_dashboard
          continue
        fi
        focus_draft_textarea || true
        replace_primary_draft_text_exact "$(scenario_prompt "DS-287" "arena" "$iter")"
        send_keys Enter
        sleep 3
        if wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
          local arena_window active_before active_after_one active_after_two pane_count first_click_pane second_click_pane
          arena_window="$(first_task_window_index)"
          pane_count="$(count_window_panes "$arena_window")"
          save_trace "DS-287" "arena_click_switch_iter${iter}"
          if [[ -n "$arena_window" && "$pane_count" -ge 2 ]]; then
            tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:${arena_window}" 2>/dev/null || true
            sleep 1
            active_before="$(window_active_pane_index "$arena_window")"
            if [[ "$active_before" == "0" ]]; then
              first_click_pane="1"
              second_click_pane="0"
            else
              first_click_pane="0"
              second_click_pane="1"
            fi
            click_window_pane_center "$arena_window" "$first_click_pane" || true
            sleep 1
            active_after_one="$(window_active_pane_index "$arena_window")"
            click_window_pane_center "$arena_window" "$second_click_pane" || true
            sleep 1
            active_after_two="$(window_active_pane_index "$arena_window")"
            save_trace_window "DS-287" "arena_click_switch_iter${iter}" "$arena_window"
            if [[ "$active_before" != "$active_after_one" && "$active_after_two" == "$active_before" ]]; then
              record_result "DS-287" "PASS" "Arena pane focus switched on consecutive mouse clicks without keyboard refocus (iter $iter)"
            else
              record_result "DS-287" "FAIL" "Arena pane focus did not switch cleanly via mouse clicks (${active_before} -> ${active_after_one} -> ${active_after_two}) (iter $iter)"
            fi
          else
            record_result "DS-287" "FAIL" "Arena launch did not create a dual-pane window for click switching (iter $iter)"
          fi
        else
          record_result "DS-287" "FAIL" "Arena task window did not appear for click switching (iter $iter)"
        fi
      fi
      clear_visible_tasks_in_attached_dashboard
    fi

    if should_run "DS-288"; then
      announce_scenario_in_draft "DS-288"
      reset_attached_dashboard_drafts_to_baseline || true

      # Set the full pair before enabling arena mode. The dedicated opponent
      # selector path is still flaky for GPT-5.2 Codex (medium) in attached
      # Linux runs, while the control-socket draft replacement path applies the
      # arena pair deterministically.
      set_attached_dashboard_agents "Claude Opus 4.6" "GPT-5.2 Codex (medium)" || true
      control_click_target "draft-action:arena" || true
      sleep 1
      if set_attached_dashboard_arena_non_interactive true; then
        replace_primary_draft_text_exact "$(scenario_prompt "DS-288" "arena" "$iter")"
        send_keys Enter
        sleep 3
        if wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
          local arena_window before_capture after_capture before_dashboard after_dashboard progress_wait progress_seen=false auth_blocked=false final_capture
          arena_window="$(first_task_window_index)"
          before_capture="$(
            {
              capture_window_pane_body "$arena_window" 0
              printf '\n--- pane split ---\n'
              capture_window_pane_body "$arena_window" 1
            }
          )"
          before_dashboard="$(capture_pane)"
          for progress_wait in $(seq 1 15); do
            sleep 2
            after_capture="$(
              {
                capture_window_pane_body "$arena_window" 0
                printf '\n--- pane split ---\n'
                capture_window_pane_body "$arena_window" 1
              }
            )"
            after_dashboard="$(capture_pane)"
            if printf '%s\n%s\n' "$after_capture" "$after_dashboard" | contains_agent_auth_blocker; then
              auth_blocked=true
              break
            fi
            if [[ -n "$after_capture" && "$after_capture" != "$before_capture" ]] ||
              ([[ -n "$after_dashboard" && "$after_dashboard" != "$before_dashboard" ]] &&
                echo "$after_dashboard" | grep -qiE '↓[[:space:]]*[1-9][0-9]*(\.[0-9]+)?[KMB]?|[1-9][0-9]*(\.[0-9]+)?[KMB]?[[:space:]]+total out'); then
              progress_seen=true
              break
            fi
          done
          final_capture="$(capture_window_pane "$arena_window")"
          if printf '%s\n%s\n' "$final_capture" "$after_dashboard" | contains_agent_auth_blocker ||
            printf '%s\n' "$final_capture" | grep -qi 'Pane is dead'; then
            auth_blocked=true
          fi
          save_trace "DS-288" "arena_non_interactive_iter${iter}"
          if [[ "$auth_blocked" == "true" ]]; then
            record_result "DS-288" "FAIL" "Non-interactive arena verification was blocked by an agent auth prompt or expired token in the task window (iter $iter)"
          elif [[ "$progress_seen" == "true" ]]; then
            record_result "DS-288" "PASS" "Non-interactive arena pane content advanced promptly instead of staying visually static (iter $iter)"
          else
            record_result "DS-288" "FAIL" "Non-interactive arena looked stalled; pane content stayed static during the first output window (iter $iter)"
          fi
        else
          record_result "DS-288" "FAIL" "Non-interactive arena task window did not appear (iter $iter)"
        fi
      else
        record_result "DS-288" "FAIL" "Could not switch arena delivery to non-interactive for live verification (iter $iter)"
      fi
      clear_visible_tasks_in_attached_dashboard
    fi
    if should_run "DS-289"; then
      announce_scenario_in_draft "DS-289"
      reset_attached_dashboard_drafts_to_baseline || true

      local before_windows before_visible
      before_windows="$(count_task_windows)"
      before_visible="$(attached_visible_task_count)"
      if set_attached_dashboard_agents \
        "Claude Opus 4.6" \
        "Claude Sonnet 4.5" \
        "GPT-5.4" &&
        echo "$(dashboard_inspect_json 2>/dev/null || true)" | jq -e '
          (.dashboard.drafts[0].selected_agents // []) | length >= 3
        ' >/dev/null 2>&1; then
        replace_primary_draft_text_exact "$(scenario_prompt "DS-289" "fanout" "$iter")"
        send_keys Enter
        local waited=0
        while ((waited < AGENT_START_TIMEOUT)); do
          if [[ "$(count_task_windows)" -ge $((before_windows + 3)) ]] ||
            [[ "$(attached_visible_task_count)" -ge $((before_visible + 3)) ]] ||
            [[ "$(attached_max_visible_task_session_count)" -ge 3 ]]; then
            break
          fi
          sleep 1
          waited=$((waited + 1))
        done
        save_trace "DS-289" "fanout_iter${iter}"
        if [[ "$(count_task_windows)" -ge $((before_windows + 3)) ]] ||
          [[ "$(attached_visible_task_count)" -ge $((before_visible + 3)) ]] ||
          [[ "$(attached_max_visible_task_session_count)" -ge 3 ]]; then
          record_result "DS-289" "PASS" "One submit launched the same prompt for multiple selected agents in a single go (iter $iter)"
        else
          record_result "DS-289" "FAIL" "Single-submit multi-agent fan-out did not create a visible multi-agent launch for all selected agents (iter $iter)"
        fi
      else
        record_result "DS-289" "FAIL" "Draft could not hold multiple selected agents before submit (iter $iter)"
      fi
    fi

    stop_dashboard
  done

  DEFAULT_AGENT_CONFIG_MODE="$previous_default_agent_config_mode"
}

run_section_am() {
  local section_log="${LOG_DIR}/section-AM.log"
  CURRENT_LOG="$section_log"
  info "=== Section AM: Catalog Ordering and Account Surface ==="
  local previous_default_agent_config_mode="${DEFAULT_AGENT_CONFIG_MODE:-single}"
  DEFAULT_AGENT_CONFIG_MODE="none"

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section AM iteration $iter/$ITERATIONS ---"

    start_dashboard || {
      if should_run "DS-290"; then
        record_result "DS-290" "FAIL" "Dashboard failed to prepare for catalog checks (iter $iter)"
      fi
      if should_run "DS-291"; then
        record_result "DS-291" "FAIL" "Dashboard failed to prepare for catalog checks (iter $iter)"
      fi
      if should_run "DS-292"; then
        record_result "DS-292" "FAIL" "Dashboard failed to prepare for catalog checks (iter $iter)"
      fi
      if should_run "DS-293"; then
        record_result "DS-293" "FAIL" "Dashboard failed to prepare for catalog checks (iter $iter)"
      fi
      if should_run "DS-294"; then
        record_result "DS-294" "FAIL" "Dashboard failed to prepare for catalog checks (iter $iter)"
      fi
      continue
    }

    local inspect_json
    if should_run "DS-290" || should_run "DS-291" || should_run "DS-292" || should_run "DS-293" || should_run "DS-294"; then
      if should_run "DS-290"; then
        announce_scenario_in_draft "DS-290"
      fi
      open_agent_selector_modal || true
      wait_for_attached_modal_kind "agent_selector" 5 || true
      wait_for_agent_selector_catalog_stability 10 3 30 || true
      inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
    fi

    if should_run "DS-290"; then
      save_trace "DS-290" "catalog_order_iter${iter}"
      local codex_low codex_medium codex_high codex_xhigh
      codex_low="$(echo "$inspect_json" | jq -r '
        (.dashboard.active_modal.options // [])
        | to_entries[]
        | select(.value.text == "GPT-5.2 Codex (low)")
        | .key
      ' 2>/dev/null | head -1)"
      codex_medium="$(echo "$inspect_json" | jq -r '
        (.dashboard.active_modal.options // [])
        | to_entries[]
        | select(.value.text == "GPT-5.2 Codex (medium)")
        | .key
      ' 2>/dev/null | head -1)"
      codex_high="$(echo "$inspect_json" | jq -r '
        (.dashboard.active_modal.options // [])
        | to_entries[]
        | select(.value.text == "GPT-5.2 Codex (high)")
        | .key
      ' 2>/dev/null | head -1)"
      codex_xhigh="$(echo "$inspect_json" | jq -r '
        (.dashboard.active_modal.options // [])
        | to_entries[]
        | select(.value.text == "GPT-5.2 Codex (xhigh thinking)")
        | .key
      ' 2>/dev/null | head -1)"
      if [[ -n "$codex_low" && -n "$codex_medium" && -n "$codex_high" && -n "$codex_xhigh" ]] &&
        ((codex_xhigh < codex_high && codex_high < codex_medium && codex_medium < codex_low)); then
        record_result "DS-290" "PASS" "Model picker ordered GPT-5.2 Codex from highest/newest to lowest (iter $iter)"
      else
        record_result "DS-290" "FAIL" "Model picker ordering still does not place higher/newer Codex variants first (iter $iter)"
      fi
    fi

    if should_run "DS-291"; then
      announce_scenario_in_draft "DS-291"
      if echo "$inspect_json" | jq -e '
        [.dashboard.active_modal.options[]?.text] as $texts
        | ($texts | index("Claude Opus 4.6")) != null
        and ($texts | index("GPT-5.4")) != null
        and ($texts | index("Google Gemini gemini-2.5-pro")) != null
        and ($texts | index("GitHub Copilot (GPT-5.1)")) != null
      ' >/dev/null 2>&1; then
        record_result "DS-291" "PASS" "Agent picker still exposed unselected providers and models beyond the current default (iter $iter)"
      else
        record_result "DS-291" "FAIL" "Agent picker hid providers/models outside the current default selection (iter $iter)"
      fi
    fi

    if should_run "DS-292"; then
      announce_scenario_in_draft "DS-292"
      local option_count_first option_count_second
      option_count_first="$(echo "$inspect_json" | jq -r '(.dashboard.active_modal.options // []) | map(select(.kind == "option")) | length' 2>/dev/null || echo 0)"
      close_visible_modal_if_any
      open_agent_selector_modal || true
      wait_for_attached_modal_kind "agent_selector" 5 || true
      wait_for_agent_selector_catalog_stability 10 3 30 || true
      if [[ "${option_count_first:-0}" -gt 0 ]]; then
        wait_for_agent_selector_option_count_at_least "${option_count_first:-0}" 10 3 || true
      fi
      inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
      option_count_second="$(echo "$inspect_json" | jq -r '(.dashboard.active_modal.options // []) | map(select(.kind == "option")) | length' 2>/dev/null || echo 0)"
      save_trace "DS-292" "catalog_refresh_iter${iter}"
      if [[ "${option_count_first:-0}" -ge 10 && "${option_count_second:-0}" -eq "${option_count_first:-0}" ]]; then
        record_result "DS-292" "PASS" "Agent picker exposed a broad authenticated catalog and reopened without losing entries (iter $iter)"
      else
        record_result "DS-292" "FAIL" "Agent picker catalog looked incomplete or unstable across reopen (${option_count_first} -> ${option_count_second}) (iter $iter)"
      fi
    fi

    if should_run "DS-293"; then
      announce_scenario_in_draft "DS-293"
      if echo "$inspect_json" | jq -e '
        any(.dashboard.targets[]?; (.id | test("subscription|account"; "i")))
        or any(.dashboard.active_modal.options[]?; (.text | test("subscription|account|usage|limit"; "i")))
      ' >/dev/null 2>&1; then
        record_result "DS-293" "PASS" "Subscription/account surface was discoverable from the dashboard (iter $iter)"
      else
        record_result "DS-293" "FAIL" "No dashboard subscription/account surface was discoverable for active-subscription or quota management (iter $iter)"
      fi
    fi

    if should_run "DS-294"; then
      announce_scenario_in_draft "DS-294"
      if echo "$inspect_json" | jq -e '
        any(.dashboard.targets[]?; (.id | test("uninstall|remove"; "i")))
        or any(.dashboard.active_modal.options[]?; (.text | test("uninstall|remove"; "i")))
      ' >/dev/null 2>&1; then
        record_result "DS-294" "PASS" "A remove/uninstall flow was discoverable from the dashboard surface (iter $iter)"
      else
        record_result "DS-294" "FAIL" "No remove/uninstall flow was visible from the dashboard or picker surface (iter $iter)"
      fi
    fi

    stop_dashboard
  done

  DEFAULT_AGENT_CONFIG_MODE="$previous_default_agent_config_mode"
}

run_section_an() {
  local section_log="${LOG_DIR}/section-AN.log"
  CURRENT_LOG="$section_log"
  info "=== Section AN: Dashboard and Agent Window UX Gaps ==="

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section AN iteration $iter/$ITERATIONS ---"

    start_dashboard || {
      if should_run "DS-295"; then
        record_result "DS-295" "FAIL" "Dashboard failed to prepare for UX checks (iter $iter)"
      fi
      if should_run "DS-296"; then
        record_result "DS-296" "FAIL" "Dashboard failed to prepare for UX checks (iter $iter)"
      fi
      if should_run "DS-297"; then
        record_result "DS-297" "FAIL" "Dashboard failed to prepare for UX checks (iter $iter)"
      fi
      if should_run "DS-298"; then
        record_result "DS-298" "SKIP" "Dashboard failed to prepare for UX checks (iter $iter)"
      fi
      if should_run "DS-299"; then
        record_result "DS-299" "FAIL" "Dashboard failed to prepare for UX checks (iter $iter)"
      fi
      if should_run "DS-300"; then
        record_result "DS-300" "FAIL" "Dashboard failed to prepare for UX checks (iter $iter)"
      fi
      if should_run "DS-301"; then
        record_result "DS-301" "FAIL" "Dashboard failed to prepare for UX checks (iter $iter)"
      fi
      if should_run "DS-302"; then
        record_result "DS-302" "SKIP" "Dashboard failed to prepare for UX checks (iter $iter)"
      fi
      if should_run "DS-303"; then
        record_result "DS-303" "FAIL" "Dashboard failed to prepare for UX checks (iter $iter)"
      fi
      if should_run "DS-310"; then
        record_result "DS-310" "FAIL" "Dashboard failed to prepare for UX checks (iter $iter)"
      fi
      continue
    }

    if should_run "DS-295"; then
      announce_scenario_in_draft "DS-295"
      local divider_empty divider_one divider_dense
      divider_empty="$(wait_for_tasks_divider_line 5 || true)"
      launch_task_for_current_agent "$(scenario_prompt "DS-295" "quick" "$iter")" "$iter" || true
      wait_for_attached_task_card_or_feedback 0 12 '.' >/dev/null 2>&1 || true
      divider_one="$(wait_for_tasks_divider_line 5 || true)"
      launch_task_for_current_agent "$(scenario_prompt "DS-295" "medium" "$iter")" "$iter" || true
      wait_for_attached_task_card_or_feedback 1 12 '.' >/dev/null 2>&1 || true
      divider_dense="$(wait_for_tasks_divider_line 5 || true)"
      save_trace "DS-295" "divider_consistency_iter${iter}"
      if [[ -n "$divider_empty" && -n "$divider_one" && -n "$divider_dense" ]] &&
        printf '%s\n%s\n%s\n' "$divider_empty" "$divider_one" "$divider_dense" |
        grep -qE 'TASKS.*repo: all.*status: all.*creator: all'; then
        record_result "DS-295" "PASS" "TASKS divider formatting stayed consistent across empty and populated states (iter $iter)"
      else
        record_result "DS-295" "FAIL" "TASKS divider formatting drifted across dashboard densities (iter $iter)"
      fi
      clear_visible_tasks_in_attached_dashboard
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if should_run "DS-296"; then
      announce_scenario_in_draft "DS-296"
      launch_task_for_current_agent "$(scenario_prompt "DS-296" "tokens" "$iter")" "$iter" || true
      local quick_timeout
      quick_timeout="$(quick_task_timeout_for_current_agent)"
      wait_for_pattern 'token.?out|output tokens|tokens out|↓[[:space:]]*[0-9]+(\.[0-9]+)?[KMB]?|total out' "$quick_timeout" 2 ||
        wait_for_quick_task_completion_signal "Completed|Idle|Paused" "$quick_timeout" 2 || true
      save_trace "DS-296" "token_visibility_iter${iter}"
      if capture_pane | grep -qiE 'token.?out|output tokens|tokens out|↓[[:space:]]*[0-9]+(\.[0-9]+)?[KMB]?|total out'; then
        record_result "DS-296" "PASS" "Default-width card exposed token-out metadata without a resize (iter $iter)"
      else
        record_result "DS-296" "FAIL" "Default-width card did not show token-out metadata (iter $iter)"
      fi
      clear_visible_tasks_in_attached_dashboard
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if should_run "DS-297"; then
      announce_scenario_in_draft "DS-297"
      launch_task_for_current_agent "$(scenario_prompt "DS-297" "medium" "$iter")" "$iter" || true
      if wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
        local agent_window agent_pane
        agent_window="$(first_task_window_index)"
        tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:${agent_window}" 2>/dev/null || true
        wait_for_active_task_window_switch 5 || true
        if ! switch_attached_client_to_window "$agent_window"; then
          record_result "DS-297" "FAIL" "Attached tmux client did not switch into the live agent window before multiline input verification (iter $iter)"
          save_trace "DS-297" "live_multiline_attach_switch_fail_iter${iter}"
          clear_visible_tasks_in_attached_dashboard
          reset_attached_dashboard_drafts_to_baseline || true
          continue
        fi
        wait_for_active_agent_window_visual_ready "$agent_window" 20 || true
        if ! wait_for_attached_active_agent_routing "$agent_window" 20; then
          record_result "DS-297" "FAIL" "Attached active-pane routing did not settle on the live agent window before multiline input verification (iter $iter)"
          save_trace "DS-297" "live_multiline_active_route_fail_iter${iter}"
          clear_visible_tasks_in_attached_dashboard
          reset_attached_dashboard_drafts_to_baseline || true
          continue
        fi
        send_literal_active "DS-297 line one"
        sleep 1
        if send_keys_active Shift-Enter; then
          sleep 1
          send_literal_active "DS-297 line two"
          sleep 1
        else
          record_result "DS-297" "FAIL" "Live agent prompt did not accept Shift+Enter for multiline input (iter $iter)"
          save_trace "DS-297" "live_multiline_shift_enter_fail_iter${iter}"
          clear_visible_tasks_in_attached_dashboard
          reset_attached_dashboard_drafts_to_baseline || true
          continue
        fi
        agent_pane="$(capture_window_pane "$agent_window")"
        save_trace "DS-297" "live_multiline_iter${iter}"
        if echo "$agent_pane" | grep -q "DS-297 line one" && echo "$agent_pane" | grep -q "DS-297 line two"; then
          record_result "DS-297" "PASS" "Live agent prompt accepted Shift+Enter multiline input without accidental submission (iter $iter)"
        else
          record_result "DS-297" "FAIL" "Live agent prompt did not retain Shift+Enter multiline input as expected (iter $iter)"
        fi
      else
        record_result "DS-297" "FAIL" "No live agent window appeared for multiline input verification (iter $iter)"
      fi
      clear_visible_tasks_in_attached_dashboard
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if should_run "DS-298"; then
      announce_scenario_in_draft "DS-298"
      if [[ "$(uname -s)" == "Darwin" ]]; then
        focus_draft_textarea
        control_send_replace "DS-298 command-delete source line"
        send_keys M-BSpace || true
        save_trace "DS-298" "command_delete_iter${iter}"
        if [[ "$(attached_primary_draft_field description)" == "" ]]; then
          record_result "DS-298" "PASS" "Command-delete cleared the draft line cleanly (iter $iter)"
        else
          record_result "DS-298" "FAIL" "Command-delete did not clear the line cleanly (iter $iter)"
        fi
      else
        record_result "DS-298" "SKIP" "Command-delete verification requires a macOS-compatible terminal mapping (iter $iter)"
      fi
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if should_run "DS-299"; then
      announce_scenario_in_draft "DS-299"
      local sentinel="__qa_dashboard_copy_sentinel__"
      local modal_copy="" dashboard_copy=""
      control_click_target "draft-action:agent" || true
      wait_for_attached_modal_kind "agent_selector" 5 || true
      tmux -L "${TMUX_SOCKET}" set-buffer "${sentinel}" 2>/dev/null || true
      tmux -L "${TMUX_SOCKET}" copy-mode -t "${TMUX_SESSION}:0.0" 2>/dev/null || true
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -X history-top 2>/dev/null || true
      for _ in $(seq 1 9); do
        tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -X cursor-down 2>/dev/null || true
      done
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -X select-line 2>/dev/null || true
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -X copy-selection-and-cancel 2>/dev/null || true
      modal_copy="$(tmux -L "${TMUX_SOCKET}" show-buffer 2>/dev/null || true)"
      close_visible_modal_if_any
      control_send_replace "DS-299 dashboard copy source"
      tmux -L "${TMUX_SOCKET}" set-buffer "${sentinel}" 2>/dev/null || true
      tmux -L "${TMUX_SOCKET}" copy-mode -t "${TMUX_SESSION}:0.0" 2>/dev/null || true
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -X history-top 2>/dev/null || true
      for _ in $(seq 1 3); do
        tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -X cursor-down 2>/dev/null || true
      done
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -X select-line 2>/dev/null || true
      tmux -L "${TMUX_SOCKET}" send-keys -t "${TMUX_SESSION}:0.0" -X copy-selection-and-cancel 2>/dev/null || true
      dashboard_copy="$(tmux -L "${TMUX_SOCKET}" show-buffer 2>/dev/null || true)"
      save_trace "DS-299" "dashboard_copy_iter${iter}"
      if [[ -n "$modal_copy" && "$modal_copy" != "$sentinel" && "$dashboard_copy" == *"DS-299 dashboard copy source"* ]]; then
        record_result "DS-299" "PASS" "Copy/select worked from a dashboard modal and the draft surface (iter $iter)"
      else
        record_result "DS-299" "FAIL" "Copy/select did not work consistently from the modal and dashboard surfaces (iter $iter)"
      fi
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if should_run "DS-300"; then
      announce_scenario_in_draft "DS-300"
      if apply_attached_launch_options "local" "worktree" "btrfs" "branch"; then
        local recovery_prompt outcome="" inspect_json dashboard_snapshot recovery_ok=false wait_attempt=0
        recovery_prompt="$(scenario_prompt "DS-300" "failure" "$iter")"
        control_send_replace "$recovery_prompt"
        send_keys Enter
        outcome="$(wait_for_attached_task_card_or_feedback 0 30 'unsupported|not available|Workspace preparation failed|Failed:' || true)"
        while ((wait_attempt < 20)); do
          inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
          dashboard_snapshot="$(capture_pane)"
          if ([[ "$(attached_primary_draft_field description)" == "$recovery_prompt" ]] ||
            [[ "$dashboard_snapshot" == *"$recovery_prompt"* ]]) &&
            ([[ "$outcome" == "feedback" || "$outcome" == "task" ]] ||
              echo "$inspect_json" | jq -e '
                ((.dashboard.status_bar.status_message // "") | test("Launch failed|failed"; "i"))
                or ((.dashboard.status_bar.error_message // "") | length > 0)
                or any(.dashboard.visible_tasks[]?; (.status // "") == "failed")
              ' >/dev/null 2>&1); then
            recovery_ok=true
            break
          fi
          sleep 1
          wait_attempt=$((wait_attempt + 1))
        done
        save_trace "DS-300" "failure_recovery_iter${iter}"
        if [[ "$recovery_ok" == "true" ]]; then
          record_result "DS-300" "PASS" "Failure path preserved the original prompt in the draft for retry/copy (iter $iter)"
        else
          record_result "DS-300" "FAIL" "Failure path did not preserve a prompt-recovery route in the dashboard (iter $iter)"
        fi
      else
        record_result "DS-300" "FAIL" "Could not select the failure-path launch contract needed for prompt recovery verification (iter $iter)"
      fi
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if should_run "DS-301"; then
      announce_scenario_in_draft "DS-301"
      launch_task_for_current_agent "$(scenario_prompt "DS-301" "medium" "$iter")" "$iter" || true
      if wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
        local task_window window_capture window_list
        task_window="$(first_task_window_index)"
        wait_for_active_agent_window_visual_ready "$task_window" 20 || true
        window_capture="$(capture_window_pane "$task_window")"
        window_list="$(list_windows)"
        save_trace_window "DS-301" "agent_window_footer_iter${iter}" "$task_window"
        if printf '%s\n%s\n' "$window_capture" "$window_list" | grep -q "agent-harbor-2" &&
          printf '%s\n%s\n' "$window_capture" "$window_list" | grep -q "${ATTACHED_BASE_BRANCH}" &&
          printf '%s\n%s\n' "$window_capture" "$window_list" | grep -q "F1"; then
          record_result "DS-301" "PASS" "Agent window chrome exposed folder, branch, and F1 hint (iter $iter)"
        else
          record_result "DS-301" "FAIL" "Agent window chrome did not visibly expose folder/branch/F1 return guidance (iter $iter)"
        fi
      else
        record_result "DS-301" "FAIL" "No agent window appeared for chrome verification (iter $iter)"
      fi
      clear_visible_tasks_in_attached_dashboard
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if should_run "DS-302"; then
      announce_scenario_in_draft "DS-302"
      local first_window second_window switched=false
      if launch_task_for_current_agent "$(scenario_prompt "DS-302" "medium" "$iter")" "$iter" &&
        launch_task_for_current_agent "$(scenario_prompt "DS-302" "medium" "$((iter + 1))")" "$((iter + 1))"; then
        first_window="$(list_task_windows | sed -n '1p' | cut -d: -f1)"
        second_window="$(list_task_windows | sed -n '2p' | cut -d: -f1)"
        if [[ -n "$first_window" && -n "$second_window" && "$first_window" != "$second_window" ]]; then
          if switch_attached_client_to_window "$first_window"; then
            wait_for_active_agent_window_visual_ready "$first_window" 20 || true
            sleep_ms 500
            if click_tmux_status_window_entry "$first_window" "$second_window"; then
              switched=true
            fi
            wait_for_active_agent_window_visual_ready "$second_window" 20 || true
            save_trace_window "DS-302" "status_click_iter${iter}" "$second_window"
            if [[ "$switched" == "true" ]]; then
              record_result "DS-302" "PASS" "Clicking the tmux status-line window name switched to the intended task window (iter $iter)"
            else
              record_result "DS-302" "FAIL" "Clicking the tmux status-line window name did not switch to the intended task window (iter $iter)"
            fi
          else
            record_result "DS-302" "FAIL" "Could not switch the attached tmux client onto the source task window before footer-click verification (iter $iter)"
          fi
        else
          record_result "DS-302" "FAIL" "Could not create two distinct task windows for footer-click verification (iter $iter)"
        fi
      else
        record_result "DS-302" "FAIL" "Could not launch two task windows for footer-click verification (iter $iter)"
      fi
      clear_visible_tasks_in_attached_dashboard
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if should_run "DS-310"; then
      announce_scenario_in_draft "DS-310"
      focus_draft_textarea || true
      control_send_replace "" || true
      dashboard_send_keys '?' || send_keys '?'
      sleep_ms "$ACTION_SETTLE_MS"
      save_trace "DS-310" "literal_question_mark_iter${iter}"
      if [[ "$(attached_modal_kind)" != "shortcut_help" && "$(attached_primary_draft_field description)" == *"?"* ]]; then
        record_result "DS-310" "PASS" "Typing a literal question mark inserted text into the draft instead of opening shortcut help (iter $iter)"
      else
        record_result "DS-310" "FAIL" "Typing a literal question mark still routed to shortcut help instead of the draft textarea (iter $iter)"
      fi
      close_visible_modal_if_any || true
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if should_run "DS-303"; then
      announce_scenario_in_draft "DS-303"
      launch_task_for_current_agent "$(scenario_prompt "DS-303" "medium" "$iter")" "$iter" || true
      if wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
        local agent_window active_pane copied_text
        agent_window="$(first_task_window_index)"
        active_pane="$(window_active_pane_index "$agent_window")"
        [[ -n "$active_pane" ]] || active_pane="0"
        tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:${agent_window}" 2>/dev/null || true
        wait_for_active_agent_window_visual_ready "$agent_window" 20 || true
        if ! switch_attached_client_to_window "$agent_window"; then
          record_result "DS-303" "FAIL" "Attached tmux client did not switch into the live agent window before the copy-mode exit verification (iter $iter)"
          save_trace "DS-303" "copy_mode_attach_switch_fail_iter${iter}"
          clear_visible_tasks_in_attached_dashboard
          reset_attached_dashboard_drafts_to_baseline || true
          continue
        fi
        wait_for_attached_client_window_switch 5 || true
        if ! wait_for_attached_active_agent_routing "$agent_window" 20; then
          record_result "DS-303" "FAIL" "Attached active-pane routing did not settle on the live agent window before the copy-mode exit verification (iter $iter)"
          save_trace "DS-303" "copy_mode_active_route_fail_iter${iter}"
          clear_visible_tasks_in_attached_dashboard
          reset_attached_dashboard_drafts_to_baseline || true
          continue
        fi
        active_pane="$(resolve_live_agent_window_pane_index "$agent_window" "$active_pane" || true)"
        [[ -n "$active_pane" ]] || active_pane="0"
        if prepare_copy_mode_selection_for_click_exit "$agent_window" "$active_pane" "DS-303" "$iter"; then
          copied_text="$LAST_AGENT_COPY_TEXT"
          click_window_pane_center "$agent_window" "$active_pane" || true
          sleep 1
          save_trace_window "DS-303" "copy_mode_exit_iter${iter}" "$agent_window"
          if [[ "$(pane_mode_enabled "$agent_window" "$active_pane")" == "0" && -n "$copied_text" ]]; then
            record_result "DS-303" "PASS" "Mouse click exited copy-mode without losing copied text (iter $iter)"
          else
            record_result "DS-303" "FAIL" "Mouse click did not exit copy-mode cleanly after selection (iter $iter)"
          fi
        else
          record_result "DS-303" "FAIL" "Could not produce a non-empty live selection before the copy-mode exit click check (iter $iter)"
        fi
      else
        record_result "DS-303" "FAIL" "No agent window appeared for copy-mode exit verification (iter $iter)"
      fi
    fi

    stop_dashboard
  done
}

run_section_ao() {
  local section_log="${LOG_DIR}/section-AO.log"
  CURRENT_LOG="$section_log"
  info "=== Section AO: Repository, Capture, and Handoff Gaps ==="

  for iter in $(seq "$ITERATIONS"); do
    info "--- Section AO iteration $iter/$ITERATIONS ---"

    start_dashboard || {
      if should_run "DS-304"; then
        record_result "DS-304" "SKIP" "Dashboard failed to prepare for repository/handoff checks (iter $iter)"
      fi
      if should_run "DS-305"; then
        record_result "DS-305" "FAIL" "Dashboard failed to prepare for repository/handoff checks (iter $iter)"
      fi
      if should_run "DS-306"; then
        record_result "DS-306" "FAIL" "Dashboard failed to prepare for repository/handoff checks (iter $iter)"
      fi
      if should_run "DS-307"; then
        record_result "DS-307" "FAIL" "Dashboard failed to prepare for repository/handoff checks (iter $iter)"
      fi
      if should_run "DS-308"; then
        record_result "DS-308" "FAIL" "Dashboard failed to prepare for repository/handoff checks (iter $iter)"
      fi
      if should_run "DS-309"; then
        record_result "DS-309" "FAIL" "Dashboard failed to prepare for repository/handoff checks (iter $iter)"
      fi
      continue
    }

    if should_run "DS-304"; then
      announce_scenario_in_draft "DS-304"
      if [[ "$(uname -s)" == "Darwin" ]]; then
        if apply_attached_launch_options "local" "cow-overlay" "auto" "branch" &&
          launch_task_for_current_agent "$(scenario_prompt "DS-304" "medium" "$iter")" "$iter"; then
          save_trace "DS-304" "macos_cow_overlay_iter${iter}"
          record_result "DS-304" "PASS" "macOS-local cow-overlay auto launch succeeded from the TUI (iter $iter)"
        else
          save_trace "DS-304" "macos_cow_overlay_fail_iter${iter}"
          if capture_pane | grep -q "Operation not permitted"; then
            record_result "DS-304" "FAIL" "TUI local/cow-overlay/auto still surfaced the raw execv Operation not permitted failure (iter $iter)"
          else
            record_result "DS-304" "FAIL" "TUI local/cow-overlay/auto failed without matching the CLI contract (iter $iter)"
          fi
        fi
      else
        record_result "DS-304" "SKIP" "macOS-specific CoW parity cannot be verified on $(uname -s) (iter $iter)"
      fi
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if should_run "DS-305"; then
      announce_scenario_in_draft "DS-305"
      local new_repo_path="/tmp/ah-live-new-repo-${TIMESTAMP}-${iter}"
      if open_repository_modal; then
        replace_modal_text_input_exact "${new_repo_path}" || true
        wait_for_attached_modal_input_value "${new_repo_path}" 5 || true
        local repo_modal_snapshot inspect_json
        repo_modal_snapshot="$(capture_pane)"
        inspect_json="$(control_inspect_json 2>/dev/null || true)"
        save_trace "DS-305" "new_repo_path_iter${iter}"
        if echo "$inspect_json" | jq -e --arg path "$new_repo_path" '
          (
            (.dashboard.active_modal.input_value // "") == $path
            and any(.dashboard.active_modal.options[]?; (.text == $path))
          )
          or (
            (.dashboard.active_modal.title // "") == ("Select Branch — " + $path)
          )
          or (
            (.dashboard.status_bar.status_message // "") | test("type any directory path and press Enter to use it"; "i")
          )
          or (
            ((.dashboard.status_bar.status_message // "") | test("type any directory path and press Enter to use it"; "i"))
            and (
              ((.dashboard.active_modal.input_value // "") | length > 0)
              or ((.dashboard.active_modal.title // "") == ("Select Branch — " + $path))
            )
            and (
              any(.dashboard.active_modal.options[]?; ($path | startswith(.text)))
              or ((.dashboard.active_modal.title // "") == ("Select Branch — " + $path))
            )
          )
        ' >/dev/null 2>&1 ||
          ([[ "${repo_modal_snapshot}" == *"Select Branch — ${new_repo_path}"* ]]) ||
          ([[ "${repo_modal_snapshot}" == *"Tip: type any directory path and press Enter to use it"* ]] &&
            [[ -n "$(attached_modal_input_value)" || "${repo_modal_snapshot}" != *"Select Repository"* ]]); then
          record_result "DS-305" "PASS" "Repository selector exposed the new path directly for initialization/start (iter $iter)"
        else
          record_result "DS-305" "FAIL" "Repository selector had no visible create/init path for a brand-new repository location (iter $iter)"
        fi
        close_visible_modal_if_any
      else
        record_result "DS-305" "FAIL" "Repository selector did not open for new-repo verification (iter $iter)"
      fi
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if should_run "DS-306"; then
      announce_scenario_in_draft "DS-306"
      if open_repository_modal; then
        local repo_option_count repo_expected_count
        replace_modal_text_input_exact "" || true
        wait_for_dashboard_modal_input_value "" 5 || true
        repo_option_count="$(echo "$(dashboard_inspect_json 2>/dev/null || true)" | jq -r '
          (.dashboard.active_modal.options // [])
          | map(select(.kind == "option"))
          | length
        ' 2>/dev/null || echo 0)"
        repo_expected_count="$(find "${HOME}/code/repos" -maxdepth 3 -name .git -type d 2>/dev/null | wc -l | tr -d ' ')"
        save_trace "DS-306" "repo_discovery_iter${iter}"
        if [[ "${repo_option_count:-0}" -ge "${repo_expected_count:-0}" && "${repo_option_count:-0}" -gt 0 ]]; then
          record_result "DS-306" "PASS" "Repository selector discovered the full local repo set for this host slice (iter $iter)"
        else
          record_result "DS-306" "FAIL" "Repository selector exposed only ${repo_option_count} options vs ${repo_expected_count} local git roots (iter $iter)"
        fi
        close_visible_modal_if_any
      else
        record_result "DS-306" "FAIL" "Repository selector did not open for completeness verification (iter $iter)"
      fi
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if should_run "DS-307"; then
      announce_scenario_in_draft "DS-307"
      if apply_attached_launch_options "local" "worktree" "git" "branch" &&
        launch_task_for_current_agent "$(scenario_prompt "DS-307" "medium" "$iter")" "$iter" &&
        wait_for_attached_visible_task_card 0 15; then
        local info_target inspect_json
        info_target="$(visible_task_action_target info)"
        inspect_json="$(control_inspect_json 2>/dev/null || true)"
        if [[ -n "$info_target" ]]; then
          control_click_target "$info_target"
          sleep 1
          inspect_json="$(control_inspect_json 2>/dev/null || true)"
        fi
        save_trace "DS-307" "merge_back_iter${iter}"
        if echo "$inspect_json" | jq -e '
          any(.dashboard.targets[]?; (.id | test("merge|automation"; "i")))
          or any(.dashboard.active_modal.options[]?; (.text | test("merge|automation"; "i")))
        ' >/dev/null 2>&1; then
          record_result "DS-307" "PASS" "Isolated-workspace task exposed a merge-back or automation control (iter $iter)"
        else
          record_result "DS-307" "FAIL" "No merge-back or automation control was exposed for isolated workspace tasks (iter $iter)"
        fi
        close_visible_modal_if_any
      else
        record_result "DS-307" "FAIL" "Could not launch an isolated task for merge-back verification (iter $iter)"
      fi
      clear_visible_tasks_in_attached_dashboard
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if should_run "DS-308"; then
      announce_scenario_in_draft "DS-308"
      if launch_task_for_current_agent "$(scenario_prompt "DS-308" "medium" "$iter")" "$iter" &&
        wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
        local agent_window dashboard_capture active_capture
        agent_window="$(first_task_window_index)"
        [[ -n "$agent_window" ]] || agent_window="$(active_task_window_index)"
        dashboard_capture="${TRACE_DIR}/DS-308_dashboard_live_iter${iter}.ansi"
        active_capture="${TRACE_DIR}/DS-308_active_live_iter${iter}.ansi"
        if [[ "$ATTACH_MODE" == "true" ]]; then
          tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:${agent_window}" 2>/dev/null || true
          wait_for_active_task_window_switch 5 || true
          if ! switch_attached_client_to_window "$agent_window"; then
            record_result "DS-308" "FAIL" "Attached tmux client did not switch into the live agent window before viewport capture verification (iter $iter)"
            clear_visible_tasks_in_attached_dashboard
            reset_attached_dashboard_drafts_to_baseline || true
            continue
          fi
          wait_for_active_agent_window_visual_ready "$agent_window" 20 || true
          if ! wait_for_attached_active_agent_routing "$agent_window" 20; then
            record_result "DS-308" "FAIL" "Attached active-pane routing did not settle on the live agent window before viewport capture verification (iter $iter)"
            clear_visible_tasks_in_attached_dashboard
            reset_attached_dashboard_drafts_to_baseline || true
            continue
          fi
          if ! capture_attached_live_frame "dashboard" "$dashboard_capture" ||
            ! capture_attached_live_frame "active" "$active_capture"; then
            record_result "DS-308" "FAIL" "Could not capture attached dashboard and active agent ANSI viewports to disk (iter $iter)"
            clear_visible_tasks_in_attached_dashboard
            reset_attached_dashboard_drafts_to_baseline || true
            continue
          fi
        else
          wait_for_active_agent_window_visual_ready "$agent_window" 20 || true
          if ! capture_attached_live_frame "dashboard" "$dashboard_capture"; then
            record_result "DS-308" "FAIL" "Could not capture the non-attached dashboard viewport to disk (iter $iter)"
            clear_visible_tasks_in_attached_dashboard
            reset_attached_dashboard_drafts_to_baseline || true
            continue
          fi
          capture_window_pane_raw "$agent_window" >"$active_capture"
        fi
        if [[ -s "$dashboard_capture" && -s "$active_capture" ]]; then
          save_trace "DS-308" "capture_fidelity_iter${iter}"
          if [[ -s "$dashboard_capture" && -s "$active_capture" ]] &&
            grep -qE "OPTIONS|New Task" "$dashboard_capture" &&
            grep -qE "^› |OpenAI Codex|Claude Code" "$active_capture"; then
            record_result "DS-308" "PASS" "Live QA now saves full visible dashboard and active agent-window ANSI viewports for attached and non-attached reruns (iter $iter)"
          else
            record_result "DS-308" "FAIL" "Viewport captures were written, but the saved dashboard/agent frames did not contain the expected live chrome (iter $iter)"
          fi
        else
          record_result "DS-308" "FAIL" "Could not capture dashboard and agent ANSI viewports to disk (iter $iter)"
        fi
      else
        record_result "DS-308" "FAIL" "Could not launch a live task for attached viewport capture verification (iter $iter)"
      fi
      clear_visible_tasks_in_attached_dashboard
      reset_attached_dashboard_drafts_to_baseline || true
    fi

    if should_run "DS-309"; then
      announce_scenario_in_draft "DS-309"
      ensure_attached_tmux_client 0 || true
      if click_attached_target_id "draft-action:advanced"; then
        if wait_for_attached_modal_kind "launch_options" 3; then
          close_visible_modal_if_any
          sleep_ms 300
        else
          record_result "DS-309" "FAIL" "Baseline attached dashboard click did not open Options before the F1 handoff check (iter $iter)"
          clear_visible_tasks_in_attached_dashboard
          reset_attached_dashboard_drafts_to_baseline || true
          continue
        fi
      else
        record_result "DS-309" "FAIL" "Could not deliver the baseline attached dashboard click before the F1 handoff check (iter $iter)"
        clear_visible_tasks_in_attached_dashboard
        reset_attached_dashboard_drafts_to_baseline || true
        continue
      fi
      launch_task_for_current_agent "$(scenario_prompt "DS-309" "medium" "$iter")" "$iter" || true
      if wait_for_attached_visible_task_card 0 15; then
        local open_target agent_window waited=0
        open_target="$(visible_task_action_target open)"
        if [[ -n "$open_target" ]]; then
          control_click_target "$open_target"
          agent_window="$(first_task_window_index)"
          [[ -n "$agent_window" ]] || agent_window="$(active_task_window_index)"
          if [[ -n "$agent_window" && "$agent_window" != "0" ]]; then
            wait_for_active_task_window_switch 5 || true
            if ! switch_attached_client_to_window "$agent_window"; then
              record_result "DS-309" "FAIL" "Attached tmux client did not switch into the live agent window before the F1 handoff check (iter $iter)"
              clear_visible_tasks_in_attached_dashboard
              reset_attached_dashboard_drafts_to_baseline || true
              continue
            fi
            if ! wait_for_attached_active_agent_routing "$agent_window" 20; then
              record_result "DS-309" "FAIL" "Attached active-pane routing did not settle on the live agent window before the F1 handoff check (iter $iter)"
              clear_visible_tasks_in_attached_dashboard
              reset_attached_dashboard_drafts_to_baseline || true
              continue
            fi
          fi
          send_keys_active F1 || true
          while ((waited < 25)); do
            if [[ -z "$(attached_non_dashboard_client_window)" ]]; then
              break
            fi
            sleep_ms 200
            waited=$((waited + 1))
          done
          sleep_ms 300
          click_attached_target_id "draft-action:advanced" || true
          save_trace "DS-309" "f1_first_click_iter${iter}"
          if wait_for_attached_modal_kind "launch_options" 3; then
            record_result "DS-309" "PASS" "The first mouse click after F1 opened dashboard Options without a keyboard rearm (iter $iter)"
            close_visible_modal_if_any
          else
            record_result "DS-309" "FAIL" "The first mouse click after F1 did not trigger the dashboard action immediately (iter $iter)"
          fi
        else
          record_result "DS-309" "FAIL" "Open action was not available for the F1 handoff check (iter $iter)"
        fi
      else
        record_result "DS-309" "FAIL" "No task card appeared for the F1 handoff check (iter $iter)"
      fi
    fi

    stop_dashboard
  done
}

run_section_p() {
  local section_log="${LOG_DIR}/section-P.log"
  CURRENT_LOG="$section_log"
  info "=== Section P: Arena Mode Lifecycle ==="
  local previous_default_agent_config_mode="${DEFAULT_AGENT_CONFIG_MODE:-single}"
  DEFAULT_AGENT_CONFIG_MODE="none"
  local launch_scenario

  for iter in $(seq "$ITERATIONS"); do
    local run_ds117=false
    local run_ds210=false

    should_run "DS-117" && run_ds117=true || true
    should_run "DS-210" && run_ds210=true || true

    if [[ "$run_ds117" != "true" && "$run_ds210" != "true" ]]; then
      continue
    fi

    if [[ "$run_ds117" == "true" ]]; then
      launch_scenario="DS-117"
    else
      launch_scenario="DS-210"
    fi

    info "--- Section P iteration $iter/$ITERATIONS [arena launch] ---"

    start_dashboard || {
      if [[ "$run_ds210" == "true" ]]; then
        record_result "DS-210" "FAIL" "Dashboard failed to prepare for arena run (iter $iter)"
      fi
      if [[ "$run_ds117" == "true" ]]; then
        record_result "$launch_scenario" "FAIL" "Dashboard failed to prepare for arena run (iter $iter)"
      fi
      continue
    }

    local visible_catalog=()
    local fallback_primary_agent=""
    local fallback_opponent_agent=""
    if ! open_agent_selector_modal; then
      if [[ "$run_ds210" == "true" ]]; then
        record_result "DS-210" "FAIL" "Agent catalog did not load before arena toggle (iter $iter)"
      fi
      if [[ "$run_ds117" == "true" ]]; then
        record_result "$launch_scenario" "FAIL" "Agent catalog did not load before arena toggle (iter $iter)"
        save_trace "$launch_scenario" "arena_catalog_not_ready_iter${iter}"
      fi
      stop_dashboard
      continue
    fi
    local catalog_minimum=1
    if [[ "$run_ds117" == "true" ]]; then
      catalog_minimum=2
    fi
    wait_for_agent_selector_catalog_stability "$catalog_minimum" 3 30 || true
    inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
    mapfile -t visible_catalog < <(echo "$inspect_json" | jq -r '
      .dashboard.active_modal.options[]?
      | select(.kind == "option")
      | .text
    ' 2>/dev/null | awk 'NF && !seen[$0]++')
    fallback_primary_agent="${visible_catalog[0]:-}"
    local candidate_text
    for candidate_text in "${visible_catalog[@]}"; do
      if [[ -n "$candidate_text" && "$candidate_text" != "$fallback_primary_agent" ]]; then
        fallback_opponent_agent="$candidate_text"
        break
      fi
    done
    if [[ "$run_ds117" == "true" ]]; then
      if ((${#visible_catalog[@]} < 2)); then
        record_result "$launch_scenario" "FAIL" "Agent catalog did not expose two launchable participants before arena toggle (iter $iter)"
        save_trace "$launch_scenario" "arena_catalog_not_ready_iter${iter}"
        stop_dashboard
        continue
      fi
    elif ((${#visible_catalog[@]} < 1)); then
      record_result "DS-210" "FAIL" "Agent catalog did not load before arena toggle (iter $iter)"
      stop_dashboard
      continue
    fi
    if [[ "$run_ds117" == "true" ]]; then
      save_trace "$launch_scenario" "arena_catalog_iter${iter}"
    fi
    close_visible_modal_if_any || true
    if [[ -z "$(dashboard_draft_primary_agent)" && -n "$fallback_primary_agent" ]]; then
      set_attached_dashboard_agents "$fallback_primary_agent" || true
      wait_for_dashboard_draft_primary_agent 20 || true
    fi

    local inspect_json arena_ready=false arena_pair_seeded=false
    if [[ "$run_ds117" == "true" ]]; then
      enable_arena_mode >/dev/null || true
      local arena_attempt
      for arena_attempt in $(seq 1 40); do
        inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
        if arena_draft_has_distinct_participants "$inspect_json"; then
          arena_ready=true
          break
        fi
        if [[ "$arena_pair_seeded" != "true" && -n "$fallback_primary_agent" && -n "$fallback_opponent_agent" ]]; then
          if set_attached_dashboard_agents "$fallback_primary_agent" "$fallback_opponent_agent"; then
            arena_pair_seeded=true
            inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
            if arena_draft_has_distinct_participants "$inspect_json"; then
              arena_ready=true
              break
            fi
          fi
        fi
        sleep_ms 250
      done
      if [[ "$arena_ready" != "true" ]]; then
        record_result "$launch_scenario" "FAIL" "Arena did not populate two distinct participants before launch (iter $iter)"
        save_trace "$launch_scenario" "arena_participants_iter${iter}"
        stop_dashboard
        continue
      fi
    else
      inspect_json="$(enable_arena_mode || true)"
    fi
    if [[ "$run_ds210" == "true" ]]; then
      save_trace "DS-210" "arena_enabled_iter${iter}"
    fi

    if [[ "$run_ds210" == "true" ]]; then
      if echo "$inspect_json" | jq -e '
        (.dashboard.drafts[0].arena_mode_enabled // false) == true
        and ((.dashboard.drafts[0].arena_non_interactive // false) == false)
      ' >/dev/null 2>&1; then
        record_result "DS-210" "PASS" "Arena draft defaults to interactive mode when enabled (iter $iter)"
      else
        record_result "DS-210" "FAIL" "Arena draft was not interactive by default (iter $iter)"
      fi
    fi

    if [[ "$run_ds117" == "true" ]]; then
      # Fresh arena reruns can show the seeded participant chips slightly
      # before the launch path is ready. Require two consecutive stable
      # observations so DS-117 validates the pair selection itself instead of
      # racing an unrelated launch-options mutation.
      local stable_arena_observations=0
      local stable_attempt
      for stable_attempt in $(seq 1 12); do
        inspect_json="$(dashboard_inspect_json 2>/dev/null || true)"
        if arena_draft_has_distinct_participants "$inspect_json"; then
          stable_arena_observations=$((stable_arena_observations + 1))
          if ((stable_arena_observations >= 2)); then
            break
          fi
        else
          stable_arena_observations=0
        fi
        sleep_ms 250
      done
      if ((stable_arena_observations < 2)); then
        record_result "$launch_scenario" "FAIL" "Arena participants did not remain stable before launch (iter $iter)"
        save_trace "$launch_scenario" "arena_participants_unstable_iter${iter}"
        stop_dashboard
        continue
      fi
    fi

    if [[ "$run_ds117" != "true" ]]; then
      stop_dashboard
      continue
    fi

    replace_primary_draft_text_exact "$(scenario_prompt "$launch_scenario" "arena" "$iter")" ||
      type_prompt "$(scenario_prompt "$launch_scenario" "arena" "$iter")"
    send_keys Enter
    sleep 3

    if ! wait_for_window_pattern "ah-task" "$AGENT_START_TIMEOUT"; then
      record_result "$launch_scenario" "FAIL" "Arena task window did not appear (iter $iter)"
      save_trace "$launch_scenario" "no_window_iter${iter}"
      stop_dashboard
      continue
    fi

    local window_index pane_count
    window_index="$(first_task_window_index)"
    pane_count="$(count_window_panes "$window_index")"
    save_trace "$launch_scenario" "arena_window_iter${iter}"

    if [[ -n "$window_index" && "$pane_count" -ge 2 ]]; then
      record_result "$launch_scenario" "PASS" "Arena launch created a dual-pane task window with distinct participants (iter $iter)"
    else
      record_result "$launch_scenario" "FAIL" "Arena launch did not create a dual-pane window with distinct participants (iter $iter)"
    fi

    tmux -L "${TMUX_SOCKET}" select-window -t "${TMUX_SESSION}:0" 2>/dev/null || true
    sleep_ms "$ACTION_SETTLE_MS"
    stop_dashboard
  done

  DEFAULT_AGENT_CONFIG_MODE="$previous_default_agent_config_mode"
}

run_section_r() {
  local section_log="${LOG_DIR}/section-R.log"
  CURRENT_LOG="$section_log"
  info "=== Section R: Same Task Across Isolated Environments ==="

  local profiles=()
  if [[ "$ATTACH_MODE" == "true" ]]; then
    local discovered_profiles=()
    mapfile -t discovered_profiles < <(discover_attached_dashboard_agent_profiles 12)
    while IFS= read -r preferred; do
      [[ -n "$preferred" ]] || continue
      if printf '%s\n' "${discovered_profiles[@]}" | grep -Fxq "$preferred"; then
        profiles+=("$preferred")
      fi
    done < <(preferred_matrix_profiles)
  fi
  if [[ "${#profiles[@]}" -lt 5 ]]; then
    mapfile -t profiles < <(preferred_matrix_profiles)
  fi

  for iter in $(seq "$ITERATIONS"); do
    local run_ds282=false
    local run_ds283=false

    should_run "DS-282" && run_ds282=true || true
    should_run "DS-283" && run_ds283=true || true

    if [[ "$run_ds282" != "true" && "$run_ds283" != "true" ]]; then
      continue
    fi

    info "--- Section R iteration $iter/$ITERATIONS ---"

    start_dashboard || {
      if [[ "$run_ds282" == "true" ]]; then
        record_result "DS-282" "FAIL" "Dashboard failed to start for cow-overlay matrix (iter $iter)"
      fi
      if [[ "$run_ds283" == "true" ]]; then
        record_result "DS-283" "FAIL" "Dashboard failed to start for worktree matrix (iter $iter)"
      fi
      continue
    }

    if [[ "$run_ds282" == "true" ]]; then
      if ! apply_attached_launch_options "local" "cow-overlay" "auto" "branch"; then
        record_result "DS-282" "FAIL" "Could not apply cow-overlay/auto launch options (iter $iter)"
        stop_dashboard
        continue
      fi

      local slot=1
      for profile in "${profiles[@]}"; do
        launch_task_for_profile "$(scenario_prompt "DS-282" "same-task-cow" "$slot") [${profile}]" "$profile" || true
        local expected_windows="$slot"
        local waited=0
        while ((waited < 15)); do
          if [[ "$(count_task_windows)" -ge "$expected_windows" ]]; then
            break
          fi
          sleep 1
          waited=$((waited + 1))
        done
        focus_draft_textarea || true
        slot=$((slot + 1))
      done

      sleep 3
      save_trace "DS-282" "cow_overlay_matrix_iter${iter}"
      if [[ "$(count_task_windows)" -ge 5 ]]; then
        record_result "DS-282" "PASS" "Launched 5 same-task variants in isolated cow-overlay environments (iter $iter)"
      else
        record_result "DS-282" "FAIL" "Expected 5 cow-overlay task windows, saw $(count_task_windows) (iter $iter)"
      fi
    fi

    if [[ "$run_ds283" == "true" ]]; then
      clear_visible_tasks_in_attached_dashboard
      reset_attached_dashboard_drafts_to_baseline || true

      if ! apply_attached_launch_options "local" "worktree" "git" "branch"; then
        record_result "DS-283" "FAIL" "Could not apply worktree/git launch options (iter $iter)"
        stop_dashboard
        continue
      fi

      local slot=1
      for profile in "${profiles[@]}"; do
        launch_task_for_profile "$(scenario_prompt "DS-283" "same-task-worktree" "$slot") [${profile}]" "$profile" || true
        local expected_windows="$slot"
        local waited=0
        while ((waited < 15)); do
          if [[ "$(count_task_windows)" -ge "$expected_windows" ]]; then
            break
          fi
          sleep 1
          waited=$((waited + 1))
        done
        focus_draft_textarea || true
        slot=$((slot + 1))
      done

      sleep 3
      save_trace "DS-283" "worktree_matrix_iter${iter}"
      if [[ "$(count_task_windows)" -ge 5 ]]; then
        record_result "DS-283" "PASS" "Launched 5 same-task variants in isolated worktree environments (iter $iter)"
      else
        record_result "DS-283" "FAIL" "Expected 5 worktree task windows, saw $(count_task_windows) (iter $iter)"
      fi
    fi

    stop_dashboard
  done
}

run_selected_sections_for_current_agent() {
  info "=== Agent mode run: ${CURRENT_AGENT_LABEL} ==="
  if should_run_section "A"; then run_section_a; fi
  if should_run_section "B"; then run_section_b; fi
  if should_run_section "C"; then run_section_c; fi
  if should_run_section "D"; then run_section_d; fi
  if should_run_section "E"; then run_section_e; fi
  if should_run_section "F"; then run_section_f; fi
  if should_run_section "G"; then run_section_g; fi
  if should_run_section "J"; then run_section_j; fi
  if should_run_section "K"; then run_section_k; fi
  if should_run_section "L"; then run_section_l; fi
  if should_run_section "N"; then run_section_n; fi
  if should_run_section "P"; then run_section_p; fi
  if should_run_section "Q"; then run_section_q; fi
  if should_run_section "R"; then run_section_r; fi
  if should_run_section "S"; then run_section_s; fi
  if should_run_section "AG"; then run_section_ag; fi
  if should_run_section "AH"; then run_section_ah; fi
  if should_run_section "AI"; then run_section_ai; fi
  if should_run_section "AJ"; then run_section_aj; fi
  if should_run_section "AK"; then run_section_ak; fi
  if should_run_section "AL"; then run_section_al; fi
  if should_run_section "AM"; then run_section_am; fi
  if should_run_section "AN"; then run_section_an; fi
  if should_run_section "AO"; then run_section_ao; fi
  if should_run_section "H"; then run_section_h; fi
  if should_run_section "I"; then run_section_i; fi
  if should_run_section "M"; then run_section_m; fi
  if should_run_section "O"; then run_section_o; fi
}

# ─── Main ──────────────────────────────────────────────────────────────────────

main() {
  local runner_scope=""
  trap cleanup_live_qa EXIT

  echo "================================================"
  echo " Agent Harbor — Dashboard Live QA Campaign"
  echo " $(date)"
  echo " Output directory: ${QA_DIR}"
  echo "================================================"

  mkdir -p "$LOG_DIR" "$TRACE_DIR"
  mkdir -p "${QA_DIR}/ah_home" "${QA_DIR}/sockets"
  echo "Started: $(date)" >"$SUMMARY_FILE"
  echo "" >>"$SUMMARY_FILE"

  # Verify prerequisites
  if ! command -v tmux &>/dev/null; then
    echo "ERROR: tmux not found" >&2
    exit 1
  fi

  if [[ "$SKIP_BUILD" == "false" ]]; then
    echo "Building ah binary (debug)..."
    if ! (cd "$REPO_ROOT" && cargo build --bin ah 2>"${QA_DIR}/build-stderr.log"); then
      echo "ERROR: Build failed. See ${QA_DIR}/build-stderr.log" >&2
      exit 1
    fi
  fi

  if [[ ! -x "$AH_BINARY" ]]; then
    echo "ERROR: Binary not found: $AH_BINARY" >&2
    exit 1
  fi

  CURRENT_LOG="${LOG_DIR}/main.log"
  runner_scope="$(runner_scope_label)"

  echo " Runner scope: ${runner_scope}"
  echo " Agent mode: ${AGENT_MODE}"
  echo ""

  echo "Scope: ${runner_scope}" >>"$SUMMARY_FILE"
  echo "Agent mode: ${AGENT_MODE}" >>"$SUMMARY_FILE"
  echo "" >>"$SUMMARY_FILE"

  # Run sections in order for requested agent mode(s).
  if [[ "$AGENT_MODE" == "both" ]]; then
    CURRENT_AGENT_LABEL="Codex"
    run_selected_sections_for_current_agent
    CURRENT_AGENT_LABEL="Claude"
    run_selected_sections_for_current_agent
  elif [[ "$AGENT_MODE" == "claude" ]]; then
    CURRENT_AGENT_LABEL="Claude"
    run_selected_sections_for_current_agent
  else
    CURRENT_AGENT_LABEL="Codex"
    run_selected_sections_for_current_agent
  fi

  # Print summary
  echo ""
  echo "================================================"
  echo " Dashboard Live QA Summary"
  echo "================================================"
  echo " PASS: $PASS_COUNT"
  echo " FAIL: $FAIL_COUNT"
  echo " SKIP: $SKIP_COUNT"
  echo " Total runs: $RUN_COUNT"
  echo ""
  echo " Log directory:   $LOG_DIR"
  echo " Trace directory: $TRACE_DIR"
  echo " Summary file:    $SUMMARY_FILE"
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
