#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

VERSION_N=${AH_APPIMAGE_POST_TAKEOVER_ROLLBACK_VERSION_N:-0.0.320}
VERSION_N_PLUS_ONE=${AH_APPIMAGE_POST_TAKEOVER_ROLLBACK_VERSION_N_PLUS_ONE:-0.0.321}
DISTRO=${AH_APPIMAGE_POST_TAKEOVER_ROLLBACK_DISTRO:-ubuntu:24.04}

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/appimage-linux-post-takeover-rollback-upgrade/$run_id"
mkdir -p "$EVIDENCE_DIR"

HOST_LOG="$EVIDENCE_DIR/host.log"
APPIMAGE_LOG="$EVIDENCE_DIR/appimage-build.log"
ROOTS_LOG="$EVIDENCE_DIR/appimage-roots.log"
DOCKER_LOG="$EVIDENCE_DIR/docker.log"
LAUNCHER_CONTRACT_LOG="$EVIDENCE_DIR/launcher-contract.log"

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf 'appimage_linux_post_takeover_rollback_upgrade_restores_previous_daemon failed\n' >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  find "$EVIDENCE_DIR" -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
}
trap failure_report EXIT

log() {
  printf '%s\n' "$*" >>"$HOST_LOG"
}

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    log "missing required command: $1"
    exit 1
  fi
}

host_arch_to_appimage_arch() {
  case "$(uname -m)" in
  x86_64)
    printf 'x86_64-linux\n'
    ;;
  *)
    printf 'unsupported host architecture for AppImage proof: %s\n' "$(uname -m)" >&2
    exit 1
    ;;
  esac
}

resolve_appimage() {
  local result_link="$EVIDENCE_DIR/result-appimage"

  if [ -n "${AH_APPIMAGE_PATH:-}" ]; then
    if [ ! -f "$AH_APPIMAGE_PATH" ]; then
      printf 'AH_APPIMAGE_PATH does not name a file: %s\n' "$AH_APPIMAGE_PATH" >&2
      exit 1
    fi
    appimage_abs="$(readlink -f "$AH_APPIMAGE_PATH")"
    {
      printf 'using AH_APPIMAGE_PATH override\n'
      printf 'appimage=%s\n' "$appimage_abs"
      ls -lh "$appimage_abs"
    } >"$APPIMAGE_LOG" 2>&1
  else
    rm -rf "$result_link"
    {
      printf 'building AppImage with repo-pinned Nix bundler\n'
      cd "$REPO_ROOT"
      nix --option fallback true bundle --bundler .#toAppImageNS .#agent-harbor -o "$result_link"
      appimage_abs="$(readlink -f "$result_link")"
      printf 'appimage=%s\n' "$appimage_abs"
      ls -lh "$appimage_abs"
      "$result_link" --version
    } >"$APPIMAGE_LOG" 2>&1
  fi

  if [ ! -x "$appimage_abs" ]; then
    printf 'AppImage is not executable: %s\n' "$appimage_abs" >&2
    exit 1
  fi

  printf '%s\n' "$appimage_abs"
}

write_appimage_root_wrapper() {
  local wrapper=$1
  cat >"$wrapper" <<'WRAPPER'
#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd -P)
appimage="$root/AppImage"
if [ ! -x "$appimage" ]; then
  printf 'agent-harbor AppImage root wrapper: missing executable AppImage at %s\n' "$appimage" >&2
  exit 127
fi
exec "$appimage" "$@"
WRAPPER
  chmod 0755 "$wrapper"
}

assemble_appimage_root() {
  local version=$1
  local arch=$2
  local roots_dir=$3
  local root_name="agent-harbor-appimage-$version-$arch"
  local root_dir="$roots_dir/$root_name"

  mkdir -p "$root_dir/bin"
  ln -s /appimage/agent-harbor.AppImage "$root_dir/AppImage"
  write_appimage_root_wrapper "$root_dir/bin/ah"
  printf '%s\n' "$version" >"$root_dir/VERSION"
  chmod -R a-w "$root_dir"
  find "$root_dir" -maxdepth 3 -mindepth 1 -printf '%M %p -> %l\n' | sort >>"$ROOTS_LOG"
}

