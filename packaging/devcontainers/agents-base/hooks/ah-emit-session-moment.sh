#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Per-spec time-travel hook emitter.
#
# Per `specs/Public/Nix-Devcontainer/Devcontainer-Design.md
# §"Time-Travel Event Emission in Devcontainer"`: agent tool built-in
# hooks (Claude Code hooks, Codex hooks) emit SessionMoment events at
# tool boundaries. This script is the canonical helper a hook
# configuration invokes — e.g. `~/.claude/hooks/PostToolUse` calls
# `ah-emit-session-moment --kind tool-end --tool <name>`.
#
# SC25 C4a — promoted from the SC11 fallback-to-file stub to a real
# bridge into the in-VM recorder. The script now:
#
# 1. Builds a SessionMoment JSON object from the parsed flags
#    (label/description/type/details).
#
# 2. Tries to POST it to the recorder's session-scoped UDS at
#    `$AH_RECORDER_SOCKET` (defaults to
#    `/run/ah-recorder/session.sock`). curl is preferred; falls back
#    to socat / python3 / nc -U so the script works on the smallest
#    devcontainer base image (only one of those tools needs to be
#    present).
#
# 3. Mirrors the JSON line to the legacy
#    `$AH_SESSION_MOMENT_LOG` file (default
#    `/tmp/ah-session-moments.jsonl`) for offline replay + as a
#    fallback when no UDS is bound — preserving the SC11 contract.
#
# 4. Exits 0 UNCONDITIONALLY — a misconfigured hook must never break
#    the agent's command pipeline. UDS POST failures are silently
#    swallowed (the file mirror remains the safety net).

set -uo pipefail

LOG="${AH_SESSION_MOMENT_LOG:-/tmp/ah-session-moments.jsonl}"
SOCK="${AH_RECORDER_SOCKET:-/run/ah-recorder/session.sock}"
SESSION_ID="${AH_SESSION_ID:-}"

KIND="unknown"
TOOL=""
DETAILS=""
LABEL=""
DESCRIPTION=""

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
  --label)
    LABEL="$2"
    shift 2
    ;;
  --description)
    DESCRIPTION="$2"
    shift 2
    ;;
  *)
    shift
    ;;
  esac
done

TIMESTAMP="$(date -u +%Y-%m-%dT%H:%M:%S.%3NZ 2>/dev/null || date -u +%Y-%m-%dT%H:%M:%SZ)"

# Best-effort JSON escape — sufficient for the values agents pass
# (tool names, plaintext labels). We do not try to handle arbitrary
# binary; the recorder rejects malformed payloads anyway.
json_escape() {
  printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e 's/$/\\n/' | tr -d '\n' | sed 's/\\n$//'
}

KIND_J="$(json_escape "$KIND")"
TOOL_J="$(json_escape "$TOOL")"
DETAILS_J="$(json_escape "$DETAILS")"
LABEL_J="$(json_escape "$LABEL")"
DESC_J="$(json_escape "$DESCRIPTION")"
SESSION_J="$(json_escape "$SESSION_ID")"

PAYLOAD="$(
  cat <<EOF
{"ts":"$TIMESTAMP","kind":"$KIND_J","tool":"$TOOL_J","details":"$DETAILS_J","label":"$LABEL_J","description":"$DESC_J","session_id":"$SESSION_J"}
EOF
)"

# 1) Mirror to the legacy log file (always; this is the
#    `SessionFileEvent` watcher source per AHR-Event-Fusion §Design
#    step 4 when the recorder UDS is unavailable).
mkdir -p "$(dirname "$LOG")" 2>/dev/null || true
printf '%s\n' "$PAYLOAD" >>"$LOG" 2>/dev/null || true

# 2) POST to the recorder UDS when one is bound.  Each transport is
#    tried in turn; the first that's on PATH and reports success
#    short-circuits the rest.  All failures are silent (the agent
#    pipeline must never break) — the log file is the safety net.
if [[ -S "$SOCK" ]]; then
  if command -v curl >/dev/null 2>&1; then
    curl --silent --show-error --fail \
      --unix-socket "$SOCK" \
      -H "Content-Type: application/json" \
      -X POST -d "$PAYLOAD" \
      "http://localhost/v1/session-moments" >/dev/null 2>&1 || true
  elif command -v socat >/dev/null 2>&1; then
    printf 'POST /v1/session-moments HTTP/1.0\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: %d\r\n\r\n%s' \
      "${#PAYLOAD}" "$PAYLOAD" |
      socat - "UNIX-CONNECT:$SOCK" >/dev/null 2>&1 || true
  elif command -v python3 >/dev/null 2>&1; then
    python3 - "$SOCK" "$PAYLOAD" <<'PY' >/dev/null 2>&1 || true
import socket, sys
sock_path, payload = sys.argv[1], sys.argv[2]
req = (
    "POST /v1/session-moments HTTP/1.0\r\n"
    "Host: localhost\r\n"
    "Content-Type: application/json\r\n"
    f"Content-Length: {len(payload)}\r\n\r\n"
).encode() + payload.encode()
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sock_path)
s.sendall(req)
s.close()
PY
  elif command -v nc >/dev/null 2>&1; then
    printf 'POST /v1/session-moments HTTP/1.0\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: %d\r\n\r\n%s' \
      "${#PAYLOAD}" "$PAYLOAD" |
      nc -U "$SOCK" >/dev/null 2>&1 || true
  fi
fi

exit 0
