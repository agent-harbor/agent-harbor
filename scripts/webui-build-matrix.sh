#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M0a build matrix: prove the open-source dashboard builds (client + SSR +
# tests + production packaging) with the private `platform/` git submodule both
# PRESENT and ABSENT.
#
# This is the runnable counterpart of the milestone verification test
# `build_matrix_submodule_present_and_absent` in
# platform/specs/Platform-Commercial.milestones.org. It backs the
# "Architectural Separation" guarantee that the open dashboard works standalone
# because route shells import the always-present `@agent-harbor/platform-contract`
# package (bundler-aliased to the commercial implementation only when the
# submodule is present), never a bare `@agent-harbor/platform/...` specifier.
#
# Usage:
#   scripts/webui-build-matrix.sh [present|absent|both]
#
# Default is "both". Run inside the dev shell, e.g.:
#   direnv exec . scripts/webui-build-matrix.sh
#
# The "absent" pass temporarily relocates the platform submodule out of the
# tree, reinstalls JS deps (node-modules linker) so the workspace is dropped,
# builds + tests, then ALWAYS restores the submodule and reinstalls — even if a
# build fails — via an EXIT trap.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

MODE="${1:-both}"
PLATFORM_DIR="$REPO_ROOT/platform"
PLATFORM_STASH="$REPO_ROOT/.platform-absent-stash"

log() { printf '\n\033[1;36m[build-matrix] %s\033[0m\n' "$*"; }
err() { printf '\n\033[1;31m[build-matrix] %s\033[0m\n' "$*" >&2; }

# Run the full open-dashboard build + the platform-seam unit tests. The build
# covers client, SSR, and production packaging (vinxi/Nitro cloudflare-pages
# preset). The unit tests cover the route shells that import the contract.
run_webui_checks() {
  local label="$1"
  log "[$label] building WebUI (client + SSR + production packaging) ..."
  yarn workspace @agent-harbor/rest-client run build
  yarn workspace @agent-harbor/sse-client run build
  yarn workspace @agent-harbor/webui-shared run build
  yarn workspace ah-webui-ssr-sidecar run build
  log "[$label] running platform-seam unit tests ..."
  # Target the route-shell + contract tests specifically: these are the ones
  # that exercise the `@agent-harbor/platform-contract` import seam.
  ( cd webui/app && yarn vitest run \
      src/routes/__tests__ \
      src/components/platform \
      src/lib/__tests__/nav-registry.test.ts )
  log "[$label] OK"
}

build_present() {
  if [[ ! -f "$PLATFORM_DIR/src/viewmodel/auth-vm.ts" ]]; then
    err "platform submodule is not checked out; cannot run the PRESENT pass."
    err "run: git submodule update --init platform"
    return 1
  fi
  log "=== PRESENT: platform submodule checked out ==="
  run_webui_checks "present"
}

restore_platform() {
  if [[ -d "$PLATFORM_STASH" && ! -e "$PLATFORM_DIR" ]]; then
    log "restoring platform submodule ..."
    mv "$PLATFORM_STASH" "$PLATFORM_DIR"
    log "reinstalling JS deps to re-link the platform workspace ..."
    YARN_ENABLE_IMMUTABLE_INSTALLS=false yarn install >/dev/null 2>&1 || true
  fi
}

build_absent() {
  log "=== ABSENT: platform submodule removed from the tree ==="
  # Ensure restoration happens no matter how we exit.
  trap restore_platform EXIT

  if [[ -e "$PLATFORM_DIR" ]]; then
    log "relocating platform submodule out of the tree ..."
    mv "$PLATFORM_DIR" "$PLATFORM_STASH"
  fi

  log "reinstalling JS deps so the platform workspace is dropped ..."
  # The lockfile pins the `@agent-harbor/platform` workspace, which is now gone,
  # so this transient install must be allowed to mutate the lockfile. We restore
  # the submodule (and the original lockfile via the restore reinstall) at the
  # end, so the working tree returns to its committed state.
  YARN_ENABLE_IMMUTABLE_INSTALLS=false yarn install

  run_webui_checks "absent"

  # Explicit restore (the trap is a safety net for the failure path).
  restore_platform
  trap - EXIT
}

case "$MODE" in
  present) build_present ;;
  absent)  build_absent ;;
  both)
    build_present
    build_absent
    ;;
  *)
    err "unknown mode: $MODE (expected present|absent|both)"
    exit 2
    ;;
esac

log "build matrix complete: $MODE"