verify_launcher_contract() {
  local root="$EVIDENCE_DIR/launcher-contract"
  local state="$root/state"
  local store="$state/agent-harbor/activation-store"
  local payload="$root/payload"
  local stable="$root/bin"
  mkdir -p "$store" "$payload/bin" "$stable"

  cat >"$payload/bin/ah" <<'PROBE'
#!/bin/sh
printf 'AH_ACTIVATION_STORE=%s\n' "$AH_ACTIVATION_STORE"
printf 'AH_RUNTIME_ROOT=%s\n' "$AH_RUNTIME_ROOT"
printf 'AH_RUNTIME_ROOT_CHANNEL=%s\n' "$AH_RUNTIME_ROOT_CHANNEL"
printf 'AH_RUNTIME_VERSION=%s\n' "$AH_RUNTIME_VERSION"
printf 'AH_DAEMON_PAYLOAD_VERSION=%s\n' "$AH_DAEMON_PAYLOAD_VERSION"
printf 'AH_RUNNER_VERSION=%s\n' "$AH_RUNNER_VERSION"
PROBE
  chmod 0755 "$payload/bin/ah"
  ln -s "$REPO_ROOT/packaging/appimage/ah-launcher" "$stable/ah"

  printf '{"root":"%s"}\n' "$payload" >"$store/current.json"
  env -u AH_ACTIVATION_STORE XDG_STATE_HOME="$state" AH_RUNTIME_ROOT_CHANNEL=custom-channel \
    "$stable/ah" >"$LAUNCHER_CONTRACT_LOG" 2>&1
  grep -q "AH_ACTIVATION_STORE=$store" "$LAUNCHER_CONTRACT_LOG"
  grep -q "AH_RUNTIME_ROOT=$payload" "$LAUNCHER_CONTRACT_LOG"
  grep -q "AH_RUNTIME_ROOT_CHANNEL=custom-channel" "$LAUNCHER_CONTRACT_LOG"
  grep -q "AH_RUNTIME_VERSION=payload" "$LAUNCHER_CONTRACT_LOG"

  rm "$store/current.json"
  ln -s "$payload" "$store/current"
  env -u AH_ACTIVATION_STORE -u AH_RUNTIME_ROOT_CHANNEL XDG_STATE_HOME="$state" \
    "$stable/ah" >>"$LAUNCHER_CONTRACT_LOG" 2>&1
  grep -q "AH_RUNTIME_ROOT_CHANNEL=appimage" "$LAUNCHER_CONTRACT_LOG"
}

main() {
  : >"$HOST_LOG"
  : >"$ROOTS_LOG"
  log "repo_root=$REPO_ROOT"
  log "evidence_dir=$EVIDENCE_DIR"
  log "distro=$DISTRO"
  log "version_n=$VERSION_N"
  log "version_n_plus_one=$VERSION_N_PLUS_ONE"

  need docker
  need nix
  need readlink

  if ! docker info >>"$HOST_LOG" 2>&1; then
    log "Docker is required for this target and is not available or not running."
    exit 1
  fi

  local arch appimage_abs roots_dir
  arch=$(host_arch_to_appimage_arch)
  log "appimage_arch=$arch"

  verify_launcher_contract
  appimage_abs=$(resolve_appimage)
  log "appimage=$appimage_abs"

  roots_dir="$EVIDENCE_DIR/appimage-roots"
  mkdir -p "$roots_dir"
  assemble_appimage_root "$VERSION_N" "$arch" "$roots_dir"
  assemble_appimage_root "$VERSION_N_PLUS_ONE" "$arch" "$roots_dir"
  find "$roots_dir" -maxdepth 4 -mindepth 1 -printf '%M %p -> %l\n' | sort >"$EVIDENCE_DIR/appimage-roots.tree"

  docker run --rm \
    --privileged \
    --volume "$appimage_abs:/appimage/agent-harbor.AppImage:ro" \
    --volume "$roots_dir:/appimage-roots:ro" \
    --volume "$SCRIPT_DIR/guest-appimage-post-takeover-rollback-upgrade-driver.sh:/guest-driver.sh:ro" \
    --volume "$REPO_ROOT/packaging/appimage/ah-launcher:/launcher/ah-launcher:ro" \
    --volume "$EVIDENCE_DIR:/evidence" \
    --env "AH_APPIMAGE_POST_TAKEOVER_ROLLBACK_VERSION_N=$VERSION_N" \
    --env "AH_APPIMAGE_POST_TAKEOVER_ROLLBACK_VERSION_N_PLUS_ONE=$VERSION_N_PLUS_ONE" \
    "$DISTRO" \
    /guest-driver.sh \
    >"$DOCKER_LOG" 2>&1

  trap - EXIT
  printf 'appimage_linux_post_takeover_rollback_upgrade_restores_previous_daemon passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
