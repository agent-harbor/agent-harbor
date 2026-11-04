#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Builds the synthetic comparison set: every recorder prompt spoken by several
# macOS `say` voices (written to files only, nothing is played), fed through
# record.py's fake-microphone mode so it gets the same silence trimming as a
# real session. Each voice is its own speaker.
#
#   ./make-synthetic.sh [OUT_DIR] [--name Harbor]
#   default OUT_DIR: ~/.cache/agent-harbor/voice-poc/recordings/synthetic
set -euo pipefail
# ./flake.nix (uv, Python 3.11, PortAudio), entered through ../dev-shell.sh.
source "$(dirname "${BASH_SOURCE[0]}")/../dev-shell.sh"
voice_poc_dev_shell "$(dirname "${BASH_SOURCE[0]}")" "$0" "$@"
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"
OUT="$HOME/.cache/agent-harbor/voice-poc/recordings/synthetic"
NAME=Harbor
while [[ $# -gt 0 ]]; do
  case "$1" in
  --name)
    NAME="$2"
    shift 2
    ;;
  *)
    OUT="$1"
    shift
    ;;
  esac
done
# speaker-label:voice:noise-dBFS (two noisier "rooms")
VOICES=(
  "samantha:Samantha:-60" "daniel:Daniel:-60" "karen:Karen:-50" "moira:Moira:-60"
  "rishi:Rishi:-60" "tessa:Tessa:-45" "eddy:Eddy (English (US)):-60" "flo:Flo (English (UK)):-60"
)
mkdir -p "$OUT"
for v in "${VOICES[@]}"; do
  IFS=: read -r spk voice noise <<<"$v"
  "$PY" "$HERE/record.py" --auto --name "$NAME" --speaker "$spk" --fake-voice "$voice" \
    --fake-noise-db "$noise" --out "$OUT/$spk" >"$OUT/$spk.log" 2>&1 &
done
wait
# One manifest for the whole set, paths relative to OUT.
: >"$OUT/manifest.jsonl"
for v in "${VOICES[@]}"; do
  spk="${v%%:*}"
  "$PY" -c 'import json,sys
spk=sys.argv[1]
for l in open(sys.argv[2]):
    r=json.loads(l); r["file"]=spk+"/"+r["file"]; print(json.dumps(r))' "$spk" "$OUT/$spk/manifest.jsonl" >>"$OUT/manifest.jsonl"
done
echo "$(wc -l <"$OUT/manifest.jsonl") files in $OUT"
