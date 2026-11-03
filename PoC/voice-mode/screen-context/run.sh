#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Screen-context benchmark (README.md). Arguments go to bench.py:
#   ./run.sh                       every stage, 5 repetitions
#   ./run.sh --reps 9 --only ocr   one stage
#   ./run.sh --show-live           also print the live screen summary (stdout only)
#   ./run.sh --only chrome         capture + OCR of a Chrome window it opens itself
#   ./run.sh source                the conductor's screen source (source.py, JSON lines)
# Venv, uv cache, tokenizer and rendered screenshots: ~/.cache/agent-harbor/voice-poc/screen-context/.
# uv and Python come from ./flake.nix; the script enters that shell through
# ../dev-shell.sh (direnv) when needed.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$here/../dev-shell.sh"
voice_poc_dev_shell "$here" "$0" "$@"
cache="${SCREEN_CONTEXT_CACHE:-$HOME/.cache/agent-harbor/voice-poc/screen-context}"
export SCREEN_CONTEXT_CACHE="$cache" UV_PROJECT_ENVIRONMENT="$cache/venv" UV_CACHE_DIR="$cache/uv-cache"
export TIKTOKEN_CACHE_DIR="$cache/tiktoken" PYTHONUNBUFFERED=1
cd "$here"
uv sync --frozen --quiet
if [[ "${1:-}" == source ]]; then
  # The conductor's warm screen source (source.py; ../conductor/screen.py HelperSources).
  shift
  exec "$UV_PROJECT_ENVIRONMENT/bin/python" source.py "$@"
fi
exec "$UV_PROJECT_ENVIRONMENT/bin/python" bench.py "$@"
