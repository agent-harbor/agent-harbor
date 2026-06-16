#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC25 C4a — Codex `on_message` hook.
#
# Per `specs/Public/AHR-Event-Fusion.md §Design` step 4.

set -uo pipefail

exec ah-emit-session-moment \
  --kind message \
  --tool codex \
  --label "codex:message" \
  --description "${MESSAGE_ROLE:-} ${MESSAGE_PREVIEW:-}"
