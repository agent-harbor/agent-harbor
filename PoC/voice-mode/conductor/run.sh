#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The conductor (README.md): mic -> VAD/Smart Turn -> talker + STT -> brain notes.
#   ./run.sh                                  the cascade (STT auto, --llm, --tts), brain :8787
#   ./run.sh --talker ws://127.0.0.1:8770     a Realtime speech-to-speech talker (MiniCPM-o; experimental)
#   ./run.sh --talker openai                  OpenAI Realtime (OPENAI_API_KEY)
#   ./run.sh --talker gemini                  Gemini Live (the dev-credentials key file: ../keys/README.md)
#   ./run.sh --fake-talker [...]              start fake_talker.py on a free port and use it
#   ./run.sh --fake-talker --test             silent file-mode scenarios (generated WAVs)
#   ./run.sh --input-wav q.wav [--input-wav q2.wav] [--output-wav out.wav] [--barge-in-after 1.5]
#   ./run.sh --list-devices | --help
#   ./run.sh pytest [-k ...]                  unit tests
#   ./run.sh --fake-ga ...                    the fake in OpenAI's GA dialect, through --talker openai
# Venv and models live in ~/.cache/agent-harbor/voice-poc/conductor/. The
# environment is ../flake.nix, entered through ../dev-shell.sh (direnv).
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$HERE/../dev-shell.sh"
voice_poc_dev_shell "$HERE/.." "$0" "$@"
CACHE="${CONDUCTOR_CACHE:-$HOME/.cache/agent-harbor/voice-poc/conductor}"
mkdir -p "$CACHE"
export UV_PROJECT_ENVIRONMENT="$CACHE/venv" HF_HOME="$CACHE/hf" HF_HUB_DISABLE_TELEMETRY=1
export CONDUCTOR_CACHE="$CACHE" PYTHONUNBUFFERED=1
cd "$HERE"
uv sync --frozen --quiet 2>/dev/null || uv sync --quiet
PY="$UV_PROJECT_ENVIRONMENT/bin/python"

if [[ "${1:-}" == pytest ]]; then
  shift
  exec "$PY" -m pytest "$@"
fi

# FAKE_TALKER_ARGS: extra fake_talker.py flags, e.g. "--hear http://gpu-server-002.home.arpa:8771 --hear-model ..."
FAKE=0 TEST=0 ARGS=()
read -r -a FAKE_ARGS <<<"${FAKE_TALKER_ARGS:-}"
for a in "$@"; do
  case "$a" in
  --fake-talker) FAKE=1 ;;
  --fake-ga) FAKE=1 FAKE_ARGS+=(--dialect ga) ;;
  --test) TEST=1 ;;
  *) ARGS+=("$a") ;;
  esac
done

# --talker gemini: export GEMINI_API_KEY from the dev-credentials key file,
# its only source (../keys/gemini-key.sh, VMP-M8; a key already in the
# environment is replaced). It reaches conductor.py only through the
# environment; a missing or unsafe file stops the run before anything starts.
PREV=""
for a in ${ARGS[@]+"${ARGS[@]}"}; do
  if [[ "$a" == --talker=gemini || ("$PREV" == --talker && "$a" == gemini) ]]; then
    source "$HERE/../keys/gemini-key.sh"
    voice_gemini_key_export || exit 1
  fi
  PREV="$a"
done

PIDS=()
cleanup() { for p in ${PIDS[@]+"${PIDS[@]}"}; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT

if [[ "$FAKE" == 1 ]]; then
  PORT_FILE="$(mktemp "${TMPDIR:-/tmp}/fake-talker-port.XXXXXX")"
  rm -f "$PORT_FILE"
  "$PY" "$HERE/fake_talker.py" --port 0 --port-file "$PORT_FILE" ${FAKE_ARGS[@]+"${FAKE_ARGS[@]}"} \
    2>"$CACHE/fake-talker.log" &
  PIDS+=($!)
  for _ in $(seq 1800); do
    [[ -s "$PORT_FILE" ]] && break
    kill -0 "${PIDS[0]}" 2>/dev/null || {
      cat "$CACHE/fake-talker.log" >&2
      echo "fake talker failed" >&2
      exit 1
    }
    sleep 0.1
  done
  URL="ws://127.0.0.1:$(cat "$PORT_FILE")"
  rm -f "$PORT_FILE"
  if [[ " ${FAKE_ARGS[*]-} " == *" ga "* ]]; then
    ARGS=(--talker openai --openai-url "$URL" ${ARGS[@]+"${ARGS[@]}"})
  else
    ARGS=(--talker "$URL" ${ARGS[@]+"${ARGS[@]}"})
  fi
  echo "fake talker on $URL (log: $CACHE/fake-talker.log)"
fi

if [[ "$TEST" == 1 ]]; then
  # Generated speech written to files only (say -o never plays anything).
  T="$CACHE/test"
  mkdir -p "$T"
  say -v Samantha -o "$T/smalltalk.wav" --data-format=LEI16@16000 "Hi there, how are you doing today?"
  say -v Samantha -o "$T/repos.wav" --data-format=LEI16@16000 "Which repositories are in this workspace?"
  say -v Samantha -o "$T/story.wav" --data-format=LEI16@16000 "Tell me a long story about a lighthouse keeper."
  say -v Samantha -o "$T/nevermind.wav" --data-format=LEI16@16000 "Never mind, tell me a joke please."
  echo "== 1. Small talk: the talker answers, the brain has nothing to add =="
  "$PY" conductor.py --input-wav "$T/smalltalk.wav" --output-wav "$T/out-smalltalk.wav" ${ARGS[@]+"${ARGS[@]}"}
  echo
  echo "== 2. Real work: the talker says it will check, the brain's note is spoken =="
  "$PY" conductor.py --input-wav "$T/repos.wav" --output-wav "$T/out-repos.wav" ${ARGS[@]+"${ARGS[@]}"}
  echo
  echo "== 3. Barge-in: the second request starts 2 s into the talker's long reply =="
  "$PY" conductor.py --input-wav "$T/story.wav" --input-wav "$T/nevermind.wav" --barge-in-after 2 \
    --output-wav "$T/out-bargein.wav" ${ARGS[@]+"${ARGS[@]}"}
  exit 0
fi

"$PY" conductor.py ${ARGS[@]+"${ARGS[@]}"}
