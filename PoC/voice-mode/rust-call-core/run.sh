#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Build voice-call, fetch its models into ~/.cache/agent-harbor/voice-poc/rust-call-core,
# and run it with the sherpa-onnx / onnxruntime dylibs on the loader path.
#
#   ./run.sh                          # call starts immediately (brain on :8787)
#   ./run.sh --headphones             # barge-in on any speech, no echo gate
#   ./run.sh --wake Harbor            # "Harbor, ..." opens a call
#   ./run.sh --input-wav in.wav --output-wav out.wav   # file test mode
#   ./run.sh fake-brain --port 8788   # canned brain for repeatable tests
#   ./run.sh --brain-url http://127.0.0.1:8788/v1 ...
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# ./flake.nix layered on the voice-mode shell and the repository's shell (the
# pinned Rust toolchain), entered through ../dev-shell.sh (direnv).
source "$HERE/../dev-shell.sh"
voice_poc_dev_shell "$HERE" "$0" "$@"
HOME_DIR="${VOICE_CALL_HOME:-$HOME/.cache/agent-harbor/voice-poc/rust-call-core}"
MODELS="$HOME_DIR/models"
WHISPER="$HOME_DIR/whisper"
export CARGO_TARGET_DIR="$HOME_DIR/target"
BIN="$CARGO_TARGET_DIR/release/voice-call"
mkdir -p "$MODELS" "$WHISPER"

fetch() { # url dest
  [ -e "$2" ] && return 0
  echo "downloading $(basename "$2") ..." >&2
  curl -fL --progress-bar -o "$2.part" "$1" && mv "$2.part" "$2"
}
fetch_tar() { # url dir-inside-archive
  [ -d "$MODELS/$2" ] && return 0
  fetch "$1" "$MODELS/$2.tar.bz2"
  tar -C "$MODELS" -xjf "$MODELS/$2.tar.bz2" && rm "$MODELS/$2.tar.bz2"
}

SHERPA=https://github.com/k2-fsa/sherpa-onnx/releases/download
fetch "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin" "$WHISPER/ggml-base.bin"
fetch "$SHERPA/asr-models/silero_vad.onnx" "$MODELS/silero_vad.onnx"
fetch_tar "$SHERPA/kws-models/sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01.tar.bz2" \
  sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01
if [[ " $* " == *" --kokoro int8 "* ]]; then
  fetch_tar "$SHERPA/tts-models/kokoro-int8-multi-lang-v1_0.tar.bz2" kokoro-int8-multi-lang-v1_0
else
  fetch_tar "$SHERPA/tts-models/kokoro-multi-lang-v1_0.tar.bz2" kokoro-multi-lang-v1_0
fi
if [[ " $* " == *" --whisper-model small "* ]]; then
  fetch "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.bin" "$WHISPER/ggml-small.bin"
fi

# sherpa-onnx's build script downloads its prebuilt dylibs into the target
# dir on first build.
if [ -z "${VOICE_CALL_NO_BUILD:-}" ]; then
  voice_poc_require_repo_shell cargo
  (cd "$HERE" && cargo build --release -q)
fi

export DYLD_LIBRARY_PATH="$CARGO_TARGET_DIR/release${DYLD_LIBRARY_PATH:+:$DYLD_LIBRARY_PATH}"
export VOICE_CALL_HOME="$HOME_DIR"
exec "$BIN" "$@"
