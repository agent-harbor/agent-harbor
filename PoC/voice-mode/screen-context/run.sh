#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Screen-context benchmark (README.md). Arguments go to bench.py:
#   ./run.sh                       every stage, 5 repetitions
#   ./run.sh --reps 9 --only ocr   one stage
#   ./run.sh --show-live           also print the live screen summary (stdout only)
# Venv, uv cache, tokenizer and rendered screenshots: ~/.cache/agent-harbor/voice-poc/screen-context/.
# uv and Python come from ./flake.nix; the script enters that shell when needed.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
if ! command -v uv >/dev/null || [[ -z "${UV_PYTHON:-}" ]]; then
  exec nix --extra-experimental-features 'nix-command flakes' develop "$here" -c "$0" "$@"
fi
cache="${SCREEN_CONTEXT_CACHE:-$HOME/.cache/agent-harbor/voice-poc/screen-context}"
export SCREEN_CONTEXT_CACHE="$cache" UV_PROJECT_ENVIRONMENT="$cache/venv" UV_CACHE_DIR="$cache/uv-cache"
export TIKTOKEN_CACHE_DIR="$cache/tiktoken" PYTHONUNBUFFERED=1
cd "$here"
uv sync --frozen --quiet
exec "$UV_PROJECT_ENVIRONMENT/bin/python" bench.py "$@"
