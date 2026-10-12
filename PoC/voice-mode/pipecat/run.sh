#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Pipecat voice-mode prototype launcher. See README.md.
#
#   ./run.sh                      talk to the brain at $BRAIN_URL (default http://127.0.0.1:8787/v1)
#   ./run.sh --fake-brain         start fake_brain.py on a free port (canned replies) and use it
#   ./run.sh --fake-brain --test  silent end-to-end check with generated WAVs (no sound)
#   ./run.sh [--fake-brain] --file in.wav [--file in2.wav] [--out reply.wav] [--barge-in-after 1.5]
#   ./run.sh --list-devices
#   ./run.sh setup                create the venv and download every default model
#   Any other flag goes to bot.py (./run.sh --help-bot lists them).
#
# Everything heavy lives under ~/.cache/agent-harbor/voice-poc/pipecat/:
#   venv/  uv-managed Python 3.12 venv     python/  uv-managed interpreters
#   hf/    Hugging Face cache (MLX Whisper) models/kokoro/  Kokoro ONNX model + voices
#   portaudio  GC root for the Nix PortAudio that PyAudio is linked against
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CACHE="${VOICE_POC_CACHE:-$HOME/.cache/agent-harbor/voice-poc/pipecat}"
mkdir -p "$CACHE"

NIX=(nix --extra-experimental-features 'nix-command flakes')

# Re-exec inside a Nix shell that provides uv (no system uv/pip is assumed).
if [[ -z "${VOICE_POC_IN_NIX:-}" ]]; then
  export VOICE_POC_IN_NIX=1
  exec "${NIX[@]}" shell nixpkgs#uv -c "$0" "$@"
fi

export UV_PROJECT_ENVIRONMENT="$CACHE/venv"
export UV_CACHE_DIR="$CACHE/uv-cache"
export UV_PYTHON_INSTALL_DIR="$CACHE/python"
export UV_PYTHON=3.12
export HF_HOME="$CACHE/hf"
export VOICE_POC_CACHE="$CACHE"
export PYTHONUNBUFFERED=1

# PortAudio from Nix. PyAudio has no macOS arm64 wheel, so it is compiled
# against this PortAudio, and the resulting extension records the absolute
# /nix/store path of libportaudio.2.dylib. The --out-link makes that path a GC
# root so `nix-collect-garbage` cannot pull it out from under the venv.
PORTAUDIO="$("${NIX[@]}" build nixpkgs#portaudio --out-link "$CACHE/portaudio" --print-out-paths)"
export CFLAGS="-I$PORTAUDIO/include ${CFLAGS:-}"
export LDFLAGS="-L$PORTAUDIO/lib ${LDFLAGS:-}"
export DYLD_FALLBACK_LIBRARY_PATH="$PORTAUDIO/lib${DYLD_FALLBACK_LIBRARY_PATH:+:$DYLD_FALLBACK_LIBRARY_PATH}"

cd "$HERE"
uv sync --frozen --quiet
PY="$UV_PROJECT_ENVIRONMENT/bin/python"
if ! "$PY" -c 'import pyaudio' 2>/dev/null; then
  # PortAudio changed (nixpkgs update): rebuild PyAudio against the current one.
  uv sync --frozen --quiet --reinstall-package pyaudio
fi

# Kokoro model files (~340 MB) go to the cache, not pipecat's default ~/.cache/pipecat.
KOKORO="$CACHE/models/kokoro"
mkdir -p "$KOKORO"
for f in kokoro-v1.0.onnx voices-v1.0.bin; do
  if [[ ! -s "$KOKORO/$f" ]]; then
    echo "Downloading $f ..."
    curl -fsSL -o "$KOKORO/$f.part" \
      "https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0/$f"
    mv "$KOKORO/$f.part" "$KOKORO/$f"
  fi
done

if [[ "${1:-}" == setup ]]; then
  # Silero VAD and Smart Turn ship inside the pipecat package; Kokoro was
  # fetched above. The default MLX Whisper and Pocket TTS weights come from
  # Hugging Face; load them once so the first conversation starts warm.
  "$PY" - <<'PY'
from huggingface_hub import snapshot_download
from pipecat.services.pocket_tts.tts import PocketTTSService

