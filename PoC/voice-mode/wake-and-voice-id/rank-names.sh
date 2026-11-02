#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Rank candidate wake names on synthetic speech (see name-selection.md).
#
#   ./rank-names.sh Lyra,Vega,Onyx
#   ./rank-names.sh Kraken,Rackham --pronounce "KRAKEN=K R AA1 K AH0 N" --pronounce "RACKHAM=R AE1 K AH0 M"
#   ./rank-names.sh Lyra,Vega --negatives ~/.cache/agent-harbor/voice-poc/recordings/me
#
# For every name it renders 8 macOS voices x 3 phrases ("<Name>, ...") with
# `say -o` (files only, nothing is played), runs both keyword spotters over
# them (each name's clips are negatives for every other name, plus the
# --negatives recordings: your own speech, which must never fire), asks
# Whisper large-v3-turbo whether it hears the name, and prints a ranked
# markdown table (also written to rank-<tag>.md here).
#
# --pronounce adds a CMUdict-style pronunciation for a name missing from the
# zh-en spotter's lexicon (without it that spotter skips the name).
set -euo pipefail
# ./flake.nix (uv, Python 3.11, PortAudio), entered through ../dev-shell.sh.
source "$(dirname "${BASH_SOURCE[0]}")/../dev-shell.sh"
voice_poc_dev_shell "$(dirname "${BASH_SOURCE[0]}")" "$0" "$@"
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"
source "$HERE/prepare.sh"

NAMES="" NEGATIVES="" PRONOUNCE=()
while [[ $# -gt 0 ]]; do
  case "$1" in
  --negatives)
    NEGATIVES="$2"
    shift 2
    ;;
  --pronounce)
    PRONOUNCE+=("$2")
    shift 2
    ;;
  -h | --help)
    sed -n '5,20p' "$0"
    exit 0
    ;;
  *)
    NAMES="$1"
    shift
    ;;
  esac
done
[[ -n "$NAMES" ]] || {
  echo "usage: $0 Name1,Name2,... [--negatives DIR] [--pronounce NAME=PHONES]" >&2
  exit 2
}
if [[ -z "$NEGATIVES" ]]; then
  # Default: the most recent recording session of a real person, if any.
  NEGATIVES="$(ls -dt "$HOME"/.cache/agent-harbor/voice-poc/recordings/*/ 2>/dev/null |
    while read -r d; do grep -q '"speaker": "user"' "$d/manifest.jsonl" 2>/dev/null && echo "$d" && break; done || true)"
fi

LEXICON="$(find "$MODELS" -path '*zh-en*' -name en.phone | head -1)"
for p in "${PRONOUNCE[@]}"; do
  word="$(echo "${p%%=*}" | tr 'a-z' 'A-Z')" phones="${p#*=}"
  grep -q "^$word " "$LEXICON" || echo "$word $phones" >>"$LEXICON"
done

TAG="$(echo "$NAMES" | tr 'A-Z,' 'a-z-' | cut -c1-60)"
SET="$HOME/.cache/agent-harbor/voice-poc/recordings/rank-$TAG"
"$PY" "$HERE/rank_names.py" make "$SET" "$NAMES" ${NEGATIVES:+--negatives "$NEGATIVES"}
LOWER="$(echo "$NAMES" | tr 'A-Z' 'a-z')"
"$BIN" run --models "$MODELS" --names "$LOWER" --no-asr --no-spk \
  --thresholds 0.1,0.2,0.3 --scores 1.0,2.0 --out "$SET/kws.json" "$SET"
"$PY" "$HERE/rank_names.py" report "$SET" --out "$HERE/rank-$TAG.md"
