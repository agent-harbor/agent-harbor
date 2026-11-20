#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Start the voice brain on http://127.0.0.1:8787/v1: a fast live responder in
# front of one warm agent session.
#   ./run.sh                                  local responder (Qwen3-4B on MLX) + Claude Code
#   ./run.sh --responder anthropic            Claude Haiku 4.5 (needs ANTHROPIC_API_KEY)
#   ./run.sh --responder none                 the agent answers every turn itself
#   ./run.sh --agent codex --name Bonny       other agent, other Manager name
#   ./run.sh --allow-all                      let the agent edit files and run commands
#   ./run.sh --responder gpu-server-001       llama.cpp local-default on gpu-server-001 (responder.py PRESETS)
#   ./run.sh ttft gpu-server-001 [--runs N]   time to first token of a responder (ttft.py)
#   ./run.sh --ah-acp-server ...              drive the agent through Agent Harbor's foreground ACP
#                                             server, which selects the account before it starts the
#                                             adapter (agent-harbor specs/ACP.md, "Credentials")
#   ./run.sh --agent-command CMD ...          run this ACP agent command instead of --agent's (brain.py)
#
# --ah-acp-server gives brain.py `--agent-command "ah-acp-agent.sh <ah> <adapter>"`:
# brain.py starts that script as its agent, and it starts `ah agent
# access-point` on a private socket and relays the brain's ACP to it through
# `ah acp server --endpoint <socket> --daemonize disabled` (no daemon). The
# access point is the brain's descendant, so it inherits the environment the
# brain gives its agent (with --trace, Claude Code's telemetry export to the
# brain's receiver) and passes it to the adapter it spawns; it ends with the
# brain, and the bench stops the whole process group.
# AH_BIN names the `ah` to use (default: `ah` on PATH); AH_ACP_ADAPTER the
# adapter the server runs (default: claude-code-acp, the brain's own);
# AH_ACP_ACCOUNT, when set, pins the server to that stored account
# (ah-acp-agent.sh passes it as `--account`).
# The environment is ../flake.nix layered on the repository's shell (the ACP
# adapters), entered through ../dev-shell.sh (direnv).
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$here/../dev-shell.sh"
voice_poc_dev_shell "$here/.." "$0" "$@"
cd "$here"
if [[ "${1:-}" == ttft ]]; then
  # Standard library only: the shell's Python, not the brain's MLX venv.
  shift
  exec python3 ttft.py "$@"
fi
voice_poc_require_repo_shell claude-code-acp
cache="$HOME/.cache/agent-harbor/voice-poc/brain"
export UV_PROJECT_ENVIRONMENT="$cache/venv" HF_HOME="$cache/hf" HF_HUB_DISABLE_TELEMETRY=1

ah_acp_server=0
args=()
for arg in "$@"; do
  if [[ "$arg" == --ah-acp-server ]]; then
    ah_acp_server=1
  else
    args+=("$arg")
  fi
done
if [[ $ah_acp_server == 0 ]]; then
  exec uv run --quiet python brain.py "$@"
fi

# Agent Harbor's foreground ACP server, started by the brain (ah-acp-agent.sh).
# Resolved here: brain.py starts its agent in the agent's own --cwd.
ah_bin=$(command -v "${AH_BIN:-ah}") || {
  echo "run.sh: --ah-acp-server needs Agent Harbor's ah (AH_BIN, or ah on PATH)" >&2
  exit 1
}
# brain.py splits the command with shlex, which reads bash's %q quoting.
agent_command=$(printf '%q ' "$here/ah-acp-agent.sh" "$ah_bin" "${AH_ACP_ADAPTER:-claude-code-acp}")
brain=""
stop() {
  if [[ -n "$brain" ]]; then kill "$brain" 2>/dev/null || true; fi
  wait 2>/dev/null || true
}
trap stop EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
uv run --quiet python brain.py ${args[@]+"${args[@]}"} --agent-command "${agent_command% }" &
brain=$!
wait "$brain"
