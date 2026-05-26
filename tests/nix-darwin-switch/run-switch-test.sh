#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
RUN_ID="$(date -u +%Y%m%dT%H%M%SZ)-$$"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/nix-darwin-switch/$RUN_ID"
TARGET_HOST=${AH_NIX_DARWIN_SWITCH_HOST:-${AH_NIX_DARWIN_SWITCH_TARGET:-}}
TARGET_USER=${AH_NIX_DARWIN_SWITCH_USER:-}
TARGET_PORT=${AH_NIX_DARWIN_SWITCH_PORT:-}
TARGET_KEY=${AH_NIX_DARWIN_SWITCH_KEY:-}
TARGET_PASSWORD=${AH_NIX_DARWIN_SWITCH_PASSWORD:-}
KEEP_REMOTE=${AH_NIX_DARWIN_SWITCH_KEEP_REMOTE:-0}

mkdir -p "$EVIDENCE_DIR"

die() {
  printf 'nix_darwin_rebuild_switch_preserves_live_sessions failed\n' >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  printf 'error: %s\n' "$*" >&2
  printf '%s\n' "$*" >"$EVIDENCE_DIR/error.log"
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || die "missing required command '$1'"
}

shell_quote() {
  printf '%q' "$1"
}

print_failure() {
  local status=$1
  printf 'nix_darwin_rebuild_switch_preserves_live_sessions failed\n' >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  if [ -f "$EVIDENCE_DIR/guest-driver.log" ]; then
    printf '%s\n' '--- guest-driver.log tail ---' >&2
    tail -120 "$EVIDENCE_DIR/guest-driver.log" >&2 || true
  fi
  find "$EVIDENCE_DIR" -type f \( -name 'darwin-rebuild-*.stderr.log' -o -name 'build-real-ah.stderr.log' \) -print |
    while IFS= read -r log; do
      printf '%s\n' "--- $(basename "$log") tail ---" >&2
      tail -80 "$log" >&2 || true
    done
  exit "$status"
}

ssh_command_prefix() {
  ssh_prefix=()
  if [ -n "$TARGET_PASSWORD" ]; then
    need sshpass
    ssh_prefix+=(sshpass -p "$TARGET_PASSWORD")
  fi
}

build_ssh_args() {
  ssh_args=(ssh -o ServerAliveInterval=15 -o ServerAliveCountMax=6)
  if [ -n "$TARGET_PASSWORD" ]; then
    ssh_args+=(-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null)
  else
    ssh_args+=(-o BatchMode=yes)
  fi
  [ -n "$TARGET_PORT" ] && ssh_args+=(-p "$TARGET_PORT")
  [ -n "$TARGET_KEY" ] && ssh_args+=(-i "$TARGET_KEY")
}

remote_target() {
  if [ -n "$TARGET_USER" ]; then
    printf '%s@%s\n' "$TARGET_USER" "$TARGET_HOST"
  else
    printf '%s\n' "$TARGET_HOST"
  fi
}

copy_repo_to_remote() {
  local remote=$1
  local remote_root=$2
  tar \
    --exclude='./.git' \
    --exclude='./target' \
    --exclude='./result' \
    --exclude='./nix-out' \
    --exclude='./.direnv' \
    --exclude='./node_modules' \
    --exclude='./crates/ah-tui/agent-requests/claude-code/2.1.137/request.json' \
    --exclude='./crates/ah-tui/agent-requests/codex/0.130.0/request.json' \
    --exclude='./crates/ah-tui/agent-requests/opencode/1.14.35/request.json' \
    -czf - -C "$REPO_ROOT" . |
    "${ssh_prefix[@]}" "${ssh_args[@]}" "$remote" "mkdir -p $(shell_quote "$remote_root") && tar -xzf - -C $(shell_quote "$remote_root")"
}

copy_remote_evidence() {
  local remote=$1
  local remote_root=$2
  mkdir -p "$EVIDENCE_DIR/guest"
  "${ssh_prefix[@]}" "${ssh_args[@]}" "$remote" "test -d $(shell_quote "$remote_root/evidence") && tar -czf - -C $(shell_quote "$remote_root") evidence || true" |
    tar -xzf - -C "$EVIDENCE_DIR/guest" 2>/dev/null || true
}

