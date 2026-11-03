#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Latency bench for the conductor (bench.py; README.md).
#   ./run.sh --list
#   ./run.sh --preset baseline --repeat 5
#   ./run.sh --preset all --repeat 3 --brain none
#   ./run.sh --summarize            rewrite summary.md from the saved runs
#   ./run.sh pytest [-k ...]        the bench's own tests (tests/: overlap guard, results check)
#   ./run.sh first-audio --label L  first-audio sweep of the deployed talker (first_audio.py)
#   ./run.sh brain --repeat 3 ...   brain first-useful-event bench (brain_bench.py; starts its own brains)
#   ./run.sh stt-prompt --export S  STT word error rate with and without the on-screen identifiers as prompt
# Uses the conductor's environment: ../flake.nix (../dev-shell.sh), and the
# conductor's venv (~/.cache/agent-harbor/voice-poc/conductor/venv).
# Results: ~/.cache/agent-harbor/voice-poc/latency/results/ (--out DIR).
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$HERE/../dev-shell.sh"
voice_poc_dev_shell "$HERE/.." "$0" "$@"
CACHE="${CONDUCTOR_CACHE:-$HOME/.cache/agent-harbor/voice-poc/conductor}"
export UV_PROJECT_ENVIRONMENT="$CACHE/venv" CONDUCTOR_CACHE="$CACHE" PYTHONUNBUFFERED=1
(cd "$HERE/../conductor" && { uv sync --frozen --quiet 2>/dev/null || uv sync --quiet; })
if [[ "${1:-}" == pytest ]]; then
  shift
  cd "$HERE"
  exec "$CACHE/venv/bin/python" -m pytest -c "$HERE/tests/pytest.ini" "$HERE/tests" "$@"
fi
if [[ "${1:-}" == brain ]]; then
  shift
  exec "$CACHE/venv/bin/python" "$HERE/brain_bench.py" "$@"
fi
if [[ "${1:-}" == stt-prompt ]]; then
  shift
  exec "$CACHE/venv/bin/python" "$HERE/stt_prompt_bench.py" "$@"
fi
if [[ "${1:-}" == first-audio ]]; then
  shift
  exec "$CACHE/venv/bin/python" "$HERE/first_audio.py" "$@"
fi
exec "$CACHE/venv/bin/python" "$HERE/bench.py" "$@"
