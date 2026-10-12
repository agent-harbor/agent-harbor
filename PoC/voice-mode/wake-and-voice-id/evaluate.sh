#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Measures the wake-name and voice-ID stages over a recording set and writes
# report-<set>.md next to this script.
#
#   ./evaluate.sh <recordings dir>              e.g. ~/.cache/agent-harbor/voice-poc/recordings/20261012-1530
#   ./evaluate.sh <dir> --lead 0.6              onset-rule tolerance (default 0.5 s)
#   ./evaluate.sh <dir> --no-synthetic          don't add the synthetic voices as voice-ID impostors
#   ./evaluate.sh <dir> --quick                 3 thresholds x 1 boost instead of the full sweep
#   ./evaluate.sh --synthetic                   (re)generate the synthetic set, then evaluate it
#
# Models are downloaded on first use to ~/.cache/agent-harbor/voice-poc/wake-and-voice-id/models/;
# the Rust evaluator is built with the agent-harbor dev shell (direnv).
set -euo pipefail
if [[ -z "${VOICE_POC_IN_NIX:-}" ]]; then
  export VOICE_POC_IN_NIX=1
  exec nix --extra-experimental-features 'nix-command flakes' shell nixpkgs#uv nixpkgs#portaudio -c "$0" "$@"
fi
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"
REPO="$(cd "$HERE/../../.." && pwd)"
MODELS="$CACHE/models"
RECS="$HOME/.cache/agent-harbor/voice-poc/recordings"
SYNTH="$RECS/synthetic"

SET="" LEAD=0.5 USE_SYNTH=1 QUICK=0 MAKE_SYNTH=0
while [[ $# -gt 0 ]]; do
  case "$1" in
  --lead)
    LEAD="$2"
    shift 2
    ;;
  --no-synthetic)
    USE_SYNTH=0
    shift
    ;;
  --quick)
    QUICK=1
    shift
    ;;
  --synthetic)
    MAKE_SYNTH=1
    shift
    ;;
  -h | --help)
    sed -n '2,13p' "$0"
    exit 0
    ;;
  *)
    SET="$1"
    shift
    ;;
  esac
done
if [[ "$MAKE_SYNTH" == 1 ]]; then
  "$HERE/make-synthetic.sh" "$SYNTH"
  SET="$SYNTH"
fi
[[ -n "$SET" && -f "$SET/manifest.jsonl" ]] || {
  echo "usage: $0 <recordings dir with manifest.jsonl> | --synthetic" >&2
  exit 2
}
SET="$(cd "$SET" && pwd)"
NAME_TAG="$(basename "$SET")"

# --- models ---------------------------------------------------------------
B=https://github.com/k2-fsa/sherpa-onnx/releases/download
fetch() { # url dest
  [[ -s "$2" ]] && return 0
  echo "Downloading $(basename "$2") ..."
  mkdir -p "$(dirname "$2")"
  curl -fL --retry 5 --retry-all-errors -o "$2.part" "$1" && mv "$2.part" "$2"
}
fetch_tar() { # url dir-name
  [[ -d "$MODELS/$2" ]] && return 0
  echo "Downloading $2 ..."
  mkdir -p "$MODELS"
  curl -fL --retry 5 --retry-all-errors "$1" | tar xj -C "$MODELS"
}
fetch_tar "$B/kws-models/sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01.tar.bz2" sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01
fetch_tar "$B/kws-models/sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20.tar.bz2" sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20
fetch_tar "$B/asr-models/sherpa-onnx-whisper-tiny.en.tar.bz2" sherpa-onnx-whisper-tiny.en
fetch "$B/asr-models/silero_vad.onnx" "$MODELS/silero_vad.onnx"
# Every *.onnx in models/speaker/ is evaluated. The two English VoxCeleb CAM++
# exports (wespeaker_en_voxceleb_CAM++, 3dspeaker_speech_campplus_sv_en_voxceleb_16k)
# are left out on purpose: under sherpa-onnx 1.13.2 and 1.13.8 they do not
# separate even sherpa's own reference speakers (see README); the zh/en
# "advanced" CAM++ stands in for CAM++.
for f in wespeaker_en_voxceleb_resnet34 3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced \
  3dspeaker_speech_eres2net_sv_en_voxceleb_16k 3dspeaker_speech_eres2netv2_sv_zh-cn_16k-common nemo_en_titanet_small; do
  fetch "$B/speaker-recongition-models/$f.onnx" "$MODELS/speaker/$f.onnx"
done

# --- evaluator ------------------------------------------------------------
TARGET="$CACHE/target"
BIN="$TARGET/release/wakeid"
if [[ ! -x "$BIN" || -n "$(find "$HERE/src" "$HERE/Cargo.toml" -newer "$BIN" 2>/dev/null)" ]]; then
  echo "Building wakeid ..."
  direnv exec "$REPO" sh -c "cd '$HERE' && CARGO_TARGET_DIR='$TARGET' cargo build --release --quiet" 2>&1 | grep -vE '^(direnv|.*\[0mdirenv)' | tail -20 || true
fi
LIBDIR="$(dirname "$(find "$TARGET/release" -maxdepth 1 -name 'libsherpa-onnx-c-api.dylib' -o -maxdepth 1 -name 'libsherpa-onnx-c-api.so' | head -1)")"
export DYLD_LIBRARY_PATH="$LIBDIR" LD_LIBRARY_PATH="$LIBDIR"

# Wake names: whatever the set's positives use, plus "jarvis" for the openWakeWord comparison.
NAMES="$("$PY" -c 'import json,sys
n={json.loads(l).get("name") for l in open(sys.argv[1]) if l.strip()}
n.discard(None); n.add("jarvis"); print(",".join(sorted(n)))' "$SET/manifest.jsonl")"

ARGS=(run --models "$MODELS" --names "$NAMES" --out "$CACHE/results-$NAME_TAG.json")
[[ "$QUICK" == 1 ]] && ARGS+=(--thresholds 0.15,0.25,0.35 --scores 1.0)
if [[ "$USE_SYNTH" == 1 && "$SET" != "$SYNTH" && -f "$SYNTH/manifest.jsonl" ]]; then
  ARGS+=(--impostors "$SYNTH")
fi
"$BIN" "${ARGS[@]}" "$SET"
"$PY" "$HERE/report.py" "$CACHE/results-$NAME_TAG.json" --lead "$LEAD" --out "$HERE/report-$NAME_TAG.md"
