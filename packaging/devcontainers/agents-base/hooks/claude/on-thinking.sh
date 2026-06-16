#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC25 C4a — Claude Code `Thinking` hook.
#
# Per `specs/Public/AHR-Event-Fusion.md §Design` step 4: structured
# agent-thought events feed the AHR's `agent_thinking` channel so
# time-travel UI can highlight reasoning passes alongside tool
# boundaries.  Claude Code emits this hook around each extended-
# thinking block; the env vars `THINKING_BUDGET` and
# `THINKING_TOKENS_USED` (when present) are forwarded as details.

set -uo pipefail

exec ah-emit-session-moment \
  --kind thinking \
  --tool claude \
  --label "claude:thinking" \
  --description "budget=${THINKING_BUDGET:-?} used=${THINKING_TOKENS_USED:-?}"
