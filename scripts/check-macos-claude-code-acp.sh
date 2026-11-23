#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Check that a macOS app bundle's claude-code-acp runs without Nix
# (specs/Packaging.md, "Bundled AI agents"; operator decision K1 (a)).
#
# Usage:
#   scripts/check-macos-claude-code-acp.sh [--expect-claude-version <v>] <Agent Harbor.app>
#
# Run on the signed app, it exercises what signing can break: the app's
# executable started as Node.js (ELECTRON_RUN_AS_NODE=1) under the hardened
# runtime with the app's entitlements, and the bundled Claude Code with the
# entitlements it is signed with. Every command runs under `env -i` with only
# /usr/bin:/bin on PATH (AH_CLAUDE_CODE_ACP_CHECK_PATH), so nothing from Nix
# or the runner's shell can stand in for a missing piece:
#
#   1. `claude-code-acp --version` must print the adapter's version, read from
#      the bundled package.json. The adapter imports the Claude Agent SDK
#      before it answers, so this also loads the bundled npm tree.
#   2. `claude-code-acp --cli --help` makes the adapter run the Claude Code
#      that CLAUDE_CODE_EXECUTABLE names with `--help`, whose usage line
#      ("Usage: claude") must appear. (The adapter answers `--version`
#      itself, before it looks at `--cli`.)
#   3. The bundled `claude-code-acp-runtime/claude --version` must report
#      "<version> (Claude Code)", and <version> must be
#      --expect-claude-version when that is given.
#
# Each command is bounded (AH_CLAUDE_CODE_ACP_CHECK_MAX_SECS, default 300 s),
# because the first launch of a newly signed executable on macOS can take tens
# of seconds (issues/2026-11-22-the-macos-release-webui-check-counts-a-slow-first-launch-and-hides-the-servers-log.org)
# and a hang must fail the check rather than the job's time limit.
#
# Used by .github/workflows/release.yml (build-macos, after "Sign App Bundle")
# and scripts/fleet_sign_macos.py (verify). tests/macos_claude_code_acp_contract.py
# runs it against a fixture app.

set -euo pipefail

usage() {
  echo "Usage: $0 [--expect-claude-version <version>] <app bundle>" >&2
  exit 2
}

EXPECT_CLAUDE_VERSION=""
while [[ $# -gt 0 ]]; do
  case "$1" in
  --expect-claude-version)
    [[ $# -ge 2 && -n "$2" ]] || usage
    EXPECT_CLAUDE_VERSION="$2"
    shift 2
    ;;
  -*) usage ;;
  *) break ;;
  esac
done
[[ $# -eq 1 ]] || usage
readonly APP="$1"
readonly MAX_SECS="${AH_CLAUDE_CODE_ACP_CHECK_MAX_SECS:-300}"
# The PATH the launcher gets: macOS's system directories, which hold the
# readlink and sed it may use and nothing that could stand in for Node.js.
# Overridable only so the contract test can run it on Linux distributions
# whose /usr/bin and /bin are nearly empty (NixOS).
readonly SYSTEM_PATH="${AH_CLAUDE_CODE_ACP_CHECK_PATH:-/usr/bin:/bin}"
[[ "$MAX_SECS" =~ ^[1-9][0-9]*$ ]] || {
  echo "AH_CLAUDE_CODE_ACP_CHECK_MAX_SECS must be a positive integer, is '$MAX_SECS'" >&2
  exit 2
}

readonly CLI="$APP/Contents/Resources/cli"
readonly LAUNCHER="$CLI/claude-code-acp"
readonly PACKAGE_JSON="$CLI/claude-code-acp-runtime/package/package.json"

log() { printf '[check-claude-code-acp] %s\n' "$*"; }
die() {
  printf '[check-claude-code-acp] FAIL: %s\n' "$*" >&2
  exit 1
}

[[ -x "$LAUNCHER" ]] || die "$LAUNCHER is missing or not executable"
[[ -f "$PACKAGE_JSON" ]] || die "$PACKAGE_JSON is missing"
# The first "version" key, which npm writes at the top level before any nested one.
ADAPTER_VERSION="$(grep -o '"version"[[:space:]]*:[[:space:]]*"[^"]*"' "$PACKAGE_JSON" | head -n 1 | sed 's/.*"\([^"]*\)"$/\1/' || true)"
[[ -n "$ADAPTER_VERSION" ]] || die "no top-level \"version\" in $PACKAGE_JSON"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/check-claude-code-acp.XXXXXX")"
CHILD=""
cleanup() {
  if [[ -n "$CHILD" ]]; then
    kill "$CHILD" 2>/dev/null || true
  fi
  rm -rf "${WORK:?}"
}
trap cleanup EXIT
mkdir -p "$WORK/home"

# run_bounded <name> <command...>: run the command under env -i, with output
# in $WORK/<name>.out and .err; returns its exit status, or fails on a timeout.
run_bounded() {
  local name="$1" start status=0 shown
  shift
  shown="${*#"$CLI/"}"
  start=$SECONDS
  /usr/bin/env -i PATH="$SYSTEM_PATH" HOME="$WORK/home" TMPDIR="$WORK" \
    "$@" </dev/null >"$WORK/$name.out" 2>"$WORK/$name.err" &
  CHILD=$!
  while kill -0 "$CHILD" 2>/dev/null; do
    if [[ $((SECONDS - start)) -ge $MAX_SECS ]]; then
      kill "$CHILD" 2>/dev/null || true
      CHILD=""
      cat "$WORK/$name.err" >&2 || true
      die "'$shown' did not finish within ${MAX_SECS}s"
    fi
    sleep 1
  done
  wait "$CHILD" || status=$?
  CHILD=""
  log "'$shown' took $((SECONDS - start))s (exit status $status)."
  return "$status"
}

show() {
  echo "--- stdout ---" >&2
  head -c 4000 "$WORK/$1.out" >&2 || true
  echo "--- stderr ---" >&2
  head -c 4000 "$WORK/$1.err" >&2 || true
}

status=0
run_bounded adapter "$LAUNCHER" --version || status=$?
if [[ $status -ne 0 || "$(tr -d '\r' <"$WORK/adapter.out")" != "$ADAPTER_VERSION" ]]; then
  show adapter
  die "'claude-code-acp --version' exited $status and did not print the bundled adapter's version $ADAPTER_VERSION"
fi
log "PASS: the app's executable runs the bundled adapter $ADAPTER_VERSION as Node.js."

status=0
run_bounded adapter-cli "$LAUNCHER" --cli --help || status=$?
if [[ $status -ne 0 ]] || ! grep -q 'Usage: claude' "$WORK/adapter-cli.out"; then
  show adapter-cli
  die "'claude-code-acp --cli --help' exited $status without Claude Code's 'Usage: claude' line"
fi
log "PASS: the adapter runs the Claude Code that CLAUDE_CODE_EXECUTABLE names."

status=0
run_bounded claude "$CLI/claude-code-acp-runtime/claude" --version || status=$?
CLAUDE_LINE="$(grep -m 1 '(Claude Code)' "$WORK/claude.out" || true)"
if [[ $status -ne 0 || -z "$CLAUDE_LINE" ]]; then
  show claude
  die "the bundled Claude Code's --version exited $status without a '(Claude Code)' version line"
fi
if [[ -n "$EXPECT_CLAUDE_VERSION" && "${CLAUDE_LINE%% *}" != "$EXPECT_CLAUDE_VERSION" ]]; then
  die "the bundled Claude Code reports '$CLAUDE_LINE', expected $EXPECT_CLAUDE_VERSION"
fi
log "PASS: the bundled Claude Code runs: $CLAUDE_LINE"
