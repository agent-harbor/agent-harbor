#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Latency bench for the conductor (bench.py; README.md).
#   ./run.sh --list
#   ./run.sh --preset baseline --repeat 5
#   ./run.sh --preset all --repeat 3 --brain none
#   ./run.sh --summarize            rewrite summary.md from the saved runs
# Uses the conductor's environment: ../flake.nix via direnv, and the
# conductor's venv (~/.cache/agent-harbor/voice-poc/conductor/venv).
# Results: ~/.cache/agent-harbor/voice-poc/latency/results/ (--out DIR).
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if ! command -v uv >/dev/null || [[ -z "${PORTAUDIO_LIB:-}" ]]; then
  exec direnv exec "$HERE/.." "$0" "$@"
fi
CACHE="${CONDUCTOR_CACHE:-$HOME/.cache/agent-harbor/voice-poc/conductor}"
export UV_PROJECT_ENVIRONMENT="$CACHE/venv" CONDUCTOR_CACHE="$CACHE" PYTHONUNBUFFERED=1
(cd "$HERE/../conductor" && { uv sync --frozen --quiet 2>/dev/null || uv sync --quiet; })
exec "$CACHE/venv/bin/python" "$HERE/bench.py" "$@"