run_remote() {
  need ssh
  need tar
  ssh_command_prefix
  build_ssh_args
  local remote
  remote=$(remote_target)
  local remote_root
  set +e
  remote_root=$("${ssh_prefix[@]}" "${ssh_args[@]}" "$remote" 'mktemp -d "${TMPDIR:-/tmp}/ah-nix-darwin-switch.XXXXXX"' 2>"$EVIDENCE_DIR/ssh-mktemp.stderr.log")
  local ssh_status=$?
  set -e
  if [ "$ssh_status" -ne 0 ]; then
    printf '%s\n' '--- ssh-mktemp.stderr.log tail ---' >&2
    tail -80 "$EVIDENCE_DIR/ssh-mktemp.stderr.log" >&2 || true
    die "failed to connect to macOS target '$remote' and create a temporary directory"
  fi
  printf 'remote_root=%s\n' "$remote_root" >"$EVIDENCE_DIR/remote.txt"

  if ! copy_repo_to_remote "$remote" "$remote_root" >"$EVIDENCE_DIR/repo-copy.log" 2>&1; then
    printf '%s\n' '--- repo-copy.log tail ---' >&2
    tail -80 "$EVIDENCE_DIR/repo-copy.log" >&2 || true
    die "failed to copy checkout to macOS target '$remote'"
  fi

  local remote_env
  remote_env="AH_NIX_DARWIN_SWITCH_EVIDENCE_DIR=$(shell_quote "$remote_root/evidence")"
  if [ -n "${AH_NIX_DARWIN_SWITCH_SUDO:-}" ]; then
    remote_env="$remote_env AH_NIX_DARWIN_SWITCH_SUDO=$(shell_quote "$AH_NIX_DARWIN_SWITCH_SUDO")"
  fi
  if [ -n "${AH_NIX_DARWIN_SWITCH_AH_ATTR:-}" ]; then
    remote_env="$remote_env AH_NIX_DARWIN_SWITCH_AH_ATTR=$(shell_quote "$AH_NIX_DARWIN_SWITCH_AH_ATTR")"
  fi

  set +e
  "${ssh_prefix[@]}" "${ssh_args[@]}" "$remote" \
    "cd $(shell_quote "$remote_root") && $remote_env ./tests/nix-darwin-switch/guest-driver.sh" \
    >"$EVIDENCE_DIR/guest-driver.log" 2>&1
  local status=$?
  set -e

  copy_remote_evidence "$remote" "$remote_root"
  if [ "$KEEP_REMOTE" != "1" ]; then
    "${ssh_prefix[@]}" "${ssh_args[@]}" "$remote" "rm -rf $(shell_quote "$remote_root")" >/dev/null 2>&1 || true
  fi

  if [ "$status" -eq 0 ]; then
    printf 'nix_darwin_rebuild_switch_preserves_live_sessions passed\n'
    printf 'evidence: %s\n' "$EVIDENCE_DIR"
  else
    print_failure "$status"
  fi
}

run_local() {
  [ "$(uname -s)" = "Darwin" ] ||
    die "no macOS target supplied. Set AH_NIX_DARWIN_SWITCH_HOST plus optional AH_NIX_DARWIN_SWITCH_USER/PORT/KEY/PASSWORD, or run on a dedicated Darwin host with AH_NIX_DARWIN_SWITCH_ALLOW_LOCAL=1"
  [ "${AH_NIX_DARWIN_SWITCH_ALLOW_LOCAL:-0}" = "1" ] ||
    die "local Darwin execution changes the active nix-darwin system; rerun on a dedicated host with AH_NIX_DARWIN_SWITCH_ALLOW_LOCAL=1"

  set +e
  AH_NIX_DARWIN_SWITCH_EVIDENCE_DIR="$EVIDENCE_DIR" "$SCRIPT_DIR/guest-driver.sh" \
    >"$EVIDENCE_DIR/guest-driver.log" 2>&1
  local status=$?
  set -e

  if [ "$status" -eq 0 ]; then
    printf 'nix_darwin_rebuild_switch_preserves_live_sessions passed\n'
    printf 'evidence: %s\n' "$EVIDENCE_DIR"
  else
    print_failure "$status"
  fi
}

if [ -n "$TARGET_HOST" ]; then
  run_remote
else
  run_local
fi
