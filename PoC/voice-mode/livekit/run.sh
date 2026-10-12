#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# LiveKit Agents voice prototype. Usage:
#
#   ./run.sh [--fake-brain] [browser]   local LiveKit dev server + agent + web page (default)
#   ./run.sh [--fake-brain] console     local mic/speakers in the terminal, no server
#   ./run.sh [--fake-brain] selftest    headless WAV-in/WAV-out test, no sound
#   ./run.sh fake-brain                 only the fake brain (port 8797)
#   ./run.sh setup                      create the venv and download all models
#
# The brain defaults to http://127.0.0.1:8787/v1 (../brain); override with BRAIN_URL.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# uv and livekit-server come from Nix; re-exec inside a nix shell when missing.
if ! command -v uv >/dev/null || ! command -v livekit-server >/dev/null; then
  exec nix --extra-experimental-features 'nix-command flakes' \
    shell nixpkgs#uv nixpkgs#livekit -c "$0" "$@"
fi

CACHE="${VOICE_POC_CACHE:-$HOME/.cache/agent-harbor/voice-poc/livekit}"
export UV_PROJECT_ENVIRONMENT="$CACHE/venv"
export UV_PYTHON_INSTALL_DIR="$CACHE/python"
export UV_CACHE_DIR="$CACHE/uv-cache"
export UV_PYTHON_PREFERENCE=only-managed
export HF_HOME="$CACHE/hf"
export TOKENIZERS_PARALLELISM=false
export PYTHONWARNINGS="ignore::DeprecationWarning,ignore::FutureWarning"
export PYTHONDONTWRITEBYTECODE=1
export LIVEKIT_URL="${LIVEKIT_URL:-ws://127.0.0.1:7880}"
export LIVEKIT_API_KEY="${LIVEKIT_API_KEY:-devkey}"
export LIVEKIT_API_SECRET="${LIVEKIT_API_SECRET:-secret}"
FAKE_BRAIN_PORT="${FAKE_BRAIN_PORT:-8797}"
WEB_PORT="${WEB_PORT:-8790}"

FAKE=0
MODE=browser
for arg in "$@"; do
  case "$arg" in
  --fake-brain) FAKE=1 ;;
  browser | console | selftest | fake-brain | setup) MODE="$arg" ;;
  *)
    echo "unknown argument: $arg" >&2
    exit 2
    ;;
  esac
done

cd "$HERE"
mkdir -p "$CACHE"
uv sync --frozen --python 3.12 --quiet
PY="$UV_PROJECT_ENVIRONMENT/bin/python"

if [ ! -f "$CACHE/.models-ready" ] || [ "$MODE" = setup ]; then
  echo "== downloading models (Silero VAD, turn detector, Whisper, Kokoro) =="
  "$PY" agent.py download-files >/dev/null
  "$PY" -c 'from local_speech import WhisperSTT, KokoroTTS; WhisperSTT().warm_up(); KokoroTTS().warm_up()'
  touch "$CACHE/.models-ready"
  [ "$MODE" = setup ] && exit 0
fi

PIDS=()
cleanup() { for p in "${PIDS[@]:-}"; do [ -n "$p" ] && kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT INT TERM

if [ "$MODE" = fake-brain ]; then
  exec "$PY" fake_brain.py --port "$FAKE_BRAIN_PORT"
fi

if [ "$FAKE" = 1 ]; then
  "$PY" fake_brain.py --port "$FAKE_BRAIN_PORT" &
  PIDS+=($!)
  export BRAIN_URL="http://127.0.0.1:$FAKE_BRAIN_PORT/v1"
  sleep 1
fi
export BRAIN_URL="${BRAIN_URL:-http://127.0.0.1:8787/v1}"
echo "== brain: $BRAIN_URL =="
curl -sf -m 2 "${BRAIN_URL%/}/models" >/dev/null 2>&1 ||
  echo "   (warning: nothing answers at $BRAIN_URL/models yet; start ../brain/run.sh or use --fake-brain)"

case "$MODE" in
selftest)
  "$PY" selftest.py -v
  ;;
console)
  echo "== console mode: use headphones (no echo cancellation); Ctrl-C to quit =="
  "$PY" agent.py console
  ;;
browser)
  if ! nc -z 127.0.0.1 7880 2>/dev/null; then
    livekit-server --dev --bind 127.0.0.1 >"$CACHE/livekit-server.log" 2>&1 &
    PIDS+=($!)
    for _ in $(seq 50); do
      nc -z 127.0.0.1 7880 2>/dev/null && break
      sleep 0.2
    done
    echo "== livekit-server --dev on $LIVEKIT_URL (log: $CACHE/livekit-server.log) =="
  else
    echo "== reusing the LiveKit server already on port 7880 =="
  fi
  "$PY" web.py --port "$WEB_PORT" &
  PIDS+=($!)
  echo "== open http://localhost:$WEB_PORT once the agent logs 'registered worker' =="
  "$PY" agent.py dev --no-reload --log-level INFO
  ;;
esac
