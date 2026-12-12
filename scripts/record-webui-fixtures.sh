#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Record REAL session data for the WebUI Storybook stand-ins of the task page's
# central column (GUI activity feed / TUI terminal replay / RAW LLM traffic).
# See webui/app/src/stories/fixtures/recorded/README.md. The recordings are not
# committed: the Vite plugin `ah-recording` (webui/app/vite/ah-recording-plugin.ts)
# runs this script once per scenario and caches the result under
# target/webui-recordings/ (specs/WebUI-Testing-Architecture.md, WTA-AREQ13).
#
# One run per scenario. Each run is the production pipeline, minus the model:
#
#   llm-api-proxy test-server   the scenario mock LLM (plays the scenario YAML)
#        ^
#   llm-api-proxy proxy         the forwarding proxy, with
#        ^                      --record-llm-traffic-in-ahr: every request and
#        |                      response, redacted, goes to the recorder
#   codex / claude              the real agent's INTERACTIVE TUI; it executes
#        |                      the scripted tool calls for real in a scratch
#        |                      workspace
#   ah agent record             the recorder: PTY + session events + LLM
#                               traffic, written to one .ahr file
#
# The agent is driven by the repository's native-TUI runner (NativeTuiHarness,
# tests/e2e-tests/acp-client-runs-scenario; the test `webui_recording` there):
# a scratch HOME with the first-run prompts pre-accepted, each of the
# scenario's `userInputs` typed into the composer at its relativeTime, and the
# agent quit with its own command after the last turn, so the terminal
# recording is a real interactive session. The first run compiles that test
# crate (a few minutes); `ah` and `llm-api-proxy` are the installed ones.
#
# Afterwards the agent's native session file is converted with the production
# importer (`ah session import`) for the conversation events (user input,
# thoughts, tool use/result) that a bare `ah agent record` does not fuse, and
# scripts/ahr-to-webui-fixtures.py turns both into the WebUI's wire shapes.
#
# No provider credentials are involved: the agent's key is the runner's
# placeholder, which the forwarding proxy maps to `test-key-main_agent` (the
# mock routes on it), the upstream is the loopback mock, and HOME (the
# workspace, as the runner sets it), AH_HOME and XDG_* are scratch directories.
#
# Usage: scripts/record-webui-fixtures.sh [scenario-name...]
#          (default: every recordable scenario, see --list)
#        scripts/record-webui-fixtures.sh --list
#          prints each recordable scenario as `name<TAB>agent<TAB>scenario-file`
#
# The scenarios are data, not a table here: every
# tests/scenarios/webui-state/<name>.yaml whose `server.llmApiStyle` names the
# agent's API (`openai`: Codex CLI, `anthropic`: Claude Code) and whose timeline
# has a user prompt, plus the session-format parity scenarios
# (tests/e2e-tests/acp-client-runs-scenario/scenarios/session_format/
# <agent-prefix>all_events.yaml) of the agents the recorder runs.
#
# Env:   AH (default: `ah` on PATH), LLM_API_PROXY (default: next to `ah`),
#        CODEX / CLAUDE (default: on PATH), FIXTURE_SCRATCH (default: mktemp;
#        kept afterwards for inspection; the agents' screens show the
#        workspace path under it, so give a path that names no user),
#        TMPDIR (the scratch sockets'; default /tmp), SKIP_RECORD=1 (re-export an
#        existing FIXTURE_SCRATCH without recording again),
#        WEBUI_RECORDING_OUT (the output directory of the one scenario named;
#        default: target/webui-recordings/manual/<name>).
# Needs: cargo, curl, git, python3 with PyYAML (all in the nix dev shell).

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_ROOT="$ROOT/target/webui-recordings/manual"
SESSION_FORMAT="$ROOT/tests/e2e-tests/acp-client-runs-scenario/scenarios/session_format"
WEBUI_STATE="$ROOT/tests/scenarios/webui-state"

# The agent a scenario is recorded with, from its own `server.llmApiStyle`.
agent_for_api() {
  case "$1" in
  openai) echo codex ;;
  anthropic) echo claude ;;
  *) return 1 ;;
  esac
}
# The parity scenario of each agent the recorder runs: session_format/<prefix>all_events.yaml.
declare -A PARITY_PREFIX=([codex]=codex_ [claude]=claude_code_)

