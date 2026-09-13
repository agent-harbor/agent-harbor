#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

VERSION_N=${AH_PORTABLE_TARBALL_VERSION_N:-0.0.200}
VERSION_N_PLUS_ONE=${AH_PORTABLE_TARBALL_VERSION_N_PLUS_ONE:-0.0.201}
DISTRO=${AH_PORTABLE_TARBALL_DISTRO:-ubuntu:24.04}

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/portable-linux-tarball-upgrade/$run_id"
mkdir -p "$EVIDENCE_DIR"

HOST_LOG="$EVIDENCE_DIR/host.log"
PORTABLE_LOG="$EVIDENCE_DIR/build-portable-binaries.log"
TARBALL_LOG="$EVIDENCE_DIR/tarballs.log"
DOCKER_LOG="$EVIDENCE_DIR/docker.log"
LAUNCHER_CONTRACT_LOG="$EVIDENCE_DIR/launcher-contract.log"

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf 'portable_linux_tarball_upgrade_preserves_live_sessions failed\n' >&2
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

host_arch_to_portable_arch() {
  case "$(uname -m)" in
  x86_64)
    printf 'x86_64-linux\n'
    ;;
  *)
    printf 'unsupported host architecture for portable tarball proof: %s\n' "$(uname -m)" >&2
    exit 1
    ;;
  esac
}

collect_portable_binaries() {
  local template_dir=$1
  mkdir -p "$template_dir/bin" "$template_dir/share/agent-harbor"

  {
    printf 'building portable Nix outputs once for both tarball versions\n'
    ah_portable=$(nix build "$REPO_ROOT#ah-portable" --print-out-paths --no-link)
    daemon_portable=$(nix build "$REPO_ROOT#ah-fs-snapshots-daemon-portable" --print-out-paths --no-link)
    agentharborfs_portable=$(nix build "$REPO_ROOT#agentharborfs-fuse-portable" --print-out-paths --no-link)
    llm_api_proxy_portable=$(nix build "$REPO_ROOT#llm-api-proxy-portable" --print-out-paths --no-link)

    cp "$ah_portable/bin/ah" "$template_dir/bin/"
    cp "$daemon_portable/bin/ah-fs-snapshots-daemon" "$template_dir/bin/"
    cp "$agentharborfs_portable/bin/agentharborfs-fuse" "$template_dir/bin/"
    cp "$llm_api_proxy_portable/bin/llm-api-proxy" "$template_dir/bin/"
    if [ -d "$REPO_ROOT/ah-lib" ]; then
      cp -R "$REPO_ROOT/ah-lib" "$template_dir/share/agent-harbor/"
    fi
    chmod 0755 "$template_dir/bin/"*
    ls -lh "$template_dir/bin"
  } >"$PORTABLE_LOG" 2>&1
}

assemble_tarball() {
  local template_dir=$1
  local version=$2
  local arch=$3
  local payloads_dir=$4
  local tarballs_dir=$5
  local root_name="agent-harbor-portable-$version-$arch"
  local root_dir="$payloads_dir/$root_name"

  mkdir -p "$payloads_dir" "$tarballs_dir"
  cp -a "$template_dir" "$root_dir"
  printf '%s\n' "$version" >"$root_dir/VERSION"
  chmod -R a-w "$root_dir"
  tar -C "$payloads_dir" -czf "$tarballs_dir/$root_name.tar.gz" "$root_name"
  tar -tzf "$tarballs_dir/$root_name.tar.gz" >"$EVIDENCE_DIR/$root_name.contents.txt"
  printf '%s %s bytes\n' "$tarballs_dir/$root_name.tar.gz" "$(wc -c <"$tarballs_dir/$root_name.tar.gz")" >>"$TARBALL_LOG"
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
  ln -s "$REPO_ROOT/packaging/portable/ah-launcher" "$stable/ah"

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
  grep -q "AH_RUNTIME_ROOT_CHANNEL=portable-linux" "$LAUNCHER_CONTRACT_LOG"
}

main() {
  : >"$HOST_LOG"
  : >"$TARBALL_LOG"
  log "repo_root=$REPO_ROOT"
  log "evidence_dir=$EVIDENCE_DIR"
  log "distro=$DISTRO"
  log "version_n=$VERSION_N"
  log "version_n_plus_one=$VERSION_N_PLUS_ONE"

  need docker
  need nix
  need tar

  if ! docker info >>"$HOST_LOG" 2>&1; then
    log "Docker is required for this target and is not available or not running."
    exit 1
  fi

  local arch template_dir payloads_dir tarballs_dir
  arch=$(host_arch_to_portable_arch)
  log "portable_arch=$arch"

  template_dir="$EVIDENCE_DIR/template"
  payloads_dir="$EVIDENCE_DIR/payloads"
  tarballs_dir="$EVIDENCE_DIR/tarballs"

  verify_launcher_contract
  collect_portable_binaries "$template_dir"
  assemble_tarball "$template_dir" "$VERSION_N" "$arch" "$payloads_dir" "$tarballs_dir"
  assemble_tarball "$template_dir" "$VERSION_N_PLUS_ONE" "$arch" "$payloads_dir" "$tarballs_dir"
  find "$tarballs_dir" -name '*.tar.gz' -type f -printf '%p %s bytes\n' | sort >"$EVIDENCE_DIR/tarballs.txt"

  docker run --rm \
    --volume "$tarballs_dir:/tarballs:ro" \
    --volume "$SCRIPT_DIR/guest-portable-tarball-upgrade-driver.sh:/guest-driver.sh:ro" \
    --volume "$REPO_ROOT/packaging/portable/ah-launcher:/launcher/ah-launcher:ro" \
    --volume "$EVIDENCE_DIR:/evidence" \
    --env "AH_PORTABLE_TARBALL_VERSION_N=$VERSION_N" \
    --env "AH_PORTABLE_TARBALL_VERSION_N_PLUS_ONE=$VERSION_N_PLUS_ONE" \
    "$DISTRO" \
    /guest-driver.sh \
    >"$DOCKER_LOG" 2>&1

  trap - EXIT
  printf 'portable_linux_tarball_upgrade_preserves_live_sessions passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
