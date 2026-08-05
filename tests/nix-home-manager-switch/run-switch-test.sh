#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
IMAGE_REPO=${AH_HM_SWITCH_IMAGE_REPO:-agent-harbor/hm-switch-base}
AH_BIN=${AH_HM_SWITCH_AH_BIN:-"$TARGET_ROOT/debug/ah"}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || die "missing required command '$1'"
}

hash_stream() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum | awk '{print $1}'
  else
    shasum -a 256 | awk '{print $1}'
  fi
}

hash_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1"
  else
    shasum -a 256 "$1"
  fi
}

binary_runtime_store_paths() {
  ldd "$AH_BIN" |
    tr '[:space:]' '\n' |
    sed -n 's#^\(/nix/store/[^/]*\).*#\1#p' |
    sort -u
}

fingerprint() {
  {
    printf 'head %s\n' "$(git -C "$REPO_ROOT" rev-parse HEAD)"
    for file in \
      "$SCRIPT_DIR/Dockerfile.base" \
      "$SCRIPT_DIR/packages.nix" \
      "$SCRIPT_DIR/guest-driver.sh" \
      "$SCRIPT_DIR/run-switch-test.sh" \
      "$SCRIPT_DIR/prepare-base-image.sh" \
      "$REPO_ROOT/nix/home-manager-module.nix" \
      "$REPO_ROOT/nix/lib/agent-harbor-wrapper.nix" \
      "$REPO_ROOT/nix/packages.nix" \
      "$REPO_ROOT/flake.lock" \
      "$AH_BIN"; do
      test -f "$file" || die "fingerprint input is missing: $file"
      hash_file "$file"
    done
    binary_runtime_store_paths | sed 's/^/ah-runtime-store-path /'
  } | hash_stream
}

label() {
  local image=$1
  local name=$2
  docker image inspect "$image" --format "{{ index .Config.Labels \"$name\" }}"
}

need docker
need ldd
test -x "$AH_BIN" || die "missing executable $AH_BIN; build it first with 'cargo build -p ah-cli --bin ah'"

fp=$(fingerprint)
image="$IMAGE_REPO:$fp"

if ! docker image inspect "$image" >/dev/null 2>&1; then
  die "prepared image '$image' is missing or stale; run '$SCRIPT_DIR/prepare-base-image.sh'"
fi

image_fp=$(label "$image" "org.agent-harbor.hm-switch.fingerprint")
test "$image_fp" = "$fp" || die "prepared image '$image' is stale; run '$SCRIPT_DIR/prepare-base-image.sh'"

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
evidence_dir="$REPO_ROOT/target/test-logs/nix-home-manager-switch/$run_id"
mkdir -p "$evidence_dir"

log="$evidence_dir/docker.log"
container_name="ah-hm-switch-$run_id"

if docker run --rm \
  --name "$container_name" \
  --volume "$REPO_ROOT:/workspace:ro" \
  --volume "$evidence_dir:/evidence" \
  "$image" \
  /workspace/tests/nix-home-manager-switch/guest-driver.sh \
  >"$log" 2>&1; then
  printf 'container_nix_home_manager_switch_preserves_live_sessions passed\n'
  printf 'evidence: %s\n' "$evidence_dir"
else
  status=$?
  size=$(wc -c <"$log" 2>/dev/null || printf 0)
  printf 'container_nix_home_manager_switch_preserves_live_sessions failed\n' >&2
  printf 'log: %s (%s bytes)\n' "$log" "$size" >&2
  exit "$status"
fi
