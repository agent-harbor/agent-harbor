#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC25 C4a — Codex `post_tool_use` hook.
#
# Per `specs/Public/AHR-Event-Fusion.md §Design` step 4, the
# asynchronous SessionFileEvent watcher path needs structured
# tool-call signals from the agent.  Codex invokes hook scripts
# referenced from `~/.config/codex/config.yaml` after each tool
# turn.  Codex passes a JSON blob on stdin; we extract the tool
# name and tool_use_id and forward via ah-emit-session-moment.

set -uo pipefail

# Read stdin (JSON) if available, otherwise fall back to env-var
# conventions for older codex releases.
INPUT=""
if [[ -p /dev/stdin || -t 0 ]]; then
  :
else
  INPUT="$(cat 2>/dev/null || true)"
fi

# Best-effort fields without a JSON dependency.
TOOL="${TOOL_NAME:-codex-tool}"
USE_ID="${TOOL_USE_ID:-}"
if [[ -n "$INPUT" ]] && command -v python3 >/dev/null 2>&1; then
  parsed=$(python3 -c "
import json, sys
try:
    d = json.loads(sys.argv[1])
    print(d.get('tool', d.get('tool_name', '')))
    print(d.get('id', d.get('tool_use_id', '')))
except Exception:
    pass
" "$INPUT" 2>/dev/null || true)
  if [[ -n "$parsed" ]]; then
    TOOL="$(printf '%s\n' "$parsed" | sed -n '1p')"
    USE_ID="$(printf '%s\n' "$parsed" | sed -n '2p')"
  fi
fi

exec ah-emit-session-moment \
  --kind tool-end \
  --tool "${TOOL:-codex-tool}" \
  --label "codex:${TOOL:-tool}" \
  --description "post_tool_use tool_use_id=${USE_ID:-}"
