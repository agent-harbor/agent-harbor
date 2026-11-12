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
# The mock keys its tool and capability tables on the version.
declare -A VER=([codex]=0.165.0 [grok]=1.0.70 [opencode]=1.19.4 [agy]=1.3.5 [claude]=2.1.312)
declare -A TYPE=([codex]=codex [grok]=grok [opencode]=opencode [agy]=agy [claude]=claude)
port=${PORT[$agent]}
# LAB_ESCALATE=1 (codex): relay through escalate_proxy.py so its calls ask for approval.
CPORT=$port
[ "${LAB_ESCALATE:-0}" = 1 ] && CPORT=$((port + 100))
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
  # LAB_TOOL=1: the first answer is a shell tool call, so the agent raises its
  # own permission dialog (LAB_ASK=1 below sets each agent to ask).
  if [ "${LAB_TOOL:-0}" = 1 ]; then
    # LAB_DIALOG picks the step that makes the agent raise a dialog: cmd (a
    # shell command), edit (a file edit) or question (the agent's question tool).
    case ${LAB_DIALOG:-$([ $agent = agy ] && echo cmd-raw || echo cmd)} in
    cmd) STEP='  - agentToolUse:
      toolName: runCmd
      toolCallId: lab-call-1
      args:
        cmd: LAB_CMD_HERE
      result: ""
      status: ok' ;;
    cmd-raw) # agy 1.3.5: the mock does not map runCmd without a workspace root
      STEP="  - agentToolUse:
      toolName: run_command
      toolCallId: lab-call-1
      args:
        CommandLine: LAB_CMD_HERE
        Cwd: $dir/work
        WaitMsBeforeAsync: 10000
        toolSummary: Lab command
        toolAction: Running lab command
      result: ''
      status: ok"
      ;;
    write) STEP="  - agentToolUse:
      toolName: writeFile
      toolCallId: lab-call-1
      args:
        path: $dir/work/lab-file.txt
        content: lab
      result: ''
      status: ok" ;;
    edit) STEP='  - agentEdits:
      path: lab-created-file.txt
      linesAdded: 1
      linesRemoved: 0' ;;
    question) STEP='  - llmResponse:
      - assistant:
          - [100, "There is a choice to make."]
  - enterPlanMode:
      agents: [codex]
  - agentQuestion:
      answeredBy: human
      questions:
        - id: lab_q
          prompt: "Which lab option?"
          header: "Lab"
          kind: single_choice
          options:
            - { id: one, label: "Option one", description: "The first", recommended: true }
            - { id: two, label: "Option two", description: "The second" }
          expectedAnswer: { optionIds: [one] }' ;;
    esac
    # Codex answers the question straight away; a text answer first ends its turn.
    # LAB_QUESTION_FIRST=1 does the same for any agent, whose question then
    # is the model's first answer instead of a step after a finished turn.
    if [ $agent = codex ] || [ "${LAB_QUESTION_FIRST:-0}" = 1 ]; then
      STEP=${STEP#*$'\n          - [100, "There is a choice to make."]\n'}
    fi
    STEP=${STEP/LAB_CMD_HERE/${LAB_CMD:-touch lab-created-file}}
    cat >"$dir/scenario.yaml" <<YAML
name: lab_dialog_$agent
timeline:
$STEP
  - llmResponse:
      - assistant:
          - [300, 'Lab reply.']
YAML
  fi
  ASK=${LAB_ASK:-0}
  case $agent in
  codex)
    mkdir -p "$dir/codex"
    cat >"$dir/codex/config.toml" <<TOML
model = "mock-model"
model_provider = "mock"
approval_policy = "$([ $ASK = 1 ] && echo on-request || echo never)"
sandbox_mode = "$([ $ASK = 1 ] && echo read-only || echo danger-full-access)"
[model_providers.mock]
name = "mock"
base_url = "http://127.0.0.1:$CPORT/v1"
wire_api = "responses"
env_key = "MOCK_API_KEY"
$([ "${LAB_NOTRUST:-0}" = 1 ] || printf '[projects."%s"]\ntrust_level = "trusted"' "$dir/work")
$([ "${LAB_DIALOG:-}" = question ] && printf '[features]\ndefault_mode_request_user_input = true')
TOML
    ENVV="CODEX_HOME=$dir/codex MOCK_API_KEY=dummy OPENAI_API_KEY=dummy"
    RUN="codex"
    ;;
  grok)
    mkdir -p "$dir/grok"
    cat >"$dir/grok/config.toml" <<TOML
