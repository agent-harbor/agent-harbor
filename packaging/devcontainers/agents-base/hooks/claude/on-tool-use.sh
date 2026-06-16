#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC25 C4a — Claude Code `PostToolUse` hook.
#
# Per `specs/Public/AHR-Event-Fusion.md §Design` step 4, the
# asynchronous SessionFileEvent watcher path needs structured
# tool-call signals from the agent.  Claude Code invokes scripts
# under `~/.claude/hooks/` per the lifecycle stage; the dispatcher
# in `~/.claude/settings.json` (see hooks/README.md) wires
# `PostToolUse` → this script.
#
# Claude passes the following env vars on each invocation:
#   TOOL_NAME       - the canonical tool name (e.g. "Bash", "Read")
#   TOOL_USE_ID     - the tool_use_id correlating with LlmRequest
#   TOOL_INPUT_JSON - JSON of the tool call args (may be empty)
#
# We forward all three into ah-emit-session-moment which (a)
# mirrors a JSONL line to $AH_SESSION_MOMENT_LOG and (b) POSTs a
# SessionMoment to the in-VM recorder's UDS at $AH_RECORDER_SOCKET.

set -uo pipefail

exec ah-emit-session-moment \
  --kind tool-end \
  --tool "${TOOL_NAME:-unknown}" \
  --label "claude:${TOOL_NAME:-unknown}" \
  --description "PostToolUse tool_use_id=${TOOL_USE_ID:-} input=${TOOL_INPUT_JSON:-}"
