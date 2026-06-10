#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# sync-to-public-repo.sh — Sync content from the private repo to the public
# agent-harbor/agent-harbor repository.
#
# This script copies the right files from the private blocksense-network/agent-harbor
# repository into the public agent-harbor/agent-harbor repository (or its staging
# directory). It is designed to be run manually or from CI after changes are merged
# to main.
#
# Usage:
#   ./scripts/sync-to-public-repo.sh [--target <path>] [--dry-run]
#
# Options:
#   --target <path>   Path to the public repo clone (default: ./public-repo)
#   --dry-run         Show what would be copied without making changes
#   --generate-openapi  Regenerate the OpenAPI spec (requires ah binary)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

TARGET="${REPO_ROOT}/public-repo"
DRY_RUN=false
GENERATE_OPENAPI=false

while [[ $# -gt 0 ]]; do
  case "$1" in
  --target)
    TARGET="$2"
    shift 2
    ;;
  --dry-run)
    DRY_RUN=true
    shift
    ;;
  --generate-openapi)
    GENERATE_OPENAPI=true
    shift
    ;;
  *)
    echo "Unknown option: $1" >&2
    exit 1
    ;;
  esac
done

log() {
  echo "[sync] $*"
}

copy_dir() {
  local src="$1"
  local dst="$2"
  if $DRY_RUN; then
    log "DRY-RUN: would sync $src -> $dst"
  else
    log "Syncing $src -> $dst"
    mkdir -p "$dst"
    rsync -av --delete --exclude='.git' "$src/" "$dst/"
  fi
}

copy_file() {
  local src="$1"
  local dst="$2"
  if $DRY_RUN; then
    log "DRY-RUN: would copy $src -> $dst"
  else
    log "Copying $src -> $dst"
    mkdir -p "$(dirname "$dst")"
    cp "$src" "$dst"
  fi
}

# --- ah-lib ---
log "=== Syncing ah-lib ==="
copy_dir "$REPO_ROOT/ah-lib" "$TARGET/ah-lib"

# --- Documentation site ---
# Content (*.md/*.mdx, assets) is CC-BY-4.0; site harness code (*.ts/*.tsx/*.mjs) is
# Apache-2.0. Build artifacts and dependencies are excluded.
log "=== Syncing documentation site ==="
if $DRY_RUN; then
  log "DRY-RUN: would sync apps/docs.agent-harbor.com -> docs (excluding node_modules, .next)"
else
  log "Syncing apps/docs.agent-harbor.com -> docs"
  mkdir -p "$TARGET/docs"
  rsync -av --delete \
    --exclude='.git' \
    --exclude='node_modules' \
    --exclude='.next' \
    --exclude='next-env.d.ts' \
    "$REPO_ROOT/apps/docs.agent-harbor.com/" "$TARGET/docs/"
fi

# --- TypeScript REST client ---
log "=== Syncing TypeScript REST client ==="
# Copy source files, package.json, tsconfig — but not node_modules or dist
if $DRY_RUN; then
  log "DRY-RUN: would sync js-libs/rest-client -> packages/rest-client (excluding node_modules, dist)"
else
  log "Syncing js-libs/rest-client -> packages/rest-client"
  mkdir -p "$TARGET/packages/rest-client"
  rsync -av --delete \
    --exclude='node_modules' \
    --exclude='dist' \
    --exclude='.yarn' \
    "$REPO_ROOT/js-libs/rest-client/" "$TARGET/packages/rest-client/"
fi

# --- OpenAPI spec ---
log "=== Syncing OpenAPI spec ==="
if $GENERATE_OPENAPI; then
  if command -v ah &>/dev/null; then
    log "Generating OpenAPI spec with 'ah server --dump-openapi'"
    ah server --dump-openapi >"$TARGET/api/openapi.json"
  else
    log "WARNING: 'ah' binary not found, skipping OpenAPI generation"
    log "  Build the binary first or use a pre-generated spec"
  fi
else
  log "Skipping OpenAPI generation (use --generate-openapi to regenerate)"
  if [[ -f "$TARGET/api/openapi.json" ]]; then
    log "  Keeping existing $TARGET/api/openapi.json"
  else
    log "  WARNING: No OpenAPI spec found at $TARGET/api/openapi.json"
  fi
fi

# --- Static files (README, LICENSE, etc.) ---
# These are maintained directly in public-repo/ and are NOT overwritten by sync.
# Edit them in public-repo/ directly.
log "=== Static files ==="
for f in README.md LICENSE AGENTS.md CONTRIBUTING.md; do
  if [[ -f "$TARGET/$f" ]]; then
    log "  $f exists (not overwritten by sync)"
  else
    log "  WARNING: $TARGET/$f is missing"
  fi
done

log "=== Sync complete ==="
if $DRY_RUN; then
  log "(dry run — no files were modified)"
fi