# The two keys the recorder reads from a scenario, as `api<TAB>prompt` per file
# named (the prompt on one line; an empty field when absent or unreadable).
# PyYAML comes with the dev shell's python3 (nix/package-sets/python-env.nix),
# on its PYTHONPATH: `-P` keeps the current directory off sys.path, not -I.
scenario_keys() { # scenario.yaml...
  python3 -P -c '
import sys, yaml
for path in sys.argv[1:]:
    api = prompt = ""
    try:
        with open(path, encoding="utf-8") as f:
            doc = yaml.safe_load(f) or {}
        server = doc.get("server") or {}
        api = str(server.get("llmApiStyle") or "")
        for step in doc.get("timeline") or []:
            inputs = step.get("userInputs") if isinstance(step, dict) else None
            if inputs:
                first = inputs[0].get("input") if isinstance(inputs[0], dict) else None
                prompt = " ".join(str(first or "").split())
                break
    except Exception:
        api = prompt = ""
    print(f"{api}\t{prompt}")
' "$@"
}

# Prints `name<TAB>agent<TAB>file` for each scenario file the recorder can play.
recordable() { # scenario.yaml...
  local file api prompt agent
  for file in "$@"; do
    IFS=$'\t' read -r api prompt || break
    agent=$(agent_for_api "$api") || continue
    [[ -n $prompt ]] || continue
    printf '%s\t%s\t%s\n' "$(basename "$file" .yaml)" "$agent" "$file"
  done < <(scenario_keys "$@")
}

