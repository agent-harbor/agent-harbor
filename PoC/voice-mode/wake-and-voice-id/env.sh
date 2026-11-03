# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Sourced by the entry scripts: a Python 3.11 venv under
# ~/.cache/agent-harbor/voice-poc/wake-and-voice-id/, built by uv on the
# Python of ./flake.nix (no system pip/python). Expects to run inside that
# shell (the callers enter it through ../dev-shell.sh).
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CACHE="${VOICE_POC_CACHE:-$HOME/.cache/agent-harbor/voice-poc/wake-and-voice-id}"
mkdir -p "$CACHE"
export UV_PROJECT_ENVIRONMENT="$CACHE/venv"
export UV_CACHE_DIR="$CACHE/uv-cache"
export PYTHONUNBUFFERED=1
export VOICE_POC_CACHE="$CACHE"
(cd "$HERE" && uv sync --quiet ${UV_FROZEN:+--frozen})
PY="$UV_PROJECT_ENVIRONMENT/bin/python"
