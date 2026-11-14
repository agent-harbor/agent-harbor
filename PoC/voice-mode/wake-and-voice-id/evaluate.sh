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
# the Rust evaluator is built with the repository's Rust toolchain, which the
# direnv chain of this directory layers in.
set -euo pipefail
# ./flake.nix (uv, Python 3.11, PortAudio), entered through ../dev-shell.sh.
source "$(dirname "${BASH_SOURCE[0]}")/../dev-shell.sh"
voice_poc_dev_shell "$(dirname "${BASH_SOURCE[0]}")" "$0" "$@"
source "$(dirname "${BASH_SOURCE[0]}")/env.sh"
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

source "$HERE/prepare.sh"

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