list_scenarios() {
  local agent files=() file
  for file in "$WEBUI_STATE"/*.yaml; do [[ -f $file ]] && files+=("$file"); done
  for agent in "${!PARITY_PREFIX[@]}"; do
    file="$SESSION_FORMAT/${PARITY_PREFIX[$agent]}all_events.yaml"
    [[ -f $file ]] && files+=("$file")
  done
  recordable "${files[@]}" | sort
}

if ! python3 -P -c 'import yaml' 2>/dev/null; then
  echo "$0: python3 has no PyYAML (the nix dev shell's has it: run inside \`nix develop\`)" >&2
  exit 1
fi

if [[ ${1:-} == --list ]]; then
  list_scenarios | sed "s#\t$ROOT/#\t#"
  exit 0
fi

AH="${AH:-$(command -v ah)}"
LLM_API_PROXY="${LLM_API_PROXY:-$(dirname "$(readlink -f "$AH")")/llm-api-proxy}"
CODEX="${CODEX:-$(command -v codex || true)}"
CLAUDE="${CLAUDE:-$(command -v claude || true)}"
# A mise shim re-resolves under the scratch HOME and stops at a trust prompt:
# run the installed binary it points at instead.
if [[ $CLAUDE == */mise/shims/* ]]; then
  CLAUDE="$(ls -1d "${MISE_DATA_DIR:-$HOME/.local/share/mise}"/installs/claude/latest/claude 2>/dev/null || echo "$CLAUDE")"
fi
SCRATCH="${FIXTURE_SCRATCH:-$(mktemp -d -t ah-webui-fixtures.XXXXXX)}"

declare -A agent_bin=([codex]="$CODEX" [claude]="$CLAUDE")

# name -> "agent:scenario-file", from the scenarios themselves.
declare -A SCENARIOS=()
while IFS=$'\t' read -r n a f; do SCENARIOS[$n]="$a:$f"; done < <(list_scenarios)

# The variables an enclosing Agent Harbor session exports (a recorder started
# with them would report into that session instead of recording its own), and
# anything that would steer the agent away from the loopback mock.
ENCLOSING_ENV=(AH_BIN AH_SESSION_ID AH_AGENT_LAUNCHED_BY AH_RECORDER_IPC_SOCKET
  AH_CMDTRACE_SOCKET AH_CMDTRACE_LOG AH_NOTIFICATION_SOCKET AH_NOTIFICATION_SINK_SOCKET
  AH_SESSION_FORK_SOCKET AH_DAEMON_SPAWN_SOCKET AH_DAEMON_SPAWN_PID_FILE
  AH_DAEMON_SPAWN_OWNER_PID AH_RUNTIME_ROOT AH_RUNTIME_ROOT_CHANNEL AH_ACTIVATION_STORE
  AH_MONITORING AH_MONITORING_CAPABILITIES AH_REQUEST_CAPTURE_ACTIVE AH_LOG_FILE
  AH_NIX_STORE_BIN AH_NIX_GC_ROOTS_DIR AH_CONTINUOUS_SNAPSHOTS
  AH_STATIC_SYSCALL_INTERCEPTION_METHOD AH_CLAUDE_BINARY AH_RUNNER_AGENT_FILE
  AH_SANDBOX_TOOLS_DIR AH_SAFETY_EXEC_VETO_SOCKET AH_NOTIFICATION_USAGE_TIMING
  AH_NOTIFICATION_OVERLOAD_HOLD
  AH_NOTIFICATION_HOLD_REASON
  AH_NOTIFICATION_LOGIN_REJECTED
  AH_THIRD_PARTY_GRANT AH_API_BASE_URL TMUX TMUX_PANE STY ZELLIJ ZELLIJ_SESSION_NAME
  OPENAI_BASE_URL OPENAI_API_BASE CODEX_API_BASE OPENAI_API_KEY CODEX_API_KEY
  ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN ANTHROPIC_BASE_URL CLAUDE_CONFIG_DIR CODEX_HOME
  CLAUDE_CODE_OAUTH_TOKEN CLAUDECODE CLAUDE_CODE_ENTRYPOINT
  HTTPS_PROXY HTTP_PROXY ALL_PROXY https_proxy http_proxy all_proxy NO_PROXY no_proxy)
unset_args=()
for v in "${ENCLOSING_ENV[@]}"; do unset_args+=(-u "$v"); done

PIDS=()
stop_started() {
  local p
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  for p in "${PIDS[@]}"; do wait "$p" 2>/dev/null || true; done
  PIDS=()
}
trap stop_started EXIT

wait_port() { # file needle
  local i
  for i in $(seq 1 300); do
    if [[ -f $1 ]] && grep -q "$2" "$1"; then
      grep -o "$2 *[0-9]*" "$1" | head -1 | grep -o '[0-9]*$'
      return 0
    fi
    sleep 0.1
  done
  echo "timed out waiting for '$2' in $1" >&2
  return 1
}

commit_workspace() {
  git -C "$1" init -q -b main && git -C "$1" add -A &&
    git -C "$1" -c user.name=fixture -c user.email=fixture@example.invalid commit -qm init
}

# The workspaces session_file_ahr_agreement.rs gives each agent.
init_codex_workspace() {
  local d=$1
  mkdir -p "$d/src"
  cat >"$d/Cargo.toml" <<'EOF'
[package]
name = "data-pipeline"
version = "0.2.0"
edition = "2021"

[dependencies]
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
thiserror = "1.0"
regex = "1.10"
EOF
  printf 'fn main() {\n    println!("data pipeline");\n}\n' >"$d/src/main.rs"
  printf '//! Data pipeline library.\n\npub mod config;\npub mod transform;\n\npub use config::Config;\n' >"$d/src/lib.rs"
  cat >"$d/src/config.rs" <<'EOF'
#[derive(Debug, Clone)]
pub struct Config {
    pub name: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: "data-pipeline".to_string(),
        }
    }
}
EOF
  printf 'pub fn normalize_record(input: &str) -> String {\n    input.trim().to_string()\n}\n' >"$d/src/transform.rs"
  commit_workspace "$d"
}

init_claude_workspace() {
  local d=$1
  mkdir -p "$d/src"
  cat >"$d/project.toml" <<'EOF'
[project]
name = "example-project"
version = "0.1.0"

[dependencies]
serde = "1.0"
tokio = { version = "1", features = ["full"] }
EOF
  printf '[package]\nname = "example-project"\nversion = "0.1.0"\nedition = "2021"\n\n[dependencies]\n' >"$d/Cargo.toml"
  printf 'pub fn main() {\n    println!("example project");\n}\n' >"$d/src/main.rs"
  cat >"$d/src/lib.rs" <<'EOF'
pub mod config;
pub mod utils;

pub fn init() -> Result<(), Box<dyn std::error::Error>> {
    Ok(())
}

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
EOF
  printf 'pub struct Config {\n    pub name: String,\n}\n' >"$d/src/config.rs"
  commit_workspace "$d"
}

record_one() {
  local name=$1 agent=$2 scen=$3
  local dir="$SCRATCH/$name"
  rm -rf "$dir"
  mkdir -p "$dir"/{home/.config,home/.cache,home/.local/share,home/.local/state,ah-home,work}
  "init_${agent}_workspace" "$dir/work"

  local mock_log="$dir/mock.log" proxy_log="$dir/proxy.log"
  (cd "$dir/work" && exec "$LLM_API_PROXY" test-server --port 0 --scenario-file "$scen" \
    --agent-type "$agent" --scenario-define "workspace_root=$dir/work" \
    --request-log "$dir/upstream-requests.jsonl" --log-headers --log-body \
    --log-responses --minimize-logs) >"$mock_log" 2>&1 &
  PIDS+=($!)
  local mock_port
  mock_port=$(wait_port "$mock_log" "listening on port")

  local sockdir
  sockdir=$(mktemp -d "${TMPDIR:-/tmp}/ahfx-XXXX") # a unix socket path must stay short
  local sock="$sockdir/n.sock"
  "$LLM_API_PROXY" proxy --port 0 --api-key placeholder --notification-socket "$sock" \
    --record-llm-traffic-in-ahr --capture-all-llm-requests >"$proxy_log" 2>&1 &
  PIDS+=($!)
  local proxy_port
  proxy_port=$(wait_port "$proxy_log" "listening on port")

  # The agent asks for the model the mock serves (`WEBUI_REC_MODEL`); Claude
  # Code also asks for a claude-* helper model. Both map to the served one.
  local provider base mappings model
  if [[ $agent == codex ]]; then
    provider=openai base="http://127.0.0.1:$mock_port/v1" model=gpt-5.1-codex
    mappings='{"source_pattern":"gpt","provider":"openai","model":"gpt-5.1-codex"}'
  else
    provider=anthropic base="http://127.0.0.1:$mock_port" model=claude-sonnet-4-5
    mappings='{"source_pattern":"claude","provider":"anthropic","model":"claude-sonnet-4-5"},
     {"source_pattern":"test-model","provider":"anthropic","model":"claude-sonnet-4-5"}'
  fi
  # The upstream header carries the same placeholder key: the mock routes the
  # main agent's role on it (`matchApiKey: true`).
  curl -sf --noproxy '*' -X POST "http://127.0.0.1:$proxy_port/prepare-session" \
    -H 'content-type: application/json' -d @- >/dev/null <<EOF
{"api_key":"test-session",
 "providers":[{"name":"$provider","base_url":"$base",
               "headers":{"authorization":"Bearer test-key-main_agent","x-api-key":"test-key-main_agent"}}],
 "model_mappings":[$mappings],
 "default_provider":"$provider","auto_switch_enabled":false}
EOF

  # The runner's agent keeps its state under the workspace (its HOME): keep
  # that out of the workspace's own changes.
  printf '.codex/\n.claude/\n.claude.json*\n.cache/\n.config/\n.local/\n*.ahr\n' >>"$dir/work/.git/info/exclude"

  local rc=0
  (cd "$ROOT" && env "${unset_args[@]}" \
    _AH_TEST_HOME="$dir/home" AH_HOME="$dir/ah-home" \
    XDG_CONFIG_HOME="$dir/home/.config" XDG_CACHE_HOME="$dir/home/.cache" \
    XDG_DATA_HOME="$dir/home/.local/share" XDG_STATE_HOME="$dir/home/.local/state" \
    AH_BIN="$AH" LLM_API_PROXY_BIN="$LLM_API_PROXY" CODEX="$CODEX" CLAUDE="$CLAUDE" \
    AH_TUI_MINIMAL_TERMINAL=1 AH_CMDTRACE_LOG=0 STACKABLE_HOOKS_LOG=0 \
    WEBUI_REC_SCENARIO="$scen" WEBUI_REC_AGENT="$agent" WEBUI_REC_WORKDIR="$dir/work" \
    WEBUI_REC_AHR="$dir/session.ahr" WEBUI_REC_PROXY_PORT="$proxy_port" \
    WEBUI_REC_NOTIFICATION_SOCKET="$sock" WEBUI_REC_SESSION_ID="fixture-$name" \
    WEBUI_REC_MODEL="$model" \
    timeout 900 "$DRIVER" --ignored --exact record_interactive_session_for_the_webui \
    --nocapture) >"$dir/record.log" 2>&1 || rc=$?
  stop_started
  rm -rf "$sockdir"
  # A recording that failed halfway is never exported: the plugin would cache it.
  if [[ $rc != 0 ]]; then
    echo "$name: the interactive recording (webui_recording) exited $rc (see $dir/record.log)" >&2
    exit 1
  fi

  # The native session file -> AHR, through the production importer.
  local native
  if [[ $agent == codex ]]; then
    native=$(ls -1 "$dir"/work/.codex/sessions/*/*/*/rollout-*.jsonl 2>/dev/null | head -1 || true)
  else
    native=$(ls -1t "$dir"/work/.claude/projects/*/*.jsonl 2>/dev/null | tail -1 || true)
  fi
  if [[ -z $native ]]; then
    echo "$name: the agent wrote no native session file (see $dir/record.log)" >&2
    exit 1
  fi
  env "${unset_args[@]}" "$AH" session import --agent "${agent/claude/claude-code}" \
    --output "$dir/native.ahr" "$native" >"$dir/import.log" 2>&1 || {
    echo "$name: \`ah session import\` failed (see $dir/import.log)" >&2
    exit 1
  }
}

