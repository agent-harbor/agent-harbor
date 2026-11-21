#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

VERSION_N=${AH_PACMAN_AI_TOOLS_ROLLBACK_UPGRADE_VERSION_N:-0.0.240}
VERSION_N_PLUS_ONE=${AH_PACMAN_AI_TOOLS_ROLLBACK_UPGRADE_VERSION_N_PLUS_ONE:-0.0.241}
DISTRO=${AH_PACMAN_AI_TOOLS_ROLLBACK_UPGRADE_DISTRO:-archlinux:latest}
FAULT_MODE=${AH_PACMAN_AI_TOOLS_ROLLBACK_UPGRADE_FAULT_MODE:-before-adoption}
DEFAULT_EVIDENCE_NAMESPACE=native-linux-pacman-ai-tools-rollback-upgrade
EVIDENCE_NAMESPACE=${AH_PACMAN_AI_TOOLS_ROLLBACK_UPGRADE_EVIDENCE_NAMESPACE:-$DEFAULT_EVIDENCE_NAMESPACE}

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
# source-contract: target/test-logs/native-linux-pacman-ai-tools-rollback-upgrade/$run_id
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/$EVIDENCE_NAMESPACE/$run_id"
mkdir -p "$EVIDENCE_DIR"

HOST_LOG="$EVIDENCE_DIR/host.log"
PORTABLE_LOG="$EVIDENCE_DIR/build-portable-binaries.log"
DOCKER_LOG="$EVIDENCE_DIR/docker.log"

proof_label() {
  case "$FAULT_MODE" in
  before-adoption)
    printf 'container_native_linux_pacman_ai_tools_rollback_upgrade_preserves_installed_version\n'
    ;;
  after-successor-before-publication)
    printf 'container_native_linux_pacman_ai_tools_post_takeover_rollback_upgrade_restores_previous_daemon\n'
    ;;
  *)
    printf 'container_native_linux_pacman_ai_tools_rollback_upgrade_unknown_fault_mode\n'
    ;;
  esac
}

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf '%s failed\n' "$(proof_label)" >&2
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

host_arch_to_nfpm_arch() {
  case "$(uname -m)" in
  x86_64)
    printf 'amd64\n'
    ;;
  *)
    printf 'unsupported host architecture for Arch/Pacman AI-tools rollback proof: %s\n' "$(uname -m)" >&2
    exit 1
    ;;
  esac
}

expand_nfpm_config() {
  local package=$1
  local version=$2
  local staging_dir=$3
  local expanded_config=$4
  local arch=$5

  sed -e "s|\${VERSION}|${version}|g" \
    -e "s|\${ARCH}|${arch}|g" \
    -e "s|\${BINDIR}|${staging_dir}/bin|g" \
    -e "s|\${LIBDIR}|${staging_dir}/lib|g" \
    -e "s|\${SCRIPTS_DIR}|${REPO_ROOT}/packaging/nfpm/scripts|g" \
    -e "s|\${LAUNCHER_DIR}|${REPO_ROOT}/packaging/nfpm/launchers|g" \
    -e "s|\${SYSTEMD_DIR}|${REPO_ROOT}/packaging/systemd|g" \
    -e "s|\${POLKIT_DIR}|${REPO_ROOT}/packaging/linux/polkit|g" \
    -e "s|\${OPENRC_DIR}|${REPO_ROOT}/packaging/openrc|g" \
    -e "s|\${AHLIB_DIR}|${REPO_ROOT}/ah-lib|g" \
    -e "s|\${ELECTRON_DIR}|${REPO_ROOT}/electron-app/release|g" \
    -e "s|\${DESKTOP_DIR}|${REPO_ROOT}/packaging/nfpm/desktop|g" \
    "$REPO_ROOT/packaging/nfpm/${package}.yaml" >"$expanded_config"
}

build_package() {
  local package=$1
  local version=$2
  local staging_dir=$3
  local output_dir=$4
  local arch=$5
  local log_file="$EVIDENCE_DIR/build-${package}-${version}.log"
  local expanded_config="$EVIDENCE_DIR/${package}-${version}.nfpm.yaml"

  expand_nfpm_config "$package" "$version" "$staging_dir" "$expanded_config" "$arch"
  nfpm package \
    --config "$expanded_config" \
    --packager archlinux \
    --target "$output_dir" \
    >"$log_file" 2>&1

  find "$output_dir" -name "${package}-${version}-*.pkg.tar.zst" -type f -print -quit |
    grep -q . || {
    printf 'nfpm did not produce %s version %s in %s\n' "$package" "$version" "$output_dir" >>"$log_file"
    exit 1
  }
}

