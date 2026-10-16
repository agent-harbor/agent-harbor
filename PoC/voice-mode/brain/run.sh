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
# The environment comes from ../flake.nix via direnv (../.envrc).
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
if ! command -v uv >/dev/null || ! command -v claude-code-acp >/dev/null; then
  exec direnv exec "$here/.." "$0" "$@"
fi
cache="$HOME/.cache/agent-harbor/voice-poc/brain"
export UV_PROJECT_ENVIRONMENT="$cache/venv" HF_HOME="$cache/hf" HF_HUB_DISABLE_TELEMETRY=1
cd "$here"
exec uv run --quiet python brain.py "$@"
