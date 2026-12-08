#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
AH_BIN=${AH_NIXOS_SWITCH_AH_BIN:-"$TARGET_ROOT/debug/ah"}
NIX_BUILD=(nix-build --option experimental-features "nix-command flakes")

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || die "missing required command '$1'"
}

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
evidence_dir="$REPO_ROOT/target/test-logs/nix-nixos-failed-handover/$run_id"
mkdir -p "$evidence_dir"

log="$evidence_dir/nix-build.log"
out_link="$evidence_dir/result"
runtime_library_path_arg="[ $(binary_runtime_store_paths | tr '\n' ' ') ]"

if "${NIX_BUILD[@]}" \
  "$REPO_ROOT/nix/nixos-modules/tests/ah-user-daemon-failed-handover-test.nix" \
  --arg repo "$REPO_ROOT" \
  --arg ahBinary "$AH_BIN" \
  --arg runtimeLibraryPath "$runtime_library_path_arg" \
  --out-link "$out_link" \
  >"$log" 2>&1; then
  printf 'failed_handover_is_recovered_or_reported passed\n'
  printf 'evidence: %s\n' "$evidence_dir"
  printf 'nix output: %s\n' "$out_link"
else
  status=$?
  size=$(wc -c <"$log" 2>/dev/null || printf 0)
  printf 'failed_handover_is_recovered_or_reported failed\n' >&2
  printf 'log: %s (%s bytes)\n' "$log" "$size" >&2
  if [ -e "$out_link/agent-harbor-failed-handover-proof" ]; then
    printf 'partial evidence: %s/agent-harbor-failed-handover-proof\n' "$out_link" >&2
  fi
  exit "$status"
fi