build_pacman_env_probe_package() {
  local output_dir=$1
  local arch=$2
  local probe_root="$EVIDENCE_DIR/pacman-env-probe"
  local log_file="$EVIDENCE_DIR/build-pacman-env-probe.log"
  local version

  mkdir -p "$probe_root/scripts" "$probe_root/payload" "$output_dir"
  printf 'pacman env probe\n' >"$probe_root/payload/probe.txt"
  cat >"$probe_root/scripts/postinstall.sh" <<'EOF'
#!/bin/sh
set -eu
env | sort >/pacman-scriptlet-env-probe-install.env
printf '%s\n' "AH_DAEMON_UPGRADE_FAULT=${AH_DAEMON_UPGRADE_FAULT-unset}" \
  "AH_DAEMON_ACTIVATION_FAULT=${AH_DAEMON_ACTIVATION_FAULT-unset}" \
  >/pacman-scriptlet-env-probe-install.fault
EOF
  chmod +x "$probe_root/scripts/postinstall.sh"

  cat >"$probe_root/scripts/postupgrade.sh" <<'EOF'
#!/bin/sh
set -eu
env | sort >/pacman-scriptlet-env-probe-upgrade.env
printf '%s\n' "AH_DAEMON_UPGRADE_FAULT=${AH_DAEMON_UPGRADE_FAULT-unset}" \
  "AH_DAEMON_ACTIVATION_FAULT=${AH_DAEMON_ACTIVATION_FAULT-unset}" \
  >/pacman-scriptlet-env-probe-upgrade.fault
EOF
  chmod +x "$probe_root/scripts/postupgrade.sh"

  for version in 0.0.1 0.0.2; do
    cat >"$probe_root/nfpm-${version}.yaml" <<EOF
name: ah-pacman-env-probe
arch: $arch
version: $version
release: 1
maintainer: 'Schelling Point Labs <support@schellingpoint.ai>'
description: Pacman maintainer-script environment probe
license: AGPL-3.0-only
contents:
  - src: $probe_root/payload/probe.txt
    dst: /usr/share/ah-pacman-env-probe/probe.txt
scripts:
  postinstall: $probe_root/scripts/postinstall.sh
archlinux:
  scripts:
    postupgrade: $probe_root/scripts/postupgrade.sh
EOF

    nfpm package \
      --config "$probe_root/nfpm-${version}.yaml" \
      --packager archlinux \
      --target "$output_dir" \
      >>"$log_file" 2>&1
  done

  find "$output_dir" -name 'ah-pacman-env-probe-0.0.1-*.pkg.tar.zst' -type f -print -quit |
    grep -q . || {
    printf 'nfpm did not produce the Pacman environment probe package version 0.0.1 in %s\n' "$output_dir" >>"$log_file"
    exit 1
  }
  find "$output_dir" -name 'ah-pacman-env-probe-0.0.2-*.pkg.tar.zst' -type f -print -quit |
    grep -q . || {
    printf 'nfpm did not produce the Pacman environment probe package version 0.0.2 in %s\n' "$output_dir" >>"$log_file"
    exit 1
  }
}

collect_core_portable_binaries() {
  local staging_dir=$1
  mkdir -p "$staging_dir/bin" "$staging_dir/lib"

  {
    printf 'building portable Nix outputs once for both Pacman AI-tools rollback versions\n'
    ah_portable=$(nix build "$REPO_ROOT#ah-portable" --print-out-paths --no-link)
    daemon_portable=$(nix build "$REPO_ROOT#ah-fs-snapshots-daemon-portable" --print-out-paths --no-link)
    agentharborfs_portable=$(nix build "$REPO_ROOT#agentharborfs-fuse-portable" --print-out-paths --no-link)
    llm_api_proxy_portable=$(nix build "$REPO_ROOT#llm-api-proxy-portable" --print-out-paths --no-link)

    cp "$ah_portable/bin/ah" "$staging_dir/bin/"
    cp "$daemon_portable/bin/ah-fs-snapshots-daemon" "$staging_dir/bin/"
    cp "$agentharborfs_portable/bin/agentharborfs-fuse" "$staging_dir/bin/"
    cp "$llm_api_proxy_portable/bin/llm-api-proxy" "$staging_dir/bin/"
    ls -lh "$staging_dir/bin"
  } >"$PORTABLE_LOG" 2>&1
}

write_ai_tool_payload() {
  local path=$1
  local tool=$2
  local version=$3

  mkdir -p "$(dirname "$path")"
  sed -e "s|@TOOL@|${tool}|g" -e "s|@VERSION@|${version}|g" >"$path" <<'EOF'
#!/bin/sh
set -eu
tool="@TOOL@"
version="@VERSION@"

emit_metadata() {
  printf 'tool=%s\n' "$tool"
  printf 'version=%s\n' "$version"
  printf 'pid=%s\n' "$$"
  printf 'argv0=%s\n' "$0"
  printf 'runtime_root=%s\n' "${AH_RUNTIME_ROOT:-}"
  printf 'activation_store=%s\n' "${AH_ACTIVATION_STORE:-}"
}

case "${1:-}" in
--hold)
  ready_file=$2
  stop_file=$3
  emit_metadata >"$ready_file"
  while [ ! -f "$stop_file" ]; do
    sleep 1
  done
  ;;
