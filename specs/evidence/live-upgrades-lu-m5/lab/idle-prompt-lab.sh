#!/bin/bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Lab for LU-M5 idle-prompt measurements: one agent in its own scratch home on
# a private tmux socket (TMUX unset), against the scenario mock. Never reaches a
# real provider: every endpoint points to 127.0.0.1 and the credentials are dummies.
set -u
LABROOT=${LAB_ROOT:-$PWD/lab-run}
LLM=${AH_LLM_API_PROXY_BIN:?set AH_LLM_API_PROXY_BIN to the llm-api-proxy binary}
cmd=$1
agent=$2
shift 2
dir=$LABROOT/$agent
sock=labidle-$agent
declare -A PORT=([codex]=18941 [grok]=18942 [opencode]=18943 [agy]=18944 [claude]=18945)
declare -A TYPE=([codex]=codex [grok]=grok [opencode]=opencode [agy]=agy [claude]=claude)
port=${PORT[$agent]}
tm() { env -u TMUX tmux -f /dev/null -L $sock "$@"; }

setup() {
  rm -rf "$dir"
  mkdir -p "$dir/home" "$dir/work"
  cat >"$dir/scenario.yaml" <<YAML
name: lab_idle_$agent
timeline:
  - llmResponse:
      - assistant:
          - [300, 'Lab reply.']
YAML
  case $agent in
  codex)
    mkdir -p "$dir/codex"
    cat >"$dir/codex/config.toml" <<TOML
model = "mock-model"
model_provider = "mock"
approval_policy = "never"
sandbox_mode = "danger-full-access"
[model_providers.mock]
name = "mock"
base_url = "http://127.0.0.1:$port/v1"
wire_api = "responses"
env_key = "MOCK_API_KEY"
[projects."$dir/work"]
trust_level = "trusted"
TOML
    ENVV="CODEX_HOME=$dir/codex MOCK_API_KEY=dummy OPENAI_API_KEY=dummy"
    RUN="codex"
    ;;
  grok)
    mkdir -p "$dir/grok"
    cat >"$dir/grok/config.toml" <<TOML
[ui]
permission_mode = "always-approve"
yolo = true
[hints]
project_picker_disabled = true
[endpoints]
models_base_url = "http://127.0.0.1:$port/v1"
[model."grok-4.7"]
model = "grok-4.7"
base_url = "http://127.0.0.1:$port/v1"
api_backend = "responses"
env_key = "XAI_API_KEY"
TOML
    ENVV="GROK_HOME=$dir/grok XAI_API_KEY=dummy"
    RUN="grok"
    ;;
  opencode)
    mkdir -p "$dir/xdg/config" "$dir/xdg/data" "$dir/xdg/state" "$dir/xdg/cache"
    cat >"$dir/work/opencode.json" <<JSON
{"\$schema":"https://opencode.ai/config.json","provider":{"mock":{"npm":"@ai-sdk/openai-compatible","name":"mock","options":{"baseURL":"http://127.0.0.1:$port/v1","apiKey":"dummy"},"models":{"mock-model":{"name":"mock-model"}}}},"model":"mock/mock-model"}
JSON
    ENVV="XDG_CONFIG_HOME=$dir/xdg/config XDG_DATA_HOME=$dir/xdg/data XDG_STATE_HOME=$dir/xdg/state XDG_CACHE_HOME=$dir/xdg/cache"
    RUN="opencode"
    ;;
  agy)
    mkdir -p "$dir/home/.gemini/antigravity-cli"
    echo '{"access_token":"placeholder","refresh_token":"placeholder"}' >"$dir/home/.gemini/antigravity-cli/antigravity-oauth-token"
    echo '{"access_token":"placeholder","refresh_token":"placeholder"}' >"$dir/home/.gemini/jetski-standalone-oauth-token"
    mkdir -p "$dir/home/.gemini/antigravity-cli/cache"
    echo '{"consumerOnboardingComplete":true,"enterpriseOnboardingComplete":false,"onboardingComplete":true}' >"$dir/home/.gemini/antigravity-cli/cache/onboarding.json"
    cat >"$dir/home/.gemini/antigravity-cli/settings.json" <<JSON
{"enableTelemetry":false,"enableTerminalSandbox":false,"toolPermission":"always-proceed","trustedWorkspaces":["$dir/work"]}
JSON
    ENVV="AGY_LLM_GATEWAY_URL=http://127.0.0.1:$port AGY_LLM_GATEWAY_API_KEY=dummy"
    RUN="agy"
    ;;
  esac
}

case $cmd in
up)
  setup
  "$LLM" test-server --port $port --scenario-file "$dir/scenario.yaml" --agent-type ${TYPE[$agent]} --agent-version lab >"$dir/mock.log" 2>&1 &
  echo $! >"$dir/mock.pid"
  for i in $(seq 1 50); do
    curl -s -o /dev/null "http://127.0.0.1:$port/health" && break
    sleep 0.2
  done
  # env $VARS must be split by bash, not zsh (amp then starts a real login).
  tm new-session -d -x 120 -y 40 -c "$dir/work" "env -i PATH=$PATH TERM=xterm-256color HOME=$dir/home LANG=C.UTF-8 $ENVV $RUN" \; set-option remain-on-exit on
  echo "up $agent port=$port mock pid=$(cat $dir/mock.pid)"
  ;;
shot)
  sleep "${2:-1}"
  tm capture-pane -p -t 0 | sed -e 's/[[:space:]]*$//'
  ;;
send) tm send-keys -t 0 "$@" ;;
down)
  tm kill-server 2>/dev/null
  # A codex app-server daemon outlives its TUI: end the ones this lab's home started, by pid.
  for pid in $(python3 $(dirname $0)/lab_pids.py "CODEX_HOME=$dir/codex"); do kill $pid 2>/dev/null; done
  [ -f "$dir/mock.pid" ] && kill "$(cat $dir/mock.pid)" 2>/dev/null
  echo down
  ;;
esac
