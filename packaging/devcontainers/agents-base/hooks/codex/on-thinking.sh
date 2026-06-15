#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC25 C4a — Codex `on_thinking` hook.
#
# Per `specs/Public/AHR-Event-Fusion.md §Design` step 4: structured
# reasoning-pass signals (Codex's chain-of-thought boundaries) feed
# the AHR's `agent_thinking` channel for time-travel replay.

set -uo pipefail

exec ah-emit-session-moment \
  --kind thinking \
  --tool codex \
  --label "codex:thinking" \
  --description "${THINKING_PHASE:-} ${THINKING_TOKENS_USED:-}"
