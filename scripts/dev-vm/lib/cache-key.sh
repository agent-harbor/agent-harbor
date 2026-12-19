#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Stage cache-key computation.
#
# Each stage hashes the bytes that drive its commands (file CONTENTS,
# not mtimes), so a `flake.lock` whose contents didn't change does not
# invalidate Stage 2 just because its mtime moved.
#
# Output: 12-character hex (first 12 of sha256). Long enough to avoid
# accidental collisions across a single operator's project history;
# short enough to keep snapshot names readable.

set -euo pipefail

REPO_ROOT="${REPO_ROOT:-$(git -C "${BASH_SOURCE[0]%/*}" rev-parse --show-toplevel 2>/dev/null || pwd)}"

# Hash a list of paths' contents (skipping anything missing).
_hash_files() {
  local paths=("$@") existing=()
  for p in "${paths[@]}"; do
    [[ -f "$p" ]] && existing+=("$p")
  done
  if [[ ${#existing[@]} -eq 0 ]]; then
    echo "MISSING"
    return
  fi
  cat "${existing[@]}" | shasum -a 256 | awk '{print $1}' | cut -c1-12
}

# Stage 1 inputs: per-machine toolchain
#   - operator's pinned signing identity SHA-1
#   - cachix substituters + public keys (from flake.nix nixConfig)
#   - macfuse-stubs storepath name
#   - The pinned Determinate Nix version (none — we always install
#     latest; that's intentional: bumping nix should invalidate Stage 1
#     anyway, and we don't pin it)
cache_key_stage1() {
  local cert_sha="${CODESIGN_IDENTITY:-}"
  local cachix_block
  cachix_block=$(grep -A 4 'nixConfig =' "$REPO_ROOT/flake.nix" 2>/dev/null |
    grep -E 'extra-substituters|extra-trusted-public-keys' || true)
  # The macfuse-stubs storepath name is stable in nixpkgs for a given
  # nixpkgs pin; we don't try to build it here — just include the
  # flake.lock entry that pins nixpkgs.
  local nixpkgs_lock
  nixpkgs_lock=$(python3 -c '
import json, sys
try:
    with open(sys.argv[1]) as f: lock = json.load(f)
    print(lock["nodes"]["nixpkgs"]["locked"]["narHash"])
except Exception:
    print("MISSING")
' "$REPO_ROOT/flake.lock" 2>/dev/null || echo MISSING)
  printf '%s|%s|%s' "$cert_sha" "$cachix_block" "$nixpkgs_lock" |
    shasum -a 256 | awk '{print $1}' | cut -c1-12
}

# Stage 2 inputs: per-project-revision project setup.
#   - flake.lock (drives nix develop's package set)
#   - devshell.nix
#   - Cargo.lock
#   - The Swift sources + entitlements that go into the FSKit extension
#   - The Justfile recipes that build/sign/deploy the FSKit extension
#   - scripts that start the snapshots daemon + create test filesystems
cache_key_stage2() {
  local justfile_relevant
  justfile_relevant=$(grep -nE '^(build-fskit|deploy-fskit|start-ah-fs|create-test-filesystems|build-rust-test-binaries)' "$REPO_ROOT/Justfile" 2>/dev/null |
    shasum -a 256 | awk '{print $1}')
  # SwiftPM `.build/` trees are skipped: they hold build output, including
  # Swift files SwiftPM generates (a test build writes a `runner.swift`), so
  # hashing them would make the key depend on what was last built locally.
  local swift_hash
  swift_hash=$(find "$REPO_ROOT/adapters/macos/xcode/AgentHarborFSKitExtension" \
    "$REPO_ROOT/apps/macos/AgentHarbor" \
    -name .build -prune -o \
    -type f \( -name '*.swift' -o -name '*.entitlements' -o -name '*.plist' \) -print 2>/dev/null |
    sort | xargs cat 2>/dev/null |
    shasum -a 256 | awk '{print $1}')
  local lock_hash
  lock_hash=$(_hash_files \
    "$REPO_ROOT/flake.lock" \
    "$REPO_ROOT/Cargo.lock" \
    "$REPO_ROOT/nix/devshell.nix" \
    "$REPO_ROOT/scripts/start-ah-fs-snapshots-daemon.sh" \
    "$REPO_ROOT/scripts/create-test-filesystems.sh")
  printf '%s|%s|%s' "$lock_hash" "$justfile_relevant" "$swift_hash" |
    shasum -a 256 | awk '{print $1}' | cut -c1-12
}

# Stage 3 inputs: commit + optional dirty source delta.
#   Clean mode keys by HEAD.
#   Dirty mode is only valid after ah-workspace-delta materialization;
#   the legacy helper hashes tracked diffs for cache naming only and
#   must not be used as a source-provisioning mechanism.
cache_key_stage3() {
  local mode="${1:-clean}" # "clean" or "dirty"
  local head_sha
  head_sha=$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null || echo "NOHEAD")
  if [[ "$mode" == "clean" ]]; then
    printf '%s' "$head_sha" | cut -c1-12
    return
  fi
  # Dirty: hash tracked diff + ls-files --others (untracked, not ignored)
  local diff_hash untracked_hash
  diff_hash=$(git -C "$REPO_ROOT" diff HEAD 2>/dev/null | shasum -a 256 | awk '{print $1}')
  untracked_hash=$(git -C "$REPO_ROOT" ls-files --others --exclude-standard 2>/dev/null |
    sort | xargs -I{} cat "{}" 2>/dev/null |
    shasum -a 256 | awk '{print $1}')
  printf '%s|%s|%s' "$head_sha" "$diff_hash" "$untracked_hash" |
    shasum -a 256 | awk '{print $1}' | cut -c1-12
}

# Convenience helpers used by prepare.sh
snapshot_name_stage1() { echo "ah-toolchain-$(cache_key_stage1)"; }
snapshot_name_stage2() { echo "ah-project-$(cache_key_stage2)"; }
snapshot_name_stage3() {
  local mode="${1:-clean}"
  echo "ah-startingpoint-${mode}-$(cache_key_stage3 "$mode")"
}
