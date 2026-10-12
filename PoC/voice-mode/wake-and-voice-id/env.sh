# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Sourced by record.sh and evaluate.sh: a uv-managed Python 3.11 venv under
# ~/.cache/agent-harbor/voice-poc/wake-and-voice-id/ (no system pip/python).
# Expects to run inside `nix shell nixpkgs#uv nixpkgs#portaudio` (the
# callers re-exec themselves into it).
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CACHE="${VOICE_POC_CACHE:-$HOME/.cache/agent-harbor/voice-poc/wake-and-voice-id}"
mkdir -p "$CACHE"
export UV_PROJECT_ENVIRONMENT="$CACHE/venv"
export UV_CACHE_DIR="$CACHE/uv-cache"
export UV_PYTHON_INSTALL_DIR="$CACHE/python"
export UV_PYTHON=3.11
export UV_PYTHON_PREFERENCE=only-managed
export PYTHONUNBUFFERED=1
export VOICE_POC_CACHE="$CACHE"
(cd "$HERE" && uv sync --quiet ${UV_FROZEN:+--frozen})
PY="$UV_PROJECT_ENVIRONMENT/bin/python"
