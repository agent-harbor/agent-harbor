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
#   ./run.sh bench [args]                 run bench.py (default URL: this server)
# Requests may name any model regardless of the default (it loads on first use).
# Venv, uv cache and Hugging Face models: ~/.cache/agent-harbor/voice-poc/speech/.
# uv and Python come from ../flake.nix; the script enters that shell when needed.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
if ! command -v uv >/dev/null || [[ -z "${UV_PYTHON:-}" ]]; then
  # `nix develop` on the voice-mode flake alone: much faster to evaluate than
  # direnv's chain through the repository's own shell, and all this needs.
  exec nix --extra-experimental-features 'nix-command flakes' develop "$here/.." -c "$0" "$@"
fi
cache="${SPEECH_CACHE:-$HOME/.cache/agent-harbor/voice-poc/speech}"
export UV_PROJECT_ENVIRONMENT="$cache/venv" UV_CACHE_DIR="$cache/uv-cache" HF_HOME="$cache/hf"
export HF_HUB_DISABLE_TELEMETRY=1 TOKENIZERS_PARALLELISM=false PYTHONUNBUFFERED=1
export PYTHONWARNINGS="ignore::DeprecationWarning,ignore::FutureWarning,ignore::UserWarning"
cd "$here"
uv sync --frozen --quiet
if [[ "${1:-}" == bench ]]; then
  shift
  exec "$UV_PROJECT_ENVIRONMENT/bin/python" bench.py "$@"
fi
exec "$UV_PROJECT_ENVIRONMENT/bin/python" server.py "$@"
