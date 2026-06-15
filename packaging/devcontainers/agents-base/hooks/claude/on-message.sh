#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC25 C4a — Claude Code `UserPromptSubmit` / message hook.
#
# Per `specs/Public/AHR-Event-Fusion.md §Design` step 4, the
# session-watcher path is the canonical source of structured
# message events for the fusion layer.  Claude Code fires this
# hook on each user message submission and each assistant reply
# boundary.

set -uo pipefail

exec ah-emit-session-moment \
  --kind message \
  --tool claude \
  --label "claude:message" \
  --description "${MESSAGE_ROLE:-}: ${MESSAGE_PREVIEW:-}"