import bot

print("Whisper:", snapshot_download(bot.STT_MODELS["small"]))
PocketTTSService(settings=PocketTTSService.Settings(voice="alba"))
print("Pocket TTS: ready")
PY
  echo "Models are in $CACHE (other Whisper sizes download on first use)."
  exit 0
fi

FAKE_BRAIN=0
TEST=0
ARGS=()
for a in "$@"; do
  case "$a" in
  --fake-brain) FAKE_BRAIN=1 ;;
  --test) TEST=1 ;;
  --help-bot) ARGS+=(--help) ;;
  *) ARGS+=("$a") ;;
  esac
done

BRAIN_PID=""
cleanup() { [[ -n "$BRAIN_PID" ]] && kill "$BRAIN_PID" 2>/dev/null || true; }
trap cleanup EXIT

if [[ "$FAKE_BRAIN" == 1 ]]; then
  # A free port of its own (other prototypes and the real brain use fixed
  # ones), reported back through a file once it is listening.
  PORT_FILE="$(mktemp "${TMPDIR:-/tmp}/fake-brain-port.XXXXXX")"
  rm -f "$PORT_FILE"
  "$PY" "$HERE/fake_brain.py" --port "${FAKE_BRAIN_PORT:-0}" --port-file "$PORT_FILE" &
  BRAIN_PID=$!
  for _ in $(seq 100); do
    [[ -s "$PORT_FILE" ]] && break
    kill -0 "$BRAIN_PID" 2>/dev/null || {
      echo "fake brain failed to start" >&2
      exit 1
    }
    sleep 0.1
  done
  export BRAIN_URL="http://127.0.0.1:$(cat "$PORT_FILE")/v1"
  rm -f "$PORT_FILE"
else
  BRAIN_URL="${BRAIN_URL:-http://127.0.0.1:8787/v1}"
  # Any HTTP answer will do; this only catches "connection refused".
  if ! curl -s -m 2 -o /dev/null "$BRAIN_URL/models"; then
    echo "warning: nothing answers at $BRAIN_URL (start ../brain/run.sh, or use --fake-brain)" >&2
  fi
fi

if [[ "$TEST" == 1 ]]; then
  # Generated speech, written to files only (say -o never plays anything).
  # Samantha: Smart Turn reads her sentence endings like a person's; with some
  # other macOS voices (e.g. Karen) it judges every ending "incomplete" and
  # turns only end on its 3 s silence fallback.
  T="$CACHE/test"
  mkdir -p "$T"
  # Harmless questions, so this can also run against the real brain.
  # q1: a short comma pause ("In one sentence, ...") that must not split the turn.
  say -v Samantha -o "$T/q1.wav" --data-format=LEI16@16000 \
    "In one sentence, what is a good name for a small orange cat?"
  # q2: a 1 s hesitation mid-sentence: Smart Turn should wait, not answer "What was the name of the".
  say -v Samantha -o "$T/q2.wav" --data-format=LEI16@16000 \
    "What was the name of the [[slnc 1000]] capital city of Australia?"
  # q3/q4: a long answer, interrupted 1.5 s in.
  say -v Samantha -o "$T/q3.wav" --data-format=LEI16@16000 \
    "Tell me a short story about a lighthouse keeper."
  say -v Samantha -o "$T/q4.wav" --data-format=LEI16@16000 \
    "Never mind, tell me a joke please."
  echo "== Two turns: a comma pause, then a 1 s hesitation mid-sentence =="
  "$PY" "$HERE/bot.py" --file "$T/q1.wav" --file "$T/q2.wav" --out "$T/reply-turns.wav" ${ARGS[@]+"${ARGS[@]}"}
  echo
  echo "== Barge-in: the second utterance starts 1.5 s into the bot's reply =="
  "$PY" "$HERE/bot.py" --file "$T/q3.wav" --file "$T/q4.wav" --barge-in-after 1.5 \
    --out "$T/reply-bargein.wav" ${ARGS[@]+"${ARGS[@]}"}
  exit 0
fi

"$PY" "$HERE/bot.py" ${ARGS[@]+"${ARGS[@]}"}
