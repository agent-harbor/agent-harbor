#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Native-TUI casts: each agent's OWN interactive TUI, recorded in real time as
# an asciicast v2 (specs/WebUI-Testing-Architecture.md, "Native casts").
#
# Each agent runs its scenario against the deterministic scenario proxy, with
# a placeholder key, a scratch HOME and a seeded git workspace: no provider
# credentials. Two casts per agent:
#
#   <agent>.cast       the scenario: its inputs typed at their times, each
#                      turn run to its end, then the agent quits;
#   <agent>-idle.cast  the TUI idle for a few seconds, then the first input
#                      typed a key at a time (not submitted), then quit.
#
# Twelve agents go through the native-TUI runner (the test `native_cast` in
# tests/e2e-tests/acp-client-runs-scenario: `ah agent record` keeps every PTY
# chunk with its timestamp, and scripts/ahr-to-asciicast.py writes them out
# unmoved). Crush, which has no adapter, is recorded by the direct PTY driver
# scripts/native-cast-crush.py.
#
# Usage: scripts/record-native-casts.sh [--kind session|idle|both]
#          [--out DIR] [--gzip | --storybook] [agent...]
#
#   --out DIR    where the casts go (default NATIVE_CAST_OUT, else
#                target/native-casts)
#   --gzip       write <name>.cast.gz (gzip -9n: no name or time stamp in it,
#                so an unchanged recording gives the same bytes)
#   --storybook  --gzip into webui/app/src/stories/tui/native-casts, the
#                committed casts the Storybook plays
# A cast is written only once its recording succeeded, and one larger than
# the repository's 1 MB limit on added files is refused (it stays in the
# scratch directory).
#
# Env:   NATIVE_CAST_OUT, NATIVE_CAST_SCRATCH
#        (default a mktemp dir; keep it short and free of personal paths: the
#        workspace path is what the agents show), AH, LLM_API_PROXY (default:
#        target/debug), NATIVE_CAST_DRIVER (the built `native_cast` test
#        binary; required: build it with
#        `cargo build -p acp-client-runs-scenario --test native_cast`).
# Needs: the nix dev shell (agent CLIs, git, python3).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SESSION_FORMAT="$ROOT/tests/e2e-tests/acp-client-runs-scenario/scenarios/session_format"
E2E="$ROOT/tests/scenarios/e2e"
OUT="${NATIVE_CAST_OUT:-$ROOT/target/native-casts}"
SCRATCH="${NATIVE_CAST_SCRATCH:-$(mktemp -d -t ah-native-casts.XXXXXX)}"
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
AH="${AH:-$TARGET/debug/ah}"
LLM_API_PROXY="${LLM_API_PROXY:-$TARGET/debug/llm-api-proxy}"
DRIVER="${NATIVE_CAST_DRIVER:?NATIVE_CAST_DRIVER: the built native_cast test binary}"

ALL_AGENTS=(claude codex copilot gemini goose grok amp cursor opencode qwen minimax agy crush)
declare -A SCENARIO=(
  [claude]="$SESSION_FORMAT/claude_code_all_events.yaml"
  [codex]="$SESSION_FORMAT/codex_all_events.yaml"
  [copilot]="$SESSION_FORMAT/copilot_all_events.yaml"
  [gemini]="$SESSION_FORMAT/gemini_all_events.yaml"
  [goose]="$SESSION_FORMAT/goose_all_events.yaml"
  [grok]="$SESSION_FORMAT/grok_all_events.yaml"
  [amp]="$SESSION_FORMAT/amp_all_events.yaml"
  [cursor]="$SESSION_FORMAT/cursor_cli_all_events.yaml"
  [opencode]="$SESSION_FORMAT/opencode_all_events.yaml"
  # The TUI variant: qwen_all_events scripts the non-interactive CLI's turns.
  [qwen]="$SESSION_FORMAT/qwen_tui_all_events.yaml"
  # No all_events scenario exists for these three.
  [minimax]="$E2E/file_edits.yaml"
  [agy]="$E2E/file_edits.yaml"
  [crush]="$E2E/crush_native_tui.yaml"
)

