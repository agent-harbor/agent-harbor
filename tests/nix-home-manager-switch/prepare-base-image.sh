#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
IMAGE_REPO=${AH_HM_SWITCH_IMAGE_REPO:-agent-harbor/hm-switch-base}
AH_BIN=${AH_HM_SWITCH_AH_BIN:-"$TARGET_ROOT/debug/ah"}
NIX=(nix-build --option experimental-features "nix-command flakes")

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

build_attr() {
  local attr=$1
  "${NIX[@]}" "$SCRIPT_DIR/packages.nix" \
    -A "$attr" \
    --arg repo "$REPO_ROOT" \
    --arg ahBinary "$AH_BIN" \
    --no-out-link
}

need docker
need ldd
need nix-build
need nix-store

test -x "$AH_BIN" || die "missing executable $AH_BIN; build it first with 'cargo build -p ah-cli --bin ah'"

fp=$(fingerprint)
image="$IMAGE_REPO:$fp"
seed_image="$IMAGE_REPO:seed"

printf 'Preparing Home Manager switch base image %s\n' "$image" >&2
version_n=$(build_attr versionN)
version_n_plus_one=$(build_attr versionNPlusOne)
home_manager=$(build_attr homeManager)
test_tools=$(build_attr testTools)
nixpkgs_path=$(build_attr nixpkgsSource)

docker build -f "$SCRIPT_DIR/Dockerfile.base" -t "$seed_image" "$SCRIPT_DIR" >&2

container=$(docker create "$seed_image" sleep infinity)
cleanup() {
  docker rm -f "$container" >/dev/null 2>&1 || true
}
trap cleanup EXIT

docker start "$container" >/dev/null

closure_file=$(mktemp)
trap 'rm -f "$closure_file"; cleanup' EXIT
nix-store -qR \
  "$version_n" \
  "$version_n_plus_one" \
  "$home_manager" \
  "$test_tools" \
  "$nixpkgs_path" \
  $(binary_runtime_store_paths) \
  >"$closure_file"
nix-store --export $(cat "$closure_file") | docker exec -i "$container" nix-store --import >/dev/null

docker commit \
  --change "LABEL org.agent-harbor.hm-switch.fingerprint=$fp" \
  --change "LABEL org.agent-harbor.hm-switch.version-n=$version_n" \
  --change "LABEL org.agent-harbor.hm-switch.version-n-plus-one=$version_n_plus_one" \
  --change "LABEL org.agent-harbor.hm-switch.test-tools=$test_tools" \
  --change "LABEL org.agent-harbor.hm-switch.home-manager=$home_manager" \
  --change "LABEL org.agent-harbor.hm-switch.nixpkgs-path=$nixpkgs_path" \
  --change "ENV AH_HM_SWITCH_FINGERPRINT=$fp" \
  --change "ENV AH_HM_SWITCH_VERSION_N=$version_n" \
  --change "ENV AH_HM_SWITCH_VERSION_N_PLUS_ONE=$version_n_plus_one" \
  --change "ENV AH_HM_SWITCH_TEST_TOOLS=$test_tools" \
  --change "ENV AH_HM_SWITCH_HOME_MANAGER=$home_manager" \
  --change "ENV AH_HM_SWITCH_NIXPKGS_PATH=$nixpkgs_path" \
  "$container" "$image" >/dev/null

docker tag "$image" "$IMAGE_REPO:latest" >/dev/null

printf 'Prepared %s\n' "$image"
printf 'version N: %s\n' "$version_n"
printf 'version N+1: %s\n' "$version_n_plus_one"
