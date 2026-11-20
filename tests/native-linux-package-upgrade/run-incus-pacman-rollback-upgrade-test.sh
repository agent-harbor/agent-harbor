#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
PREPARE_SCRIPT="$SCRIPT_DIR/prepare-incus-pacman-package-base.sh"
GUEST_DRIVER="$SCRIPT_DIR/guest-pacman-rollback-upgrade-driver.sh"

VERSION_N=${AH_INCUS_PACMAN_ROLLBACK_UPGRADE_VERSION_N:-${AH_PACMAN_ROLLBACK_UPGRADE_VERSION_N:-0.0.100}}
VERSION_N_PLUS_ONE=${AH_INCUS_PACMAN_ROLLBACK_UPGRADE_VERSION_N_PLUS_ONE:-${AH_PACMAN_ROLLBACK_UPGRADE_VERSION_N_PLUS_ONE:-0.0.101}}
FAULT_MODE=${AH_INCUS_PACMAN_ROLLBACK_UPGRADE_FAULT_MODE:-${AH_PACMAN_ROLLBACK_UPGRADE_FAULT_MODE:-before-adoption}}
DEFAULT_EVIDENCE_NAMESPACE=incus-native-linux-pacman-rollback-upgrade
EVIDENCE_NAMESPACE=${AH_INCUS_PACMAN_ROLLBACK_UPGRADE_EVIDENCE_NAMESPACE:-$DEFAULT_EVIDENCE_NAMESPACE}

run_id="${AH_INCUS_PACMAN_ROLLBACK_UPGRADE_RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
run_tag_component=$(printf '%s' "$run_id" | tr '[:upper:]' '[:lower:]' | tr -c 'a-z0-9-' '-' | sed 's/^-*//; s/-*$//')
if [ -z "$run_tag_component" ]; then
  printf 'run id does not contain Incus-safe characters: %s\n' "$run_id" >&2
  exit 2
fi

# source-contract: target/test-logs/incus-native-linux-pacman-rollback-upgrade/$run_id
# source-contract: target/test-logs/incus-native-linux-pacman-post-takeover-rollback-upgrade/$run_id
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/$EVIDENCE_NAMESPACE/$run_id"
HOST_LOG="$EVIDENCE_DIR/host.log"
PORTABLE_LOG="$EVIDENCE_DIR/build-portable-binaries.log"
PREPARE_STDOUT="$EVIDENCE_DIR/prepare-base.stdout.log"
PREPARE_STDERR="$EVIDENCE_DIR/prepare-base.stderr.log"
INCUS_DIR="$EVIDENCE_DIR/incus"
BUILD_DIR="$EVIDENCE_DIR/build"
GUEST_EVIDENCE_DIR="$EVIDENCE_DIR/guest-evidence"
ASSERTIONS_JSON="$EVIDENCE_DIR/assertions.json"
PACKAGES_TAR="$EVIDENCE_DIR/packages.tar"
BASE_ENV_FILE="${AH_INCUS_PACMAN_ROLLBACK_BASE_ENV_FILE:-${AH_INCUS_PACMAN_BASE_ENV_FILE:-}}"
BASE_ENV_SOURCE=external
PREPARED_BASE_CREATED=0

INCUS_PROJECT=""
BASE_INSTANCE=""
SNAPSHOT_NAME=""
BASE_ARTIFACT_ID=""
NETWORK_NAME=""
NETWORK_GATEWAY=""
STATIC_ADDRESS=""
CLONE_INSTANCE="ah-incus-pacman-clone-$run_tag_component"

mkdir -p "$EVIDENCE_DIR" "$INCUS_DIR" "$BUILD_DIR" "$GUEST_EVIDENCE_DIR"
: >"$HOST_LOG"

log() {
  printf '%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >>"$HOST_LOG"
}

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    log "missing required command: $1"
    printf 'missing required command: %s\n' "$1" >&2
    exit 1
  fi
}

incus_cmd() {
  incus --project "$INCUS_PROJECT" "$@"
}

run_incus_capture() {
  local out_dir=$1
  local key=$2
  shift 2
  mkdir -p "$out_dir"
  incus_cmd "$@" >"$out_dir/$key.stdout.log" 2>"$out_dir/$key.stderr.log"
}

print_log_summary() {
  find "$EVIDENCE_DIR" -maxdepth 6 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
}

proof_label() {
  case "$FAULT_MODE" in
  before-adoption)
    printf 'incus_native_linux_pacman_rollback_upgrade_preserves_old_generation\n'
    ;;
  after-successor-before-publication)
    printf 'incus_native_linux_pacman_post_takeover_rollback_upgrade_restores_previous_daemon\n'
    ;;
  *)
    printf 'incus_native_linux_pacman_rollback_upgrade_unknown_fault_mode\n'
    ;;
  esac
}

