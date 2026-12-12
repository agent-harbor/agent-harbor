#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# t_hub_pg_backup_restore (FHA-M6, Durable-HA M20): run the NixOS VM test
# nix/nixos-modules/tests/ah-hub-pg-backup-restore-test.nix against the
# locally built `ah`, so the hub database modules, the restore barrier the
# binary raises and the hub that obeys it are tested together without a full
# Nix build of the package. The flake check `ah-hub-pg-backup-restore-test`
# runs the same test against the packaged `ah`. Modelled on
# tests/nix-nixos-fleet-hub/run-fleet-hub-test.sh.

# Usage: run-hub-pg-backup-restore-test.sh
#   AH_NIXOS_HUB_PG_BACKUP_RESTORE_AH_BIN overrides the binary
#   (default: $CARGO_TARGET_DIR/debug/ah, or target/debug/ah).
# Evidence (the nix-build log and the result link) always goes under
# $REPO_ROOT/target/test-logs/nix-nixos-hub-pg-backup-restore/, whatever
# CARGO_TARGET_DIR says: it belongs to the checkout, not to a shared cargo
# target, as with the fleet-hub runner.

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
AH_BIN=${AH_NIXOS_HUB_PG_BACKUP_RESTORE_AH_BIN:-"$TARGET_ROOT/debug/ah"}
TEST_NIX=ah-hub-pg-backup-restore-test.nix
TEST_LABEL=t_hub_pg_backup_restore
NIX_BUILD=(nix-build --option experimental-features "nix-command flakes")

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || die "missing required command '$1'"
}

# The Nix store paths `ah` loads shared libraries from; the test package puts
# them on LD_LIBRARY_PATH so they become part of the VM closure.
binary_runtime_store_paths() {
  ldd "$AH_BIN" |
    tr '[:space:]' '\n' |
    sed -n 's#^\(/nix/store/[^/]*\).*#\1#p' |
    sort -u
}

need nix-build
need ldd
test -x "$AH_BIN" || die "missing executable $AH_BIN; build it first with 'cargo build -p ah-cli --bin ah'"

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
evidence_dir="$REPO_ROOT/target/test-logs/nix-nixos-hub-pg-backup-restore/$run_id"
mkdir -p "$evidence_dir"

log="$evidence_dir/nix-build.log"
out_link="$evidence_dir/result"
runtime_library_path_arg="[ $(binary_runtime_store_paths | tr '\n' ' ') ]"

if "${NIX_BUILD[@]}" \
  "$REPO_ROOT/nix/nixos-modules/tests/$TEST_NIX" \
  --arg repo "$REPO_ROOT" \
  --arg ahBinary "$AH_BIN" \
  --arg runtimeLibraryPath "$runtime_library_path_arg" \
  --out-link "$out_link" \
  >"$log" 2>&1; then
  printf '%s passed\n' "$TEST_LABEL"
  printf 'log: %s\n' "$log"
else
  status=$?
  size=$(wc -c <"$log" 2>/dev/null || printf 0)
  printf '%s failed\n' "$TEST_LABEL" >&2
  printf 'log: %s (%s bytes)\n' "$log" "$size" >&2
  exit "$status"
fi
