#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11 STUB — per-spec time-travel hook emitter.
#
# Per `specs/Public/Nix-Devcontainer/Devcontainer-Design.md
# §"Time-Travel Event Emission in Devcontainer"`: agent tool built-in
# hooks (Claude Code hooks, Codex hooks) emit SessionMoment events at
# tool boundaries. This script is the canonical helper a hook
# configuration invokes — e.g.
# `~/.claude/hooks/PostToolUse` calls
# `ah-emit-session-moment --kind tool-end --tool <name>`.
#
# This is a STUB for SC11. The real wiring lands when the AHR fusion
# infrastructure migrates from the recorder to use these hooks
# (`specs/Public/AHR-Event-Fusion.md`). For now the script:
#
#  1. Writes a JSON line to `$AH_SESSION_MOMENT_LOG` (default
#     `/tmp/ah-session-moments.jsonl`) so projects can verify their
#     hook config is firing.
#  2. Exits 0 unconditionally so a misconfigured hook never breaks
#     the agent's command pipeline.

set -uo pipefail

LOG="${AH_SESSION_MOMENT_LOG:-/tmp/ah-session-moments.jsonl}"

KIND="unknown"
TOOL=""
DETAILS=""

while [[ $# -gt 0 ]]; do
  case "$1" in
  --kind)
    KIND="$2"
    shift 2
    ;;
  --tool)
    TOOL="$2"
    shift 2
    ;;
  --details)
    DETAILS="$2"
    shift 2
    ;;
  *)
    shift
    ;;
  esac
done

TIMESTAMP="$(date -u +%Y-%m-%dT%H:%M:%S.%3NZ 2>/dev/null || date -u +%Y-%m-%dT%H:%M:%SZ)"

# Best-effort: a missing log dir or a read-only filesystem doesn't
# break the agent's exec pipeline.
mkdir -p "$(dirname "$LOG")" 2>/dev/null || true

printf '{"ts":"%s","kind":"%s","tool":"%s","details":"%s"}\n' \
  "$TIMESTAMP" "$KIND" "$TOOL" "$DETAILS" >>"$LOG" 2>/dev/null || true

exit 0