kind=both
gzip_out=
agents=()
while (($#)); do
  case $1 in
  --kind)
    kind=$2
    shift 2
    ;;
  --out)
    OUT=$2
    shift 2
    ;;
  --gzip)
    gzip_out=1
    shift
    ;;
  --storybook)
    OUT="$ROOT/webui/app/src/stories/tui/native-casts" gzip_out=1
    shift
    ;;
  -h | --help)
    sed -n '2,/^set -euo/p' "$0" | sed '$d'
    exit 0
    ;;
  *)
    agents+=("$1")
    shift
    ;;
  esac
done
((${#agents[@]})) || agents=("${ALL_AGENTS[@]}")
case $kind in session) kinds=(session) ;; idle) kinds=(idle) ;; both) kinds=(session idle) ;;
*)
  echo "--kind: session, idle or both" >&2
  exit 2
  ;;
esac

# The agreement workspaces session_file_ahr_agreement.rs gives each agent:
# Codex's and Claude Code's are record-webui-fixtures.sh's, the rest the
# text-processor crate.
# (Their heredocs hold a `}` in column 0, so the block is cut from
# commit_workspace up to the next function, record_one.)
eval "$(sed -n '/^commit_workspace()/,/^record_one()/p' "$ROOT/scripts/record-webui-fixtures.sh" | sed '$d')"
declare -F commit_workspace init_codex_workspace init_claude_workspace >/dev/null ||
  {
    echo "record-webui-fixtures.sh no longer defines the workspace seeders" >&2
    exit 1
  }
init_text_workspace() {
  local d=$1
  mkdir -p "$d/src"
  printf '[package]\nname = "text-processor"\nversion = "0.3.0"\nedition = "2021"\n\n[dependencies]\nregex = "1.10"\nunicode-segmentation = "1.10"\nthiserror = "1.0"\n\n[workspace]\n' >"$d/Cargo.toml"
  printf 'fn main() {\n    println!("text processor");\n}\n' >"$d/src/main.rs"
  printf '//! Text processor library.\n\npub mod config;\npub mod parser;\n\npub use config::Config;\n' >"$d/src/lib.rs"
  printf 'pub struct Config {\n    pub name: String,\n}\n\nimpl Default for Config {\n    fn default() -> Self {\n        Self {\n            name: default_name(),\n        }\n    }\n}\n\nfn default_name() -> String {\n    "text-processor".to_string()\n}\n' >"$d/src/config.rs"
  printf 'pub fn trim_and_lower(input: &str) -> String {\n    input.trim().to_lowercase()\n}\n\npub fn extract_first_word(input: &str) -> String {\n    input.split_whitespace().next().unwrap_or_default().to_string()\n}\n' >"$d/src/parser.rs"
}
# A scenario's own `repo.files`, and the files its `agentFileReads` expect to
# read (with the content they expect), on top of the workspace.
seed_repo_files() {
  python3 -P - "$1" "$2" <<'EOF'
import os, sys, yaml
scenario, work = sys.argv[1], sys.argv[2]
doc = yaml.safe_load(open(scenario, encoding="utf-8")) or {}
files = [(f["path"], f.get("contents", "")) for f in (doc.get("repo") or {}).get("files") or []]
for step in doc.get("timeline") or []:
    for f in ((step or {}).get("agentFileReads") or {}).get("files") or []:
        if "expectedContent" in f:
            files.append((f["path"], f["expectedContent"].rstrip("\n") + "\n"))
for rel, text in files:
    path = os.path.join(work, rel)
    if os.path.exists(path):
        continue
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as out:
        out.write(text)
EOF
}
first_prompt() {
  python3 -P - "$1" <<'EOF'
import sys, yaml
for step in (yaml.safe_load(open(sys.argv[1], encoding="utf-8")) or {}).get("timeline") or []:
    for entry in (step or {}).get("userInputs") or []:
        print(" ".join(str(entry.get("input", "")).split()))
        sys.exit(0)
EOF
}