host_arch_to_pacman_arch() {
  case "$(uname -m)" in
  x86_64)
    printf 'amd64\n'
    ;;
  *)
    printf 'unsupported host architecture for Pacman package proof: %s\n' "$(uname -m)" >&2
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
  local log_file="$BUILD_DIR/build-${package}-${version}.log"
  local expanded_config="$BUILD_DIR/${package}-${version}.nfpm.yaml"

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
  local probe_root="$BUILD_DIR/pacman-env-probe"
  local log_file="$BUILD_DIR/build-pacman-env-probe.log"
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

collect_portable_binaries() {
  local staging_dir=$1
  mkdir -p "$staging_dir/bin" "$staging_dir/lib"

  {
    printf 'building portable Nix outputs once for both Pacman rollback versions\n'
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

is_generated_instance_name() {
  case "$1" in
  ah-incus-pacman-base-* | ah-incus-pacman-clone-*) return 0 ;;
  *) return 1 ;;
  esac
}

is_generated_network_name() {
  case "$1" in
  ahpacman*) return 0 ;;
  *) return 1 ;;
  esac
}

network_exists() {
  local network_name=$1
  [ -n "$network_name" ] || return 1
  incus_cmd network show "$network_name" >/dev/null 2>&1
}

instance_exists() {
  local instance_name=$1
  local list_json
  list_json=$(mktemp)
  if ! incus_cmd list "$instance_name" --format=json >"$list_json" 2>/dev/null; then
    rm -f "$list_json"
    return 2
  fi
  python3 - "$list_json" "$instance_name" <<'PY'
import json
import sys

with open(sys.argv[1], "r", encoding="utf-8") as f:
    instances = json.load(f)
needle = sys.argv[2]
raise SystemExit(0 if any(item.get("name") == needle for item in instances) else 1)
PY
  local status=$?
  rm -f "$list_json"
  return "$status"
}

assert_instance_absent() {
  local instance_name=$1
  if instance_exists "$instance_name"; then
    printf 'refusing to reuse existing Incus instance: %s\n' "$instance_name" >&2
    exit 1
  fi
}