*)
  emit_metadata
  ;;
esac
EOF
  chmod 0755 "$path"
}

create_ai_tools_payloads() {
  local staging_dir=$1
  local version=$2

  mkdir -p "$staging_dir/bin" "$staging_dir/lib/claude-code-acp"
  for tool in codex codex-acp claude-code-acp; do
    write_ai_tool_payload "$staging_dir/bin/$tool" "$tool" "$version"
  done
  printf 'claude-code-acp deterministic test payload for %s\n' "$version" \
    >"$staging_dir/lib/claude-code-acp/package-marker.txt"
}

main() {
  case "$FAULT_MODE" in
  before-adoption | after-successor-before-publication) ;;
  *)
    printf 'unsupported Pacman AI-tools rollback fault mode: %s\n' "$FAULT_MODE" >&2
    exit 1
    ;;
  esac

  : >"$HOST_LOG"
  log "repo_root=$REPO_ROOT"
  log "evidence_dir=$EVIDENCE_DIR"
  log "evidence_namespace=$EVIDENCE_NAMESPACE"
  log "distro=$DISTRO"
  log "version_n=$VERSION_N"
  log "version_n_plus_one=$VERSION_N_PLUS_ONE"
  log "fault_mode=$FAULT_MODE"

  need docker
  need nfpm
  need nix

  if ! docker info >>"$HOST_LOG" 2>&1; then
    log "Docker is required for this target and is not available or not running."
    exit 1
  fi

  local arch
  arch=$(host_arch_to_nfpm_arch)
  log "nfpm_arch=$arch"

  local staging_root core_staging ai_staging_n ai_staging_n_plus_one packages_root n_dir n_plus_one_dir probe_dir
  staging_root="$EVIDENCE_DIR/staging"
  core_staging="$staging_root/core"
  ai_staging_n="$staging_root/ai-tools-$VERSION_N"
  ai_staging_n_plus_one="$staging_root/ai-tools-$VERSION_N_PLUS_ONE"
  packages_root="$EVIDENCE_DIR/packages"
  n_dir="$packages_root/$VERSION_N"
  n_plus_one_dir="$packages_root/$VERSION_N_PLUS_ONE"
  probe_dir="$packages_root/probe"
  mkdir -p "$n_dir" "$n_plus_one_dir" "$probe_dir"

  collect_core_portable_binaries "$core_staging"
  create_ai_tools_payloads "$ai_staging_n" "$VERSION_N"
  create_ai_tools_payloads "$ai_staging_n_plus_one" "$VERSION_N_PLUS_ONE"

  build_package agent-harbor-fs "$VERSION_N" "$core_staging" "$n_dir" "$arch"
  build_package agent-harbor-cli "$VERSION_N" "$core_staging" "$n_dir" "$arch"
  build_package agent-harbor-ai-tools "$VERSION_N" "$ai_staging_n" "$n_dir" "$arch"
  build_package agent-harbor-fs "$VERSION_N_PLUS_ONE" "$core_staging" "$n_plus_one_dir" "$arch"
  build_package agent-harbor-cli "$VERSION_N_PLUS_ONE" "$core_staging" "$n_plus_one_dir" "$arch"
  build_package agent-harbor-ai-tools "$VERSION_N_PLUS_ONE" "$ai_staging_n_plus_one" "$n_plus_one_dir" "$arch"
  build_pacman_env_probe_package "$probe_dir" "$arch"

  find "$packages_root" -name '*.pkg.tar.zst' -type f -printf '%p %s bytes\n' | sort >"$EVIDENCE_DIR/packages.txt"

  docker run --rm \
    --volume "$packages_root:/packages:ro" \
    --volume "$SCRIPT_DIR/guest-pacman-ai-tools-rollback-upgrade-driver.sh:/guest-driver.sh:ro" \
    --volume "$EVIDENCE_DIR:/evidence" \
    --env "AH_PACMAN_AI_TOOLS_ROLLBACK_UPGRADE_VERSION_N=$VERSION_N" \
    --env "AH_PACMAN_AI_TOOLS_ROLLBACK_UPGRADE_VERSION_N_PLUS_ONE=$VERSION_N_PLUS_ONE" \
    --env "AH_PACMAN_AI_TOOLS_ROLLBACK_UPGRADE_FAULT_MODE=$FAULT_MODE" \
    "$DISTRO" \
    /guest-driver.sh \
    >"$DOCKER_LOG" 2>&1

  trap - EXIT
  printf '%s passed\n' "$(proof_label)"
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
