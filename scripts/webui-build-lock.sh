#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Checkout-scoped mutex for exclusive users of the WebUI app source tree.
#
# Why this exists
# ---------------
# Two independent `just` targets drive the same `webui/app` checkout:
#
#   * `just electron-build-webui` -> `webui/app/scripts/build-csr.sh` -> `vinxi build`
#   * `just webui-test-e2e`       -> `webui/e2e-tests/start-servers.sh` -> `vinxi dev`
#
# They contend on two resources that have a hard single-writer contract:
#
#   1. `webui/app/.vinxi/build/<router>` — vinxi hardcodes this path
#      (`join(appRoot, ".vinxi", "build", router.name)` in
#      `vinxi/lib/router-modes.js`) and *deletes it recursively* at the start of
#      a build (`vinxi/lib/build.js`). SolidStart does not surface the per-router
#      `outDir` override, so the directory cannot be made unique per invocation.
#      A `vinxi dev` startup therefore wipes the bundle a concurrent
#      `vinxi build` has just produced.
#   2. `build-csr.sh` swaps tracked sources in place for the duration of the CSR
#      build (`src/routes/(app)/dashboard.tsx` and `src/entry-client.tsx` are moved
#      aside and replaced with their `.csr` variants). A dev server watching the
#      same tree would hot-reload the half-swapped sources.
#
# Neither is a service expected to serve concurrent users — they are singleton
# build state, which is the documented carve-out for serialization in
# docs/contributors/how-to-solve-test-concurrency-issues.md. Everything else in
# both suites still runs in parallel; only these exclusive windows are ordered.
#
# `flock` is not available on the Windows DIY toolchain, so this uses `mkdir`,
# which is atomic on every filesystem we target.
#
# Usage:
#   scripts/webui-build-lock.sh run -- <command> [args...]   # hold for one command
#   scripts/webui-build-lock.sh acquire                      # hold until released
#   scripts/webui-build-lock.sh release

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

LOCK_DIR="$REPO_ROOT/webui/app/.webui-build.lock"
OWNER_FILE="$LOCK_DIR/owner"

# How long to wait for the peer to finish before giving up. The longest holder is
# the e2e suite, which keeps the lock for its whole run.
WAIT_TIMEOUT_SECONDS="${WEBUI_BUILD_LOCK_TIMEOUT:-1800}"
# A lock older than this is treated as abandoned (holder crashed / was killed).
STALE_AFTER_SECONDS="${WEBUI_BUILD_LOCK_STALE_AFTER:-2400}"

log() { echo "[webui-build-lock] $*" >&2; }

lock_age_seconds() {
  local now created
  now=$(date +%s)
  created=$(cat "$LOCK_DIR/created-at" 2>/dev/null || echo "$now")
  echo $((now - created))
}

break_if_stale() {
  [ -d "$LOCK_DIR" ] || return 0
  local age
  age=$(lock_age_seconds)
  if [ "$age" -gt "$STALE_AFTER_SECONDS" ]; then
    log "breaking stale lock held by '$(cat "$OWNER_FILE" 2>/dev/null || echo unknown)' (${age}s old)"
    rm -rf "$LOCK_DIR"
  fi
}

acquire() {
  local owner="${1:-$$}"
  local waited=0
  mkdir -p "$(dirname "$LOCK_DIR")"
  while ! mkdir "$LOCK_DIR" 2>/dev/null; do
    break_if_stale
    if mkdir "$LOCK_DIR" 2>/dev/null; then
      break
    fi
    if [ "$waited" -ge "$WAIT_TIMEOUT_SECONDS" ]; then
      log "timed out after ${waited}s waiting for '$(cat "$OWNER_FILE" 2>/dev/null || echo unknown)'"
      return 1
    fi
    if [ "$waited" -eq 0 ]; then
      log "waiting for '$(cat "$OWNER_FILE" 2>/dev/null || echo unknown)' to release the WebUI build lock..."
    fi
    sleep 2
    waited=$((waited + 2))
  done
  date +%s >"$LOCK_DIR/created-at"
  echo "$owner" >"$OWNER_FILE"
  # Note: an `[ ... ] && log ...` one-liner here would be a `set -e` hazard in the
  # common uncontended case (waited == 0), so keep it an explicit `if`.
  if [ "$waited" -gt 0 ]; then
    log "acquired after ${waited}s"
  fi
  return 0
}

release() {
  rm -rf "$LOCK_DIR"
}

case "${1:-}" in
run)
  shift
  [ "${1:-}" = "--" ] && shift
  [ $# -gt 0 ] || {
    log "run requires a command"
    exit 2
  }
  acquire "$* (pid $$)"
  trap release EXIT
  "$@"
  ;;
acquire)
  acquire "${2:-pid $$}"
  ;;
release)
  release
  ;;
*)
  log "usage: $0 {run -- <cmd>|acquire [owner]|release}"
  exit 2
  ;;
esac
