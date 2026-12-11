#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Tries to reproduce: right after `claude --resume`, the Enter that follows a
# paste is ignored, and the pasted text stays in the composer until a later
# Enter. On 2026-12-09 it did not reproduce it (README.md).
#
# Each run:
#   1. creates a throwaway session whose turn starts a background command
#      (`sleep 900`), and kills Claude Code while that command still runs;
#   2. resumes it interactively in a private tmux server;
#   3. PASTE_DELAY seconds after launch, pastes a three-line note (bracketed
#      paste), presses Enter 1 s later, and Enter again 10 s after that;
#   4. reads the session transcript for the time the note was recorded as a
#      user message, relative to the two Enters.
#
# Claude Code runs against mock_api.py, a local stand-in for the Messages
# API, with its own temporary configuration directory (onboarding done, the
# project trusted, the dummy API key approved), so no account, model request
# or existing configuration is involved.
#
# Usage: reproduce.sh [runs]          (default 3)
#   CLAUDE       the Claude Code command   (default: claude)
#   PASTE_DELAY  seconds after launch      (default: 0.2; a paste after
#                startup, e.g. 10, is the control and is submitted at once)
#   NO_TASK=1    the control without an unfinished background command
#   KEEP=1       keep the temporary directory (transcripts, API log, screens)
#   MOCK_DELAY   seconds the stand-in API waits before each response
#                (default 0; a real model takes seconds)
#
# Needs tmux and python3.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
runs=${1:-3}
claude=${CLAUDE:-claude}
delay=${PASTE_DELAY:-0.2}
work=$(mktemp -d)
sock="resume-paste-$$"
cleanup() {
  tmux -L "$sock" kill-server 2>/dev/null || true
  if [ -n "${KEEP:-}" ]; then echo "kept: $work"; else rm -rf "$work"; fi
}
trap cleanup EXIT

# The stand-in API and an isolated configuration.
python3 "$here/mock_api.py" "$work/port" "$work/api.log" &
api=$!
trap 'kill $api 2>/dev/null; cleanup' EXIT
for _ in $(seq 1 50); do
  [ -s "$work/port" ] && break
  sleep 0.1
done
project="$work/project"
config="$work/config"
mkdir -p "$project" "$config"
project=$(cd "$project" && pwd -P) # the path Claude Code records trust under
key="sk-ant-api03-reproduction-only-$(printf '%020d' 0)"
python3 - "$config/.claude.json" "$project" "$key" <<'EOF'
import json, sys
path, project, key = sys.argv[1:4]
json.dump({
    "hasCompletedOnboarding": True,
    "projects": {project: {"hasTrustDialogAccepted": True}},
    "customApiKeyResponses": {"approved": [key[-20:]], "rejected": []},
    "bypassPermissionsModeAccepted": True,
}, open(path, "w"))
EOF
echo '{"skipDangerousModePermissionPrompt": true}' >"$config/settings.json"
export CLAUDE_CONFIG_DIR="$config"
export ANTHROPIC_BASE_URL="http://127.0.0.1:$(cat "$work/port")"
export ANTHROPIC_API_KEY="$key"
export CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 DISABLE_AUTOUPDATER=1

echo "$($claude --version), paste at +${delay}s, API delay ${MOCK_DELAY:-0}s, unfinished background command: $([ -n "${NO_TASK:-}" ] && echo no || echo yes)"
for run in $(seq 1 "$runs"); do
  cd "$project"
  if [ -n "${NO_TASK:-}" ]; then
    prompt="Reply with the single word: ready"
  else
    prompt="Use the Bash tool with run_in_background set to true to run: sleep 900. Do not wait for it. Then reply with the single word: ready"
  fi
  # The session that leaves a background command running: started
  # interactively, and killed once its turn has ended (print mode would wait
  # for the command instead).
  before=$(ls "$config"/projects/*/*.jsonl 2>/dev/null | sort || true)
  tmux -L "$sock" -f /dev/null new-session -d -x 160 -y 45 -c "$project" \
    "$claude --dangerously-skip-permissions '$prompt'"
  transcript=""
  for _ in $(seq 1 120); do
    sleep 0.5
    transcript=$(comm -13 <(echo "$before") <(ls "$config"/projects/*/*.jsonl 2>/dev/null | sort) | head -1 || true)
    [ -n "$transcript" ] && grep -q '"text":"ready"' "$transcript" && break
  done
  sleep 1
  tmux -L "$sock" kill-server 2>/dev/null || true
  [ -n "$transcript" ] || {
    echo "run $run: the first session wrote no transcript"
    continue
  }
  session=$(basename "$transcript" .jsonl)
  sleep 1

  note="resume-paste note $run $$"
  printf '%s\nsecond line\nthird line' "$note" >"$work/note"
  tmux -L "$sock" -f /dev/null new-session -d -x 160 -y 45 -c "$project" \
    "$claude --dangerously-skip-permissions --resume $session; echo CLAUDE-EXITED \$?; sleep 60"
  t0=$(date +%s.%N)
  sleep "$delay"
  tmux -L "$sock" load-buffer "$work/note"
  tmux -L "$sock" paste-buffer -p
  tp=$(date +%s.%N)
  sleep 1
  tmux -L "$sock" send-keys Enter
  t1=$(date +%s.%N)
  sleep 10
  tmux -L "$sock" send-keys Enter
  t2=$(date +%s.%N)
  sleep 8
  tmux -L "$sock" capture-pane -p >"$work/screen-$run"
  tmux -L "$sock" kill-server 2>/dev/null || true
  if grep -q CLAUDE-EXITED "$work/screen-$run"; then
    echo "run $run: Claude Code exited; its screen:"
    grep -v '^\s*$' "$work/screen-$run" | tail -15
  fi

  python3 "$here/classify.py" "$transcript" "$note" "$t0" "$tp" "$t1" "$t2" "$run"
done