export_one() {
  local name=$1 agent=$2 scen=$3 dir="$SCRATCH/$1" out="${WEBUI_RECORDING_OUT:-$OUT_ROOT/$1}"
  local X=(env "${unset_args[@]}")
  "${X[@]}" "$AH" agent replay --print-llm-traffic --json "$dir/session.ahr" >"$dir/llm-traffic.report.json"
  "${X[@]}" "$AH" --json session traffic --ahr "$dir/session.ahr" --list >"$dir/llm-traffic.list.json"
  # The details as the real assembler parses them (the RAW LLM view's Turn and
  # Conversation tabs). An `ah` older than `--details` leaves them out.
  "${X[@]}" "$AH" --json session traffic --ahr "$dir/session.ahr" --list --all --details \
    >"$dir/llm-traffic.details.json" 2>"$dir/llm-traffic.details.log" || {
    echo "$name: this ah has no \`session traffic --details\`; the fixtures carry no parsed conversation" >&2
    echo '[]' >"$dir/llm-traffic.details.json"
  }
  "${X[@]}" "$AH" session-file inspect-ahr --json --events --limit 1000000 "$dir/session.ahr" >"$dir/session.events.json"
  if [[ -f $dir/native.ahr ]]; then
    "${X[@]}" "$AH" session-file inspect-ahr --json --events --limit 1000000 "$dir/native.ahr" >"$dir/native.events.json"
  else
    echo '[]' >"$dir/native.events.json"
  fi
  rm -rf "$out"
  mkdir -p "$out"
  python3 -I "$ROOT/scripts/ahr-to-webui-fixtures.py" \
    --session-events "$dir/session.events.json" --native-events "$dir/native.events.json" \
    --traffic "$dir/llm-traffic.report.json" --traffic-list "$dir/llm-traffic.list.json" \
    --traffic-details "$dir/llm-traffic.details.json" \
    --agent-version "$("${X[@]}" "${agent_bin[$agent]}" --version 2>/dev/null | head -1)" \
    --ah-version "$("$AH" --version 2>/dev/null | head -1)" --scenario "${scen#"$ROOT"/}" \
    --name "$name" --agent "$agent" --workdir "$dir/work" --scratch "$SCRATCH" --out "$out"
  # The terminal's keyframes over the exported frames, for the stand-in's
  # scrub of the TUI view (TDP-AREQ7): built here, never when a story renders.
  "$KEYFRAMES" "$out/pty-sse.json" "$out/keyframes.json"
  # The recording itself, which the TUI stories replay in the real viewer
  # (WTA-AREQ15, scripts/capture-tui-stories.sh) without recording again.
  cp "$dir/session.ahr" "$out/session.ahr"
}

