#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Self-Hosted-Fleet M3: run the NixOS fleet-hub VM test
# (nix/nixos-modules/tests/ah-fleet-hub-test.nix) against the locally built
# `ah`, so the modules and the binary under review are tested together without
# a full Nix build of the package. The flake check `ah-fleet-hub-test` runs the
# same test against the packaged `ah`.

# Usage: run-fleet-hub-test.sh [enrollment|volume|proxy-address|appliance]
#   enrollment (default)  ah-fleet-hub-test.nix: hub + declarative enrollment
#   volume                ah-fleet-hub-volume-test.nix: the appliance mode on a
#                         separate data volume (One-Click-Cloud-Launchers M1)
#   proxy-address         ah-fleet-hub-proxy-address-test.nix: the address the
#                         hub's own nginx connects from
#   appliance             ah-oss-hub-appliance-boot-test.nix: boots the OSS Hub
#                         appliance configuration on a launcher's cloud-init
#                         document and a blank data volume (M6)

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
AH_BIN=${AH_NIXOS_FLEET_HUB_AH_BIN:-"$TARGET_ROOT/debug/ah"}
case "${1:-enrollment}" in
enrollment)
  TEST_NIX=ah-fleet-hub-test.nix
  TEST_LABEL=nixos_test_fleet_hub_declarative_enrollment
  ;;
volume)
  TEST_NIX=ah-fleet-hub-volume-test.nix
  TEST_LABEL=nixos_test_fleet_hub_appliance_volume
  ;;
proxy-address)
  TEST_NIX=ah-fleet-hub-proxy-address-test.nix
  TEST_LABEL=nixos_test_fleet_hub_proxy_address
  ;;
appliance)
  TEST_NIX=ah-oss-hub-appliance-boot-test.nix
  TEST_LABEL=nixos_test_oss_hub_appliance_boot
  ;;
*)
  printf 'usage: %s [enrollment|volume|proxy-address|appliance]\n' "$0" >&2
  exit 2
  ;;
esac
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
evidence_dir="$REPO_ROOT/target/test-logs/nix-nixos-fleet-hub/$run_id"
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
