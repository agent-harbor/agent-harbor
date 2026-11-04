# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Sourced by evaluate.sh and rank-names.sh after env.sh: downloads the models
# (once) and builds the Rust evaluator. Sets MODELS, BIN and the dynamic
# library path for sherpa-onnx.
MODELS="$CACHE/models"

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
  # cargo comes from the repository's shell, which this directory's direnv
  # chain layers in (../dev-shell.sh). A failed build stops the script.
  voice_poc_require_repo_shell cargo
  (cd "$HERE" && CARGO_TARGET_DIR="$TARGET" cargo build --release --quiet)
fi
LIBDIR="$(dirname "$(find "$TARGET/release" -maxdepth 1 -name 'libsherpa-onnx-c-api.dylib' -o -maxdepth 1 -name 'libsherpa-onnx-c-api.so' | head -1)")"
export DYLD_LIBRARY_PATH="$LIBDIR" LD_LIBRARY_PATH="$LIBDIR"