[ui]
$([ $ASK = 1 ] || printf 'permission_mode = "always-approve"\nyolo = true')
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
{"\$schema":"https://opencode.ai/config.json","provider":{"mock":{"npm":"@ai-sdk/openai-compatible","name":"mock","options":{"baseURL":"http://127.0.0.1:$port/v1","apiKey":"dummy"},"models":{"mock-model":{"name":"mock-model"}}}},"model":"mock/mock-model"$([ $ASK = 1 ] && echo ',"permission":{"bash":"ask","edit":"ask"}')}
JSON
    ENVV="XDG_CONFIG_HOME=$dir/xdg/config XDG_DATA_HOME=$dir/xdg/data XDG_STATE_HOME=$dir/xdg/state XDG_CACHE_HOME=$dir/xdg/cache"
    RUN="opencode"
    ;;
  claude)
    # Onboarding, the API key and the project trust are pre-answered (LAB_NOTRUST=1
    # leaves the trust dialog), so the first screen is the prompt.
    mkdir -p "$dir/claude"
    cat >"$dir/claude/.claude.json" <<JSON
{"hasCompletedOnboarding":true,"theme":"dark","customApiKeyResponses":{"approved":["dummy-key-0000000000"],"rejected":[]},"projects":{"$dir/work":{"hasTrustDialogAccepted":$([ "${LAB_NOTRUST:-0}" = 1 ] && echo false || echo true),"allowedTools":[]}}}
JSON
    ENVV="CLAUDE_CONFIG_DIR=$dir/claude ANTHROPIC_BASE_URL=http://127.0.0.1:$port ANTHROPIC_API_KEY=sk-ant-lab-dummy-key-0000000000 DISABLE_AUTOUPDATER=1 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1"
    RUN="claude$([ $ASK = 1 ] && echo " --permission-mode default")"
    ;;
  agy)
    mkdir -p "$dir/home/.gemini/antigravity-cli"
    echo '{"access_token":"placeholder","refresh_token":"placeholder"}' >"$dir/home/.gemini/antigravity-cli/antigravity-oauth-token"
    echo '{"access_token":"placeholder","refresh_token":"placeholder"}' >"$dir/home/.gemini/jetski-standalone-oauth-token"
    mkdir -p "$dir/home/.gemini/antigravity-cli/cache"
    echo '{"consumerOnboardingComplete":true,"enterpriseOnboardingComplete":false,"onboardingComplete":true}' >"$dir/home/.gemini/antigravity-cli/cache/onboarding.json"
    cat >"$dir/home/.gemini/antigravity-cli/settings.json" <<JSON
{"enableTelemetry":false,"enableTerminalSandbox":false,$([ $ASK = 1 ] || echo '"toolPermission":"always-proceed",')"trustedWorkspaces":[$([ "${LAB_NOTRUST:-0}" = 1 ] || echo "\"$dir/work\"")]}
JSON
    ENVV="AGY_LLM_GATEWAY_URL=http://127.0.0.1:$port AGY_LLM_GATEWAY_API_KEY=dummy"
    RUN="agy"
    ;;
  esac
}

case $cmd in
up)
  setup
  # LAB_EXTRA_ENV: more NAME=value words for the agent's environment (bash splits them).
  ENVV="$ENVV ${LAB_EXTRA_ENV:-}"
  "$LLM" test-server --port $port --scenario-file "$dir/scenario.yaml" --agent-type ${TYPE[$agent]} --agent-version ${LAB_MOCK_VER:-${VER[$agent]}} >"$dir/mock.log" 2>&1 &
  echo $! >"$dir/mock.pid"
  for i in $(seq 1 50); do
    curl -s -o /dev/null "http://127.0.0.1:$port/health" && break
    sleep 0.2
  done
  if [ "${LAB_ESCALATE:-0}" = 1 ]; then
    python3 "$(dirname $0)/escalate_proxy.py" $CPORT $port >"$dir/escalate.log" 2>&1 &
    echo $! >"$dir/escalate.pid"
    sleep 0.5
  fi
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
  [ -f "$dir/escalate.pid" ] && kill "$(cat $dir/escalate.pid)" 2>/dev/null
  [ -f "$dir/mock.pid" ] && kill "$(cat $dir/mock.pid)" 2>/dev/null
  echo down
  ;;
esac
