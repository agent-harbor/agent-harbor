#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Local OpenAI-compatible speech server (MLX) on http://127.0.0.1:8771/v1.
#   ./run.sh                              Whisper small + Kokoro, both loaded at start
#   ./run.sh --stt-model turbo-q4         another default Whisper (tiny, small, small.en, distil, turbo, turbo-q4, large-v3)
#   ./run.sh --tts-model pocket           Pocket TTS as the default voice
#   ./run.sh --host 0.0.0.0 --port 8771   listen on the LAN
#   ./run.sh --preload ''                 load models on first request only
#   ./run.sh bench [args]                 run bench.py (default URL: this server) in its own
#                                         minimal environment (httpx only, bench.py.lock)
# Requests may name any model regardless of the default (it loads on first use).
# Venv, uv cache and Hugging Face models: ~/.cache/agent-harbor/voice-poc/speech/.
# uv and Python come from ../flake.nix; the script enters that shell through
# ../dev-shell.sh (direnv) when needed.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$here/../dev-shell.sh"
voice_poc_dev_shell "$here/.." "$0" "$@"
cache="${SPEECH_CACHE:-$HOME/.cache/agent-harbor/voice-poc/speech}"
export UV_PROJECT_ENVIRONMENT="$cache/venv" UV_CACHE_DIR="$cache/uv-cache" HF_HOME="$cache/hf"
export HF_HUB_DISABLE_TELEMETRY=1 TOKENIZERS_PARALLELISM=false PYTHONUNBUFFERED=1
export PYTHONWARNINGS="ignore::DeprecationWarning,ignore::FutureWarning,ignore::UserWarning"
cd "$here"
if [[ "${1:-}" == bench ]]; then
  # The bench is an HTTP client: its only dependency is httpx, declared in
  # bench.py's inline script metadata (PEP 723) and locked in bench.py.lock.
  # uv keeps that environment in its cache, apart from the server's venv
  # (torch, spaCy, MLX: several GB). https://docs.astral.sh/uv/guides/scripts/
  shift
  exec uv run --frozen --quiet --script bench.py "$@"
fi
uv sync --frozen --quiet
exec "$UV_PROJECT_ENVIRONMENT/bin/python" server.py "$@"