delete_instance_with_evidence() {
  local instance_name=$1
  local out_dir=$2
  local key=$3
  mkdir -p "$out_dir"

  if ! is_generated_instance_name "$instance_name"; then
    printf 'refusing to clean non-generated Incus instance name: %s\n' "$instance_name" >&2
    return 1
  fi

  local existed_before=false
  local deleted=false
  local exists_after=false

  if instance_exists "$instance_name"; then
    existed_before=true
    incus_cmd config show "$instance_name" >"$out_dir/$key-before-delete-config.stdout.log" 2>"$out_dir/$key-before-delete-config.stderr.log" || true
    incus_cmd info "$instance_name" --show-log >"$out_dir/$key-before-delete-info.stdout.log" 2>"$out_dir/$key-before-delete-info.stderr.log" || true
    if incus_cmd delete "$instance_name" --force >"$out_dir/$key-delete.stdout.log" 2>"$out_dir/$key-delete.stderr.log"; then
      deleted=true
    fi
  else
    incus_cmd list "$instance_name" --format=json >"$out_dir/$key-before-delete-list.stdout.log" 2>"$out_dir/$key-before-delete-list.stderr.log" || true
  fi

  if instance_exists "$instance_name"; then
    exists_after=true
    incus_cmd config show "$instance_name" >"$out_dir/$key-after-delete-config.stdout.log" 2>"$out_dir/$key-after-delete-config.stderr.log" || true
  else
    incus_cmd list "$instance_name" --format=json >"$out_dir/$key-after-delete-list.stdout.log" 2>"$out_dir/$key-after-delete-list.stderr.log" || true
  fi

  python3 - "$out_dir/$key-cleanup.json" "$instance_name" "$existed_before" "$deleted" "$exists_after" <<'PY'
import datetime as dt
import json
import sys

path, instance_name, existed_before, deleted, exists_after = sys.argv[1:]
payload = {
    "instance": instance_name,
    "existed_before_cleanup": existed_before == "true",
    "deleted": deleted == "true",
    "exists_after_cleanup": exists_after == "true",
    "cleanup_completed_at": dt.datetime.now(dt.timezone.utc)
    .isoformat(timespec="milliseconds")
    .replace("+00:00", "Z"),
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY

  if [ "$exists_after" = true ]; then
    return 1
  fi
}

delete_network_with_evidence() {
  local network_name=$1
  local out_dir=$2
  local key=$3
  mkdir -p "$out_dir"

  if ! is_generated_network_name "$network_name"; then
    printf 'refusing to clean non-generated Incus network name: %s\n' "$network_name" >&2
    return 1
  fi

  local existed_before=false
  local deleted=false
  local exists_after=false

  if network_exists "$network_name"; then
    existed_before=true
    incus_cmd network show "$network_name" >"$out_dir/$key-before-delete-network.stdout.log" 2>"$out_dir/$key-before-delete-network.stderr.log" || true
    if incus_cmd network delete "$network_name" >"$out_dir/$key-delete-network.stdout.log" 2>"$out_dir/$key-delete-network.stderr.log"; then
      deleted=true
    fi
  else
    incus_cmd network list --format=json >"$out_dir/$key-before-delete-network-list.stdout.log" 2>"$out_dir/$key-before-delete-network-list.stderr.log" || true
  fi

  if network_exists "$network_name"; then
    exists_after=true
    incus_cmd network show "$network_name" >"$out_dir/$key-after-delete-network.stdout.log" 2>"$out_dir/$key-after-delete-network.stderr.log" || true
  else
    incus_cmd network list --format=json >"$out_dir/$key-after-delete-network-list.stdout.log" 2>"$out_dir/$key-after-delete-network-list.stderr.log" || true
  fi

  python3 - "$out_dir/$key-network-cleanup.json" "$network_name" "$existed_before" "$deleted" "$exists_after" <<'PY'
import datetime as dt
import json
import sys

path, network_name, existed_before, deleted, exists_after = sys.argv[1:]
payload = {
    "network": network_name,
    "existed_before_cleanup": existed_before == "true",
    "deleted": deleted == "true",
    "exists_after_cleanup": exists_after == "true",
    "cleanup_completed_at": dt.datetime.now(dt.timezone.utc)
    .isoformat(timespec="milliseconds")
    .replace("+00:00", "Z"),
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY

  if [ "$exists_after" = true ]; then
    return 1
  fi
}

wait_exec_ready() {
  local instance_name=$1
  local out_dir=$2
  local key=$3
  local stdout_log="$out_dir/$key-exec-ready.stdout.log"
  local stderr_log="$out_dir/$key-exec-ready.stderr.log"
  local attempts_log="$out_dir/$key-exec-ready-attempts.log"
  : >"$stdout_log"
  : >"$stderr_log"
  : >"$attempts_log"

  local attempt
  for attempt in $(seq 1 90); do
    printf '%s attempt=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$attempt" >>"$attempts_log"
    if incus_cmd exec "$instance_name" -- true >>"$stdout_log" 2>>"$stderr_log"; then
      printf '%s ready_after_attempt=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$attempt" >>"$attempts_log"
      return 0
    fi
    sleep 1
  done

  return 1
}

pull_guest_evidence() {
  local key=$1
  mkdir -p "$GUEST_EVIDENCE_DIR"
  if ! instance_exists "$CLONE_INSTANCE"; then
    return 0
  fi
  if ! incus_cmd exec "$CLONE_INSTANCE" -- test -d /evidence >/dev/null 2>&1; then
    return 0
  fi
  if incus_cmd exec "$CLONE_INSTANCE" -- tar -C /evidence -cf - . >"$EVIDENCE_DIR/$key-guest-evidence.tar" 2>"$EVIDENCE_DIR/$key-guest-evidence.stderr.log"; then
    tar -C "$GUEST_EVIDENCE_DIR" -xf "$EVIDENCE_DIR/$key-guest-evidence.tar"
  fi
}

capture_failure_evidence() {
  mkdir -p "$INCUS_DIR/failure"
  if [ -n "$INCUS_PROJECT" ]; then
    incus_cmd list --format=json >"$INCUS_DIR/failure/incus-list.stdout.log" 2>"$INCUS_DIR/failure/incus-list.stderr.log" || true
    if [ -n "$CLONE_INSTANCE" ] && instance_exists "$CLONE_INSTANCE"; then
      incus_cmd config show "$CLONE_INSTANCE" >"$INCUS_DIR/failure/clone-config.stdout.log" 2>"$INCUS_DIR/failure/clone-config.stderr.log" || true
      incus_cmd info "$CLONE_INSTANCE" --show-log >"$INCUS_DIR/failure/clone-info.stdout.log" 2>"$INCUS_DIR/failure/clone-info.stderr.log" || true
      pull_guest_evidence failure || true
    fi
  fi
}

cleanup_on_exit() {
  if [ -n "$INCUS_PROJECT" ]; then
    if [ -n "$CLONE_INSTANCE" ] && instance_exists "$CLONE_INSTANCE"; then
      if [ "${AH_INCUS_PACMAN_ROLLBACK_KEEP_FAILED_CLONE:-${AH_INCUS_PACMAN_KEEP_FAILED_CLONE:-}}" = "1" ]; then
        python3 - "$INCUS_DIR/failure/clone-quarantine.json" "$CLONE_INSTANCE" "$BASE_ARTIFACT_ID" <<'PY' || true
import datetime as dt
import json
import sys

path, clone_instance, base_artifact_id = sys.argv[1:]
payload = {
    "action": "quarantine",
    "clone_instance": clone_instance,
    "base_artifact_id": base_artifact_id,
    "kept_for_debugging": True,
    "recorded_at": dt.datetime.now(dt.timezone.utc)
    .isoformat(timespec="milliseconds")
    .replace("+00:00", "Z"),
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
      else
        delete_instance_with_evidence "$CLONE_INSTANCE" "$INCUS_DIR/failure-cleanup" "clone" || true
      fi
    fi
    if [ "$PREPARED_BASE_CREATED" -eq 1 ] && [ -n "$BASE_INSTANCE" ] && instance_exists "$BASE_INSTANCE"; then
      delete_instance_with_evidence "$BASE_INSTANCE" "$INCUS_DIR/failure-cleanup" "base" || true
    fi
    if [ "$PREPARED_BASE_CREATED" -eq 1 ] && [ -n "$NETWORK_NAME" ] && network_exists "$NETWORK_NAME"; then
      delete_network_with_evidence "$NETWORK_NAME" "$INCUS_DIR/failure-cleanup" "network" || true
    fi
  fi
}

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi
  capture_failure_evidence
  cleanup_on_exit
  printf '%s failed\n' "$(proof_label)" >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  print_log_summary
}
trap failure_report EXIT

acquire_base_snapshot() {
  if [ -n "$BASE_ENV_FILE" ]; then
    BASE_ENV_SOURCE=external
  else
    BASE_ENV_SOURCE=generated
    log "preparing Incus Pacman base snapshot"
    local prepare_status=0
    set +e
    AH_INCUS_PACMAN_BASE_RUN_ID="$run_id-base" "$PREPARE_SCRIPT" --keep >"$PREPARE_STDOUT" 2>"$PREPARE_STDERR"
    prepare_status=$?
    set -e
    printf '%s\n' "$prepare_status" >"$EVIDENCE_DIR/prepare-base.status"
    if [ "$prepare_status" -ne 0 ]; then
      exit "$prepare_status"
    fi
    BASE_ENV_FILE=$(awk -F'env_file: ' '/^env_file: / { print $2 }' "$PREPARE_STDOUT" | tail -n 1)
    if [ -z "$BASE_ENV_FILE" ] || [ ! -f "$BASE_ENV_FILE" ]; then
      printf 'prepared Incus Pacman base did not report a usable env_file\n' >&2
      exit 1
    fi
    PREPARED_BASE_CREATED=1
  fi

  cp "$BASE_ENV_FILE" "$EVIDENCE_DIR/base-env.sh"
  # shellcheck disable=SC1090
  source "$BASE_ENV_FILE"
  INCUS_PROJECT="${AH_INCUS_PACMAN_PROJECT:?AH_INCUS_PACMAN_PROJECT missing from base env file}"
  BASE_INSTANCE="${AH_INCUS_PACMAN_BASE_INSTANCE:?AH_INCUS_PACMAN_BASE_INSTANCE missing from base env file}"
  SNAPSHOT_NAME="${AH_INCUS_PACMAN_SNAPSHOT_NAME:?AH_INCUS_PACMAN_SNAPSHOT_NAME missing from base env file}"
  BASE_ARTIFACT_ID="${AH_INCUS_PACMAN_BASE_ARTIFACT_ID:?AH_INCUS_PACMAN_BASE_ARTIFACT_ID missing from base env file}"
  NETWORK_NAME="${AH_INCUS_PACMAN_NETWORK_NAME:-}"
  NETWORK_GATEWAY="${AH_INCUS_PACMAN_NETWORK_GATEWAY:-}"
  STATIC_ADDRESS="${AH_INCUS_PACMAN_STATIC_ADDRESS:-}"

  printf '%s\n' "$INCUS_PROJECT" >"$EVIDENCE_DIR/incus-project.txt"
  assert_instance_absent "$CLONE_INSTANCE"
  if ! instance_exists "$BASE_INSTANCE"; then
    printf 'prepared Incus base instance does not exist: %s\n' "$BASE_INSTANCE" >&2
    exit 1
  fi
  run_incus_capture "$INCUS_DIR" "base-config-before-workload" config show "$BASE_INSTANCE"
  run_incus_capture "$INCUS_DIR" "base-snapshot-show-before-workload" snapshot show "$BASE_INSTANCE" "$SNAPSHOT_NAME"
}

write_host_assertions() {
  local clone_cleanup_json="$INCUS_DIR/cleanup/clone-cleanup.json"
  local base_cleanup_json="$INCUS_DIR/cleanup/base-cleanup.json"
  local network_cleanup_json="$INCUS_DIR/cleanup/network-network-cleanup.json"
  python3 - "$ASSERTIONS_JSON" "$GUEST_EVIDENCE_DIR/assertions.json" "$clone_cleanup_json" "$base_cleanup_json" "$network_cleanup_json" "$EVIDENCE_DIR/packages.txt" "$EVIDENCE_DIR" "$BASE_ENV_FILE" "$BASE_ENV_SOURCE" "$INCUS_PROJECT" "$BASE_INSTANCE" "$SNAPSHOT_NAME" "$CLONE_INSTANCE" "$BASE_ARTIFACT_ID" "$VERSION_N" "$VERSION_N_PLUS_ONE" "$FAULT_MODE" "$PREPARED_BASE_CREATED" "$NETWORK_NAME" <<'PY'
import json
import sys
from pathlib import Path
from typing import Any

(
    assertions_path,
    guest_assertions_path,
    clone_cleanup_path,
    base_cleanup_path,
    network_cleanup_path,
    packages_txt_path,
    evidence_dir,
    base_env_file,
    base_env_source,
    project,
    base_instance,
    snapshot_name,
    clone_instance,
    base_artifact_id,
    version_n,
    version_n_plus_one,
    fault_mode,
    prepared_base_created,
    network_name,
) = sys.argv[1:]


def load_json(path: Path, default: Any) -> Any:
    try:
        with path.open("r", encoding="utf-8") as f:
            return json.load(f)
    except (FileNotFoundError, json.JSONDecodeError):
        return default


guest = load_json(Path(guest_assertions_path), {})
clone_cleanup = load_json(Path(clone_cleanup_path), {})
base_cleanup = load_json(Path(base_cleanup_path), {})
network_cleanup = load_json(Path(network_cleanup_path), {})
packages_txt = Path(packages_txt_path).read_text(encoding="utf-8") if Path(packages_txt_path).is_file() else ""
created_base = prepared_base_created == "1"
guest_evidence_path = Path(guest_assertions_path).parent
post_failure_root = f"/var/lib/agent-harbor/versions/{version_n}"
new_runner_root = f"/var/lib/agent-harbor/versions/{version_n_plus_one}"
real_nfpm_packages_built = (
    packages_txt.count(".pkg.tar.zst ") >= 4
    and "agent-harbor-fs" in packages_txt
    and "agent-harbor-cli" in packages_txt
    and f"agent-harbor-fs-{version_n}" in packages_txt
    and f"agent-harbor-cli-{version_n}" in packages_txt
    and f"agent-harbor-fs-{version_n_plus_one}" in packages_txt
    and f"agent-harbor-cli-{version_n_plus_one}" in packages_txt
)
fault_mode_before_adoption = (
    fault_mode == "before-adoption"
    and guest.get("fault_mode") == "before-adoption"
    and guest.get("daemon_pid_unchanged_after_fault") is True
)
fault_mode_after_successor_before_publication = (
    fault_mode == "after-successor-before-publication"
    and guest.get("fault_mode") == "after-successor-before-publication"
    and guest.get("post_takeover_fault_restored_daemon_from_new_n_process") is True
    and guest.get("post_takeover_fault_logs_reported_takeover_and_rollback_success") is True
)
checks = {
    "guest_assertions_passed": guest.get("old_runner_survived_faulted_pacman_upgrade") is True
    and guest.get("current_metadata_stayed_on_n_after_fault") is True
    and guest.get("pacman_reinstall_repair_succeeded") is True
    and guest.get("current_metadata_advanced_to_n_plus_one_after_repair") is True
    and guest.get("daemon_handoff_observed_after_repair") is True
    and guest.get("cleanup_refused_live_old_runners") is True
    and guest.get("cleanup_removed_old_after_runners_exit") is True,
    "clone_name_generated": str(clone_instance).startswith("ah-incus-pacman-clone-"),
    "base_name_generated": str(base_instance).startswith("ah-incus-pacman-base-"),
    "network_name_generated": str(network_name).startswith("ahpacman"),
    "base_artifact_id_incus_snapshot": str(base_artifact_id).startswith("incus-snapshot:"),
    "package_manager_pacman": guest.get("pacman_rollback_upgrade_used_pacman_u_for_faulted_attempt") is True
    and guest.get("pacman_rollback_upgrade_used_pacman_u_reinstall_for_repair") is True,
    "fault_mode_supported_by_guest": guest.get("fault_mode") == fault_mode,
    "rollback_fault_mode": fault_mode,
    "fault_mode_before_adoption": (
        fault_mode_before_adoption
        if fault_mode == "before-adoption"
        else True
    ),
    "fault_mode_after_successor_before_publication": (
        fault_mode_after_successor_before_publication
        if fault_mode == "after-successor-before-publication"
        else True
    ),
    "post_takeover_fault_restored_daemon_from_new_n_process": (
        guest.get("post_takeover_fault_restored_daemon_from_new_n_process") is True
        if fault_mode == "after-successor-before-publication"
        else True
    ),
    "post_takeover_fault_logs_reported_takeover_and_rollback_success": (
        guest.get("post_takeover_fault_logs_reported_takeover_and_rollback_success") is True
        if fault_mode == "after-successor-before-publication"
        else True
    ),
    "versions_match": guest.get("version_n") == version_n
    and guest.get("version_n_plus_one") == version_n_plus_one,
    "old_runner_survived": guest.get("old_runner_survived_faulted_pacman_upgrade") is True,
    "daemon_remains_on_n": guest.get("daemon_version_n_after_fault") is True
    and (
        guest.get("daemon_pid_unchanged_after_fault") is True
        if fault_mode == "before-adoption"
        else guest.get("post_takeover_fault_restored_daemon_from_new_n_process") is True
    ),
    "daemon_pid_unchanged_after_fault": (
        guest.get("daemon_pid_unchanged_after_fault") is True
        if fault_mode == "before-adoption"
        else True
    ),
    "post_failure_runner_on_n": guest.get("post_failure_runner_payload_root") == post_failure_root,
    "repair_activated_n_plus_one": guest.get("pacman_reinstall_repair_succeeded") is True
    and guest.get("current_metadata_advanced_to_n_plus_one_after_repair") is True
    and guest.get("daemon_handoff_observed_after_repair") is True,
    "new_runner_on_n_plus_one": guest.get("new_runner_payload_root") == new_runner_root,
    "cleanup_refused_live_old_runner": guest.get("cleanup_refused_live_old_runners") is True,
    "cleanup_removed_old_after_runner_exit": guest.get("cleanup_removed_old_after_runners_exit") is True,
    "scriptlet_failure_evidence_recorded": guest.get("scriptlet_failure_evidence_recorded") is True,
    "pacman_scriptlet_preserved_ah_daemon_upgrade_fault": guest.get(
        "pacman_scriptlet_preserved_ah_daemon_upgrade_fault"
    )
    is True,
    "pacman_scriptlet_preserved_ah_daemon_activation_fault": guest.get(
        "pacman_scriptlet_preserved_ah_daemon_activation_fault"
    )
    is True,
    "real_nfpm_pacman_packages_built": real_nfpm_packages_built,
    "no_simulator_shortcuts": guest.get("pacman_rollback_upgrade_used_pacman_u_for_faulted_attempt") is True
    and guest.get("pacman_rollback_upgrade_used_pacman_u_reinstall_for_repair") is True
    and real_nfpm_packages_built,
    "guest_evidence_pulled": Path(guest_assertions_path).is_file()
    and any(guest_evidence_path.iterdir()),
    "clone_deleted_before_success": clone_cleanup.get("exists_after_cleanup") is False,
    "generated_base_deleted_or_external": (
        base_cleanup.get("exists_after_cleanup") is False if created_base else True
    ),
    "generated_network_deleted_or_external": (
        network_cleanup.get("exists_after_cleanup") is False if created_base else True
    ),
}
failures = [name for name, passed in checks.items() if passed is not True and not isinstance(passed, str)]
payload = {
    "status": "passed" if not failures else "failed",
    "evidence_dir": evidence_dir,
    "guest_evidence_dir": str(Path(evidence_dir) / "guest-evidence"),
    "base_env_file": base_env_file,
    "base_env_source": base_env_source,
    "project": project,
    "base_instance": base_instance,
    "snapshot_name": snapshot_name,
    "clone_instance": clone_instance,
    "network_name": network_name,
    "base_artifact_id": base_artifact_id,
    "package_manager": "pacman",
    "fault_mode": fault_mode,
    "rollback_fault_mode": fault_mode,
    "versions": {
        "n": version_n,
        "n_plus_one": version_n_plus_one,
    },
    "old_runner_survived": guest.get("old_runner_survived_faulted_pacman_upgrade") is True,
    "daemon_remains_on_n": guest.get("daemon_version_n_after_fault") is True
    and (
        guest.get("daemon_pid_unchanged_after_fault") is True
        if fault_mode == "before-adoption"
        else guest.get("post_takeover_fault_restored_daemon_from_new_n_process") is True
    ),
    "daemon_pid_unchanged_after_fault": guest.get("daemon_pid_unchanged_after_fault") is True,
    "post_takeover_fault_restored_daemon_from_new_n_process": guest.get(
        "post_takeover_fault_restored_daemon_from_new_n_process"
    )
    is True,
    "post_takeover_fault_logs_reported_takeover_and_rollback_success": guest.get(
        "post_takeover_fault_logs_reported_takeover_and_rollback_success"
    )
    is True,
    "post_failure_runner_on_n": guest.get("post_failure_runner_payload_root") == post_failure_root,
    "repair_activated_n_plus_one": guest.get("pacman_reinstall_repair_succeeded") is True
    and guest.get("current_metadata_advanced_to_n_plus_one_after_repair") is True,
    "daemon_handoff_observed_after_repair": guest.get("daemon_handoff_observed_after_repair") is True,
    "new_runner_on_n_plus_one": guest.get("new_runner_payload_root") == new_runner_root,
    "cleanup_refusal": guest.get("cleanup_refused_live_old_runners") is True,
    "cleanup_success": guest.get("cleanup_removed_old_after_runners_exit") is True,
    "cleanup_refused_live_old_runner": guest.get("cleanup_refused_live_old_runners") is True,
    "cleanup_removed_old_after_runner_exit": guest.get("cleanup_removed_old_after_runners_exit") is True,
    "real_nfpm_pacman_packages_built": real_nfpm_packages_built,
    "no_simulator_shortcuts": checks["no_simulator_shortcuts"],
    "scriptlet_failure_evidence_recorded": guest.get("scriptlet_failure_evidence_recorded") is True,
    "pacman_scriptlet_preserved_ah_daemon_upgrade_fault": guest.get(
        "pacman_scriptlet_preserved_ah_daemon_upgrade_fault"
    )
    is True,
    "pacman_scriptlet_preserved_ah_daemon_activation_fault": guest.get(
        "pacman_scriptlet_preserved_ah_daemon_activation_fault"
    )
    is True,
    "guest_evidence_pulled": Path(guest_assertions_path).is_file(),
    "generated_base_created_by_runner": created_base,
    "failures": failures,
    "checks": checks,
}
payload.update({k: v for k, v in checks.items() if isinstance(v, bool)})
with open(assertions_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
if failures:
    raise SystemExit("\n".join(failures))
PY
}

main() {
  case "$FAULT_MODE" in
  before-adoption | after-successor-before-publication) ;;
  *)
    printf 'unsupported Incus Pacman rollback fault mode: %s\n' "$FAULT_MODE" >&2
    exit 1
    ;;
  esac

  log "repo_root=$REPO_ROOT"
  log "evidence_dir=$EVIDENCE_DIR"
  log "evidence_namespace=$EVIDENCE_NAMESPACE"
  log "version_n=$VERSION_N"
  log "version_n_plus_one=$VERSION_N_PLUS_ONE"
  log "fault_mode=$FAULT_MODE"
  log "clone_instance=$CLONE_INSTANCE"

  need incus
  need nfpm
  need nix
  need python3
  need sed
  need tar
  need tr

  if ! incus info >"$EVIDENCE_DIR/incus-info.stdout.log" 2>"$EVIDENCE_DIR/incus-info.stderr.log"; then
    printf 'Incus is required for this target and is not available or not running.\n' >&2
    exit 1
  fi

  local arch
  arch=$(host_arch_to_pacman_arch)
  printf '%s\n' "$arch" >"$EVIDENCE_DIR/pacman-arch.txt"

  local staging_dir packages_root n_dir n_plus_one_dir probe_dir
  staging_dir="$EVIDENCE_DIR/staging"
  packages_root="$EVIDENCE_DIR/packages"
  n_dir="$packages_root/$VERSION_N"
  n_plus_one_dir="$packages_root/$VERSION_N_PLUS_ONE"
  probe_dir="$packages_root/probe"
  mkdir -p "$n_dir" "$n_plus_one_dir" "$probe_dir"

  collect_portable_binaries "$staging_dir"
  build_package agent-harbor-fs "$VERSION_N" "$staging_dir" "$n_dir" "$arch"
  build_package agent-harbor-cli "$VERSION_N" "$staging_dir" "$n_dir" "$arch"
  build_package agent-harbor-fs "$VERSION_N_PLUS_ONE" "$staging_dir" "$n_plus_one_dir" "$arch"
  build_package agent-harbor-cli "$VERSION_N_PLUS_ONE" "$staging_dir" "$n_plus_one_dir" "$arch"
  build_pacman_env_probe_package "$probe_dir" "$arch"
  find "$packages_root" -name '*.pkg.tar.zst' -type f -printf '%p %s bytes\n' | sort >"$EVIDENCE_DIR/packages.txt"
  tar -C "$packages_root" -cf "$PACKAGES_TAR" .

  acquire_base_snapshot

  log "copying Incus base snapshot to disposable clone"
  run_incus_capture "$INCUS_DIR" "clone-copy-from-snapshot" copy "$BASE_INSTANCE/$SNAPSHOT_NAME" "$CLONE_INSTANCE"
  run_incus_capture "$INCUS_DIR" "clone-start" start "$CLONE_INSTANCE"
  wait_exec_ready "$CLONE_INSTANCE" "$INCUS_DIR" "clone"
  run_incus_capture "$INCUS_DIR" "clone-config-after-start" config show "$CLONE_INSTANCE"
  run_incus_capture "$INCUS_DIR" "clone-prereq-validation" exec "$CLONE_INSTANCE" -- sh -lc 'set -eu; command -v pacman; command -v jq; command -v ps; command -v tar; command -v bash; command -v fusermount3 || pacman -Q fuse3; command -v tmux; test -f /opt/agent-harbor-pacman-prereq-repo/agent-harbor-local-prereqs.db; grep -q "^Server = file:///opt/agent-harbor-pacman-prereq-repo" /etc/pacman.conf; pacman -Sy --noconfirm --needed jq procps-ng ca-certificates bash fuse3 tmux; test -d /'

  log "pushing packages and guest pacman rollback driver"
  run_incus_capture "$INCUS_DIR" "clone-create-workdirs" exec "$CLONE_INSTANCE" -- mkdir -p /packages /evidence /tmp/agent-harbor-incus-pacman-rollback
  run_incus_capture "$INCUS_DIR" "packages-tar-push" file push --create-dirs "$PACKAGES_TAR" "$CLONE_INSTANCE/tmp/agent-harbor-incus-pacman-rollback/packages.tar"
  run_incus_capture "$INCUS_DIR" "packages-extract" exec "$CLONE_INSTANCE" -- tar -C /packages -xf /tmp/agent-harbor-incus-pacman-rollback/packages.tar
  run_incus_capture "$INCUS_DIR" "guest-driver-push" file push --create-dirs "$GUEST_DRIVER" "$CLONE_INSTANCE/guest-pacman-rollback-upgrade-driver.sh"
  run_incus_capture "$INCUS_DIR" "guest-driver-chmod" exec "$CLONE_INSTANCE" -- chmod 0755 /guest-pacman-rollback-upgrade-driver.sh

  log "running guest Pacman rollback upgrade driver"
  incus_cmd exec "$CLONE_INSTANCE" \
    --force-noninteractive \
    --env "AH_PACMAN_ROLLBACK_UPGRADE_VERSION_N=$VERSION_N" \
    --env "AH_PACMAN_ROLLBACK_UPGRADE_VERSION_N_PLUS_ONE=$VERSION_N_PLUS_ONE" \
    --env "AH_PACMAN_ROLLBACK_UPGRADE_FAULT_MODE=$FAULT_MODE" \
    -- /bin/bash /guest-pacman-rollback-upgrade-driver.sh \
    >"$EVIDENCE_DIR/guest-driver.stdout.log" \
    2>"$EVIDENCE_DIR/guest-driver.stderr.log"

  pull_guest_evidence success
  if [ ! -f "$GUEST_EVIDENCE_DIR/assertions.json" ]; then
    printf 'guest driver did not produce assertions.json under pulled evidence\n' >&2
    exit 1
  fi

  log "deleting disposable clone before success"
  delete_instance_with_evidence "$CLONE_INSTANCE" "$INCUS_DIR/cleanup" "clone"

  if [ "$PREPARED_BASE_CREATED" -eq 1 ]; then
    log "deleting generated prepared base after workload success"
    delete_instance_with_evidence "$BASE_INSTANCE" "$INCUS_DIR/cleanup" "base"
    if [ -n "$NETWORK_NAME" ]; then
      delete_network_with_evidence "$NETWORK_NAME" "$INCUS_DIR/cleanup" "network"
    fi
  fi

  write_host_assertions

  trap - EXIT
  printf '%s passed\n' "$(proof_label)"
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