# The keyframes builder (crates/ah-recorder/src/bin/ahr_keyframes.rs), the
# server's own (ah_recorder::keyframes).
build_keyframes_tool() {
  local log="$SCRATCH/keyframes-build.log"
  mkdir -p "$SCRATCH"
  (cd "$ROOT" && cargo build -p ah-recorder --bin ahr_keyframes --message-format=json) \
    >"$log" 2>"$log.stderr" || {
    echo "building the keyframes tool failed (see $log.stderr)" >&2
    exit 1
  }
  python3 -P -c '
import json, sys
for line in open(sys.argv[1], encoding="utf-8"):
    try:
        msg = json.loads(line)
    except ValueError:
        continue
    if msg.get("reason") == "compiler-artifact" and msg.get("executable") and msg["target"]["name"] == "ahr_keyframes":
        print(msg["executable"])
' "$log" | tail -1
}

# The interactive driver: the native-TUI runner's `webui_recording` test,
# built once (cargo does nothing when it is current) and run directly, one
# recording at a time.
build_driver() {
  local log="$SCRATCH/driver-build.log"
  mkdir -p "$SCRATCH"
  (cd "$ROOT" && cargo build -p acp-client-runs-scenario --test webui_recording \
    --message-format=json) >"$log" 2>"$log.stderr" || {
    echo "building the interactive driver failed (see $log.stderr)" >&2
    exit 1
  }
  python3 -P -c '
import json, sys
for line in open(sys.argv[1], encoding="utf-8"):
    try:
        msg = json.loads(line)
    except ValueError:
        continue
    if msg.get("reason") == "compiler-artifact" and msg.get("executable") and msg["target"]["name"] == "webui_recording":
        print(msg["executable"])
' "$log" | tail -1
}

