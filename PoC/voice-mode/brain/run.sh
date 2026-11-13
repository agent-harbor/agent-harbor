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
# --ah-acp-server starts `ah agent access-point` on a private socket as this
# script's child (no daemon: it ends with the brain, and the bench stops the
# whole process group), and gives brain.py
# `--agent-command "ah acp server --endpoint <socket> --daemonize disabled"`.
# AH_BIN names the `ah` to use (default: `ah` on PATH); AH_ACP_ADAPTER the
# adapter the server runs (default: claude-code-acp, the brain's own).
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

# Agent Harbor's foreground ACP server, owned by this script.
ah_bin="${AH_BIN:-ah}"
command -v "$ah_bin" >/dev/null || {
  echo "run.sh: --ah-acp-server needs Agent Harbor's ah (AH_BIN, or ah on PATH)" >&2
  exit 1
}
sock_dir=$(mktemp -d "${TMPDIR:-/tmp}/brain-ah-acp.XXXXXX")
sock="$sock_dir/acp.sock"
"$ah_bin" agent access-point --acp-uds "$sock" --acp-standard-agents false \
  --fs-snapshots disable --acp-agent-cmd "${AH_ACP_ADAPTER:-claude-code-acp}" &
server=$!
brain=""
stop() {
  if [[ -n "$brain" ]]; then kill "$brain" 2>/dev/null || true; fi
  kill "$server" 2>/dev/null || true
  wait 2>/dev/null || true
  rm -rf "$sock_dir"
}
trap stop EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
for _ in $(seq 1 600); do
  [[ -S "$sock" ]] && break
  kill -0 "$server" 2>/dev/null || {
    echo "run.sh: the Agent Harbor ACP server exited before listening" >&2
    exit 1
  }
  sleep 0.1
done
[[ -S "$sock" ]] || {
  echo "run.sh: no Agent Harbor ACP server socket at $sock after 60s" >&2
  exit 1
}
uv run --quiet python brain.py ${args[@]+"${args[@]}"} \
  --agent-command "$ah_bin acp server --endpoint $sock --daemonize disabled" &
brain=$!
wait "$brain"