# The variables an enclosing Agent Harbor session or a provider account
# exports: none of them may reach the agent.
ENCLOSING_ENV=(AH_BIN AH_SESSION_ID AH_AGENT_LAUNCHED_BY AH_RECORDER_IPC_SOCKET
  AH_CMDTRACE_SOCKET AH_NOTIFICATION_SOCKET AH_NOTIFICATION_SINK_SOCKET
  AH_SESSION_FORK_SOCKET AH_DAEMON_SPAWN_SOCKET AH_DAEMON_SPAWN_PID_FILE
  AH_DAEMON_SPAWN_OWNER_PID AH_RUNTIME_ROOT AH_RUNTIME_ROOT_CHANNEL AH_ACTIVATION_STORE
  AH_MONITORING AH_MONITORING_CAPABILITIES AH_REQUEST_CAPTURE_ACTIVE AH_LOG_FILE
  AH_API_BASE_URL TMUX TMUX_PANE STY ZELLIJ ZELLIJ_SESSION_NAME
  OPENAI_BASE_URL OPENAI_API_BASE CODEX_API_BASE OPENAI_API_KEY CODEX_API_KEY
  ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN ANTHROPIC_BASE_URL CLAUDE_CONFIG_DIR CODEX_HOME
  CLAUDE_CODE_OAUTH_TOKEN CLAUDECODE CLAUDE_CODE_ENTRYPOINT GEMINI_API_KEY GOOGLE_API_KEY
  GITHUB_TOKEN GH_TOKEN COPILOT_GITHUB_TOKEN CURSOR_API_KEY AMP_API_KEY XAI_API_KEY
  GROK_API_KEY DASHSCOPE_API_KEY QWEN_API_KEY MINIMAX_API_KEY OPENROUTER_API_KEY
  HTTPS_PROXY HTTP_PROXY ALL_PROXY https_proxy http_proxy all_proxy NO_PROXY no_proxy)
unset_args=()
for v in "${ENCLOSING_ENV[@]}"; do unset_args+=(-u "$v"); done

failed=()