names=("$@")
[[ ${#names[@]} -eq 0 ]] && mapfile -t names < <(printf '%s\n' "${!SCENARIOS[@]}" | sort)
if [[ -n ${WEBUI_RECORDING_OUT:-} && ${#names[@]} -ne 1 ]]; then
  echo "WEBUI_RECORDING_OUT takes exactly one scenario name" >&2
  exit 2
fi
echo "scratch: $SCRATCH"
# The operator's rules for cargo on this machine: no incremental state, and
# the shared target pruned to its cap after each build.
export CARGO_INCREMENTAL=0
prune_target() {
  local target=${CARGO_TARGET_DIR:-}
  [[ -n $target && -x $ROOT/scripts/prune-cargo-target-units.sh ]] || return 0
  "$ROOT/scripts/prune-cargo-target-units.sh" --target="$target" --cap=30G \
    >"$SCRATCH/prune.log" 2>&1 || true
}
KEYFRAMES=$(build_keyframes_tool)
[[ -x $KEYFRAMES ]] || {
  echo "the keyframes tool was not built (see $SCRATCH/keyframes-build.log.stderr)" >&2
  exit 1
}
if [[ -z ${SKIP_RECORD:-} ]]; then
  DRIVER=$(build_driver)
  [[ -x $DRIVER ]] || {
    echo "the interactive driver was not built (see $SCRATCH/driver-build.log.stderr)" >&2
    exit 1
  }
fi
prune_target
for n in "${names[@]}"; do
  [[ -n ${SCENARIOS[$n]:-} ]] || {
    echo "unknown scenario $n (not recordable: see $0 --list)" >&2
    exit 2
  }
  spec=${SCENARIOS[$n]}
  agent=${spec%%:*} scen=${spec#*:}
  [[ -n ${SKIP_RECORD:-} ]] || record_one "$n" "$agent" "$scen"
  export_one "$n" "$agent" "$scen"
  du -sh "${WEBUI_RECORDING_OUT:-$OUT_ROOT/$n}"
done
