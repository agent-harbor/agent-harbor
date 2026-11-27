#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The staged agent-call demo (VUC-D1; README.md).
#   ./run.sh serve [call_server.py options]   the call server: page bundle, WebSocket, the GPU endpoints
#   ./run.sh pytest [tests/test_x.py]         the brief's tests (the brief's venv: the talker's tokenizer)
#   ./run.sh brief [urgent|call_request] [brief|summary]   print the brief or the talker summary
#   ./run.sh session-brief [brief_from_session.py options] a brief from a waiting fleet session
# Uses the prototypes' shell (../flake.nix, ../dev-shell.sh). `serve` runs the
# conductor's existing venv (~/.cache/agent-harbor/voice-poc/conductor/venv) as
# it is: it never syncs or builds it, so on m1-mini nothing is built (VUC-D1,
# answers of 2026-11-25). The tests use the brief writer's venv.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$HERE/../dev-shell.sh"
voice_poc_dev_shell "$HERE/.." "$0" "$@"
export PYTHONUNBUFFERED=1
POC="$HOME/.cache/agent-harbor/voice-poc"

if [[ "${1:-}" == serve ]]; then
  shift
  PY="$POC/conductor/venv/bin/python"
  [[ -x "$PY" ]] || {
    echo "no conductor venv at $PY: it is not built by this script (VUC-D1 Q1)" >&2
    exit 1
  }
  cd "$HERE/../conductor"
  exec "$PY" call_server.py \
    --talker ws://gpu-server-002.home.arpa:8770 \
    --stt http://gpu-server-002.home.arpa:8771 --stt-model deepdml/faster-whisper-large-v3-turbo-ct2 \
    --llm http://gpu-server-001.home.arpa:8080/v1 \
    --tts http://gpu-server-002.home.arpa:8772/v1 \
    --tts-bg http://gpu-server-002.home.arpa:8773/v1 \
    --static "$HOME/call-demo.noindex/webui-labs" \
    "$@"
fi

export UV_PROJECT_ENVIRONMENT="${BRIEF_CACHE:-$POC/brief}/venv"
(cd "$HERE/../brief" && { uv sync --frozen --quiet 2>/dev/null || uv sync --quiet; })
PY="$UV_PROJECT_ENVIRONMENT/bin/python"
cd "$HERE"
case "${1:-}" in
pytest)
  shift
  exec "$PY" -m pytest -p no:cacheprovider -q "${@:-tests}"
  ;;
brief)
  shift
  exec "$PY" demo_brief.py "$@"
  ;;
session-brief)
  shift
  exec "$PY" brief_from_session.py "$@"
  ;;
*)
  sed -n '5,9p' "$0"
  exit 2
  ;;
esac