# Codex's and Claude Code's all_events route their roles on the API key: the
# scenario mock behind a forwarding proxy that maps the runner's placeholder
# key to the main agent's (record-webui-fixtures.sh's record_one). Sets
# ROLE_PROXY_PORT and ROLE_MODEL; the two servers are in PIDS.
start_role_proxies() { # agent dir scenario
  local agent=$1 dir=$2 scen=$3 mock_port provider base mappings
  (cd "$dir/work" && exec "$LLM_API_PROXY" test-server --port 0 --scenario-file "$scen" \
    --agent-type "$agent" --scenario-define "workspace_root=$dir/work" \
    --request-log "$dir/upstream-requests.jsonl" --log-body --minimize-logs) >"$dir/mock.log" 2>&1 &
  PIDS+=($!)
  mock_port=$(wait_port "$dir/mock.log") || return 1
  "$LLM_API_PROXY" proxy --port 0 --api-key placeholder >"$dir/proxy.log" 2>&1 &
  PIDS+=($!)
  ROLE_PROXY_PORT=$(wait_port "$dir/proxy.log") || return 1
  if [[ $agent == codex ]]; then
    provider=openai base="http://127.0.0.1:$mock_port/v1" ROLE_MODEL=gpt-5.1-codex
    mappings='{"source_pattern":"gpt","provider":"openai","model":"gpt-5.1-codex"}'
  else
    provider=anthropic base="http://127.0.0.1:$mock_port" ROLE_MODEL=claude-sonnet-4-5
    mappings='{"source_pattern":"claude","provider":"anthropic","model":"claude-sonnet-4-5"},
     {"source_pattern":"test-model","provider":"anthropic","model":"claude-sonnet-4-5"}'
  fi
  curl -sf --noproxy '*' -X POST "http://127.0.0.1:$ROLE_PROXY_PORT/prepare-session" \
    -H 'content-type: application/json' -d @- >/dev/null <<EOF
{"api_key":"test-session",
 "providers":[{"name":"$provider","base_url":"$base",
               "headers":{"authorization":"Bearer test-key-main_agent","x-api-key":"test-key-main_agent"}}],
 "model_mappings":[$mappings],
 "default_provider":"$provider","auto_switch_enabled":false}
EOF
}
PIDS=()
stop_started() {
  ((${#PIDS[@]})) || return 0
  kill "${PIDS[@]}" 2>/dev/null || true
  wait "${PIDS[@]}" 2>/dev/null || true
  PIDS=()
}
trap stop_started EXIT

record_runner() { # agent kind dir scenario cast
  local agent=$1 k=$2 dir=$3 scen=$4 cast=$5
  local rc=0 extra=()
  if [[ $k == session && ($agent == codex || $agent == claude) ]]; then
    start_role_proxies "$agent" "$dir" "$scen" || {
      stop_started
      return 1
    }
    extra=(NATIVE_CAST_PROXY_PORT="$ROLE_PROXY_PORT" NATIVE_CAST_MODEL="$ROLE_MODEL")
  fi
  # __NIXOS_SET_ENVIRONMENT_DONE: the agent's login shell keeps this PATH
  # (the dev shell's) instead of resetting it to the system profile.
  # CARGO=false: the runner must not build anything here (AH_BIN and
  # LLM_API_PROXY_BIN name the binaries); a build attempt fails the run.
  # The runner starts the scenario proxy in its own directory, and the proxy
  # resolves an agent's relative paths against it (OpenCode's file tools):
  # run it in the workspace, never in this checkout.
  (cd "$dir/work" && env "${unset_args[@]}" \
    _AH_TEST_HOME="$dir/home" AH_HOME="$dir/ah-home" TMPDIR="$dir/tmp" \
    XDG_CONFIG_HOME="$dir/home/.config" XDG_CACHE_HOME="$dir/home/.cache" \
    XDG_DATA_HOME="$dir/home/.local/share" XDG_STATE_HOME="$dir/home/.local/state" \
    AH_BIN="$AH" LLM_API_PROXY_BIN="$LLM_API_PROXY" CARGO=false \
    AH_TUI_MINIMAL_TERMINAL=1 AH_CMDTRACE_LOG=0 STACKABLE_HOOKS_LOG=0 \
    TERM=xterm-256color COLORTERM=truecolor LANG=C.UTF-8 \
    __NIXOS_SET_ENVIRONMENT_DONE=1 \
    NATIVE_CAST_AGENT="$agent" NATIVE_CAST_KIND="$k" NATIVE_CAST_SCENARIO="$scen" \
    NATIVE_CAST_WORKDIR="$dir/work" NATIVE_CAST_AHR="$dir/session.ahr" "${extra[@]}" \
    timeout 900 "$DRIVER" --ignored --exact record_native_cast --nocapture) \
    >"$dir/record.log" 2>&1 || rc=$?
  stop_started
  if [[ $rc != 0 || ! -s $dir/session.ahr ]]; then
    echo "$agent $k: the recording exited $rc (see $dir/record.log)" >&2
    return 1
  fi
  "$AH" session-file inspect-ahr --json --events "$dir/session.ahr" >"$dir/inspect.json" 2>"$dir/inspect.err"
  python3 -P "$ROOT/scripts/ahr-to-asciicast.py" --title "$agent" <"$dir/inspect.json" >"$cast"
}

record_crush() { # kind dir scenario cast
  local k=$1 dir=$2 scen=$3 cast=$4
  local title="$E2E/crush_title.yaml" pids=() port tport rc=0
  "$LLM_API_PROXY" test-server --port 0 --scenario-file "$scen" --agent-type opencode \
    --request-log "$dir/requests.jsonl" --log-body >"$dir/proxy.log" 2>&1 &
  pids+=($!)
  "$LLM_API_PROXY" test-server --port 0 --scenario-file "$title" --agent-type opencode \
    >"$dir/proxy-title.log" 2>&1 &
  pids+=($!)
  port=$(wait_port "$dir/proxy.log") && tport=$(wait_port "$dir/proxy-title.log") || rc=1
  if [[ $rc == 0 ]]; then
    env "${unset_args[@]}" TMPDIR="$dir/tmp" python3 -P "$ROOT/scripts/native-cast-crush.py" \
      --workdir "$dir/work" --port "$port" --title-port "$tport" --out "$cast" --kind "$k" \
      --prompt "$(first_prompt "$scen")" >"$dir/record.log" 2>&1 || rc=$?
  fi
  kill "${pids[@]}" 2>/dev/null || true
  wait "${pids[@]}" 2>/dev/null || true
  [[ $rc == 0 ]] || echo "crush $k: the recording exited $rc (see $dir/record.log)" >&2
  return "$rc"
}
wait_port() { # log
  local i
  for i in $(seq 1 300); do
    if grep -q "listening on port" "$1" 2>/dev/null; then
      grep -o "listening on port *[0-9]*" "$1" | head -1 | grep -o '[0-9]*$'
      return 0
    fi
    sleep 0.1
  done
  echo "timed out waiting for the proxy port in $1" >&2
  return 1
}

# The recorded cast into OUT, gzipped with --gzip; refused over the limit.
MAX_BYTES=1000000
place_cast() { # cast name
  local src=$1 dest="$OUT/$2.cast" tmp
  [[ -n $gzip_out ]] && dest+=.gz
  tmp="$dest.tmp.$$"
  if [[ -n $gzip_out ]]; then gzip -9 -n -c "$src" >"$tmp"; else cp "$src" "$tmp"; fi
  if (($(stat -c %s "$tmp") > MAX_BYTES)); then
    echo "$2: $(stat -c %s "$tmp") bytes is over the ${MAX_BYTES}-byte limit; kept at $src" >&2
    rm -f "$tmp"
    return 1
  fi
  mv "$tmp" "$dest"
}

mkdir -p "$OUT"
for agent in "${agents[@]}"; do
  scen=${SCENARIO[$agent]:-}
  [[ -n $scen ]] || {
    echo "no native cast for $agent (one of: ${ALL_AGENTS[*]})" >&2
    exit 2
  }
  for k in "${kinds[@]}"; do
    dir="$SCRATCH/$agent-$k"
    name=$agent
    [[ $k == idle ]] && name=$agent-idle
    cast="$dir/$name.cast"
    rm -rf "$dir"
    mkdir -p "$dir"/{home/.config,home/.cache,home/.local/share,home/.local/state,ah-home,work,tmp}
    case $agent in
    codex) init_codex_workspace "$dir/work" ;;
    claude) init_claude_workspace "$dir/work" ;;
    *)
      init_text_workspace "$dir/work"
      seed_repo_files "$scen" "$dir/work"
      commit_workspace "$dir/work"
      ;;
    esac
    printf '.*/\n*.ahr\n' >>"$dir/work/.git/info/exclude"
    echo "native-cast: $agent $k ($(basename "$scen"))"
    if [[ $agent == crush ]]; then
      record_crush "$k" "$dir" "$scen" "$cast" || {
        failed+=("$name")
        continue
      }
    else
      record_runner "$agent" "$k" "$dir" "$scen" "$cast" || {
        failed+=("$name")
        continue
      }
    fi
    place_cast "$cast" "$name" || failed+=("$name")
  done
done

if ((${#failed[@]})); then
  echo "native-cast: FAILED: ${failed[*]}" >&2
  exit 1
fi
echo "native-cast: all recorded under $OUT"
