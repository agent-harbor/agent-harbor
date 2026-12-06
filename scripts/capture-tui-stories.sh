#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Capture the TUI's own Agent Activity view for Storybook
# (specs/WebUI-Testing-Architecture.md, WTA-AREQ15): the real `ah` replays a
# recording (`ah agent replay --viewer --ui activity --frozen --theme <name>`)
# in a PTY of the key script's size, each step of the key script sends its
# keys, and the screen after each step is kept as ANSI and as plain text.
# The Vite plugin `ah-tui-capture` (webui/app/vite/ah-tui-capture-plugin.ts)
# runs this on a cache miss; a step whose `expect` does not match fails the
# capture naming the step and printing the screen.
#
# The driver is the test `tui_capture` of tests/e2e-tests/acp-client-runs-scenario,
# built once (cargo does nothing when it is current) and run directly. The
# capture never builds `ah` itself: it is the installed one or the one `AH` names.
#
# Usage: scripts/capture-tui-stories.sh --ahr <session.ahr> --theme <name|file>
#          --script <script.json> --out <capture.json> [--card-style bands|outlined]
#        scripts/capture-tui-stories.sh --ahr <session.ahr> --parity <report.json>
#          the information-parity proof (AAT-AREQ4): fails when the native
#          client shows a fact our Activity view does not and the PRD does
#          not list; the report says, fact by fact, which screen shows it
# Env:   AH (default: `ah` on PATH), TUI_CAPTURE_SCRATCH (default: mktemp;
#        holds the build and run logs), TUI_CAPTURE_DRIVER (an already built
#        `tui_capture` test binary: no cargo step).
# Needs: cargo (the nix dev shell's).

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

usage() {
  echo "usage: $0 --ahr <session.ahr> --theme <name|file> --script <script.json> --out <capture.json> [--card-style bands|outlined]" >&2
  echo "       $0 --ahr <session.ahr> --parity <report.json>" >&2
  exit 2
}

AHR="" THEME="" SCRIPT="" OUT="" CARD_STYLE=bands PARITY=""
while [[ $# -gt 0 ]]; do
  case "$1" in
  --ahr) AHR=${2:-} && shift 2 ;;
  --theme) THEME=${2:-} && shift 2 ;;
  --script) SCRIPT=${2:-} && shift 2 ;;
  --out) OUT=${2:-} && shift 2 ;;
  --card-style) CARD_STYLE=${2:-} && shift 2 ;;
  --parity) PARITY=${2:-} && shift 2 ;;
  -h | --help) usage ;;
  *)
    echo "$0: unknown argument $1" >&2
    usage
    ;;
  esac
done
if [[ -n $PARITY ]]; then
  [[ -n $AHR ]] || usage
else
  [[ -n $AHR && -n $THEME && -n $SCRIPT && -n $OUT ]] || usage
  [[ $CARD_STYLE == bands || $CARD_STYLE == outlined ]] || usage
fi
[[ -f $AHR ]] || {
  echo "$0: no recording at $AHR" >&2
  exit 1
}
[[ -n $PARITY || -f $SCRIPT ]] || {
  echo "$0: no key script at $SCRIPT" >&2
  exit 1
}

AH="${AH:-$(command -v ah || true)}"
[[ -n $AH && -x $AH ]] || {
  echo "$0: no ah binary (set AH or put ah on PATH)" >&2
  exit 1
}
abs() { (cd "$(dirname "$1")" && echo "$(pwd -P)/$(basename "$1")"); }
AHR=$(abs "$AHR")
[[ $THEME == */* && -f $THEME ]] && THEME=$(abs "$THEME")

SCRATCH="${TUI_CAPTURE_SCRATCH:-$(mktemp -d -t ah-tui-capture.XXXXXX)}"
mkdir -p "$SCRATCH"
export CARGO_INCREMENTAL=0

# The driver: the test binary, built once.
build_driver() {
  local log="$SCRATCH/driver-build.log"
  (cd "$ROOT" && cargo build -p acp-client-runs-scenario --test tui_capture \
    --message-format=json) >"$log" 2>"$log.stderr" || {
    echo "building the capture driver failed (see $log.stderr)" >&2
    exit 1
  }
  python3 -P -c '
import json, sys
for line in open(sys.argv[1], encoding="utf-8"):
    try:
        msg = json.loads(line)
    except ValueError:
        continue
    if msg.get("reason") == "compiler-artifact" and msg.get("executable") and msg["target"]["name"] == "tui_capture":
        print(msg["executable"])
' "$log" | tail -1
}

DRIVER="${TUI_CAPTURE_DRIVER:-$(build_driver)}"
[[ -x $DRIVER ]] || {
  echo "the capture driver was not built (see $SCRATCH/driver-build.log.stderr)" >&2
  exit 1
}

rc=0
if [[ -n $PARITY ]]; then
  mkdir -p "$(dirname "$PARITY")"
  PARITY=$(abs "$PARITY")
  (cd "$ROOT" && env TUI_PARITY_AHR="$AHR" TUI_PARITY_OUT="$PARITY" \
    TUI_PARITY_SCENARIO="$(basename "$(dirname "$AHR")")" \
    timeout 600 "$DRIVER" --ignored --exact parity_report --nocapture) \
    >"$SCRATCH/capture.log" 2>&1 || rc=$?
  OUT=$PARITY
else
  SCRIPT=$(abs "$SCRIPT")
  mkdir -p "$(dirname "$OUT")"
  OUT=$(abs "$OUT")
  (cd "$ROOT" && env AH="$AH" TUI_CAPTURE_AHR="$AHR" TUI_CAPTURE_THEME="$THEME" \
    TUI_CAPTURE_CARD_STYLE="$CARD_STYLE" TUI_CAPTURE_SCRIPT="$SCRIPT" TUI_CAPTURE_OUT="$OUT" \
    timeout 600 "$DRIVER" --ignored --exact capture_tui_story --nocapture) \
    >"$SCRATCH/capture.log" 2>&1 || rc=$?
fi
if [[ $rc != 0 ]]; then
  # The step and the screen the failure names are in the log.
  grep -v '^\s*$' "$SCRATCH/capture.log" | tail -60 >&2
  echo "$0: the capture failed (exit $rc; full log $SCRATCH/capture.log)" >&2
  exit 1
fi
echo "$OUT"
