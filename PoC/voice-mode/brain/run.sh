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
exec uv run --quiet python brain.py "$@"
