#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Linux VM wrapper for the agent-harbor Layer-3 project image. Keep this
# file focused on VM substrate details: source-share location, optional
# host-built `ah` injection, and Linux service/user assumptions. Shared
# project setup belongs in `agent-harbor-project-common.sh`.

set -euo pipefail

USER_NAME="$(id -un)"
USER_HOME="${HOME:-}"
if [[ -z "$USER_HOME" ]]; then
  USER_HOME="$(cd ~ && pwd)"
fi

export PATH="/usr/local/bin:$USER_HOME/.nix-profile/bin:$USER_HOME/.local/bin:/nix/var/nix/profiles/default/bin:/run/wrappers/bin:/run/current-system/sw/bin:/bin:/usr/bin:$PATH"
export NIX_CONFIG="${NIX_CONFIG:-experimental-features = nix-command flakes}"

# No public Agent Harbor binary cache exists (Cachix→Attic migration, then
# public-cache decommission). Set AH_NIX_CACHE_URL/AH_NIX_CACHE_KEY (or the
# AH_CACHIX_* aliases) to opt into a private substituter; otherwise the guest
# builds from source / cache.nixos.org.
AH_NIX_CACHE_URL="${AH_NIX_CACHE_URL:-${AH_CACHIX_URL:-}}"
AH_NIX_CACHE_KEY="${AH_NIX_CACHE_KEY:-${AH_CACHIX_KEY:-}}"
SOURCE_ROOT="${AH_PROJECT_SOURCE_ROOT:-${AH_HOST_SHARE_ROOT:-/mnt/workspaces}}"
PROJECT_ROOT="${AH_PROJECT_BUILD_ROOT:-${AH_PROJECT_ROOT:-$USER_HOME/agent-harbor}}"
SOURCE_TARGET_ROOT="${CARGO_TARGET_DIR:-$SOURCE_ROOT/target}"
TARGET_ROOT="${CARGO_TARGET_DIR:-$PROJECT_ROOT/target}"
BASE_FLAVOR="${AH_BASE_FLAVOR:-${AH_FLAVOR:-nixos}}"
DEPENDENCIES_PRIMED="${AH_PROJECT_DEPENDENCIES_PRIMED:-0}"
COMMON="$SOURCE_ROOT/scripts/dev-vm/stages/agent-harbor-project-common.sh"
if [[ ! -r "$COMMON" && -r /tmp/ah-vm-build/scripts/dev-vm/stages/agent-harbor-project-common.sh ]]; then
  COMMON=/tmp/ah-vm-build/scripts/dev-vm/stages/agent-harbor-project-common.sh
fi

ah_linux_vm_systemd_override_root() {
  local purpose="$1"
  local override_root=""
  for candidate in /etc/systemd/system.control /etc/systemd/system /run/systemd/system; do
    if sudo -n install -d -m 0755 "$candidate" 2>/dev/null; then
      override_root="$candidate"
      break
    fi
  done
  if [[ -z "$override_root" ]]; then
    echo "WARN: no writable systemd unit override root; keeping base-image $purpose service units" >&2
    return 1
  fi
  if [[ "$override_root" == /run/systemd/system ]]; then
    echo "WARN: using runtime-only systemd drop-ins for $purpose; rebuild/import the NixOS base image for persistent service fixes" >&2
  fi
  printf '%s\n' "$override_root"
}

ah_linux_vm_agentfs_systemctl() {
  local build_policy="$1"
  local label="$2"
  shift 2

  local status=0
  local attempt=1
  while [[ "$attempt" -le 3 ]]; do
    if command -v timeout >/dev/null 2>&1; then
      timeout 45 sudo -n systemctl "$@" && return 0
      status=$?
    else
      sudo -n systemctl "$@" && return 0
      status=$?
    fi
    echo "WARN: agentfs-daemon $label failed (attempt $attempt/3, status $status)" >&2
    attempt=$((attempt + 1))
    sleep 2
  done

  if [[ "$build_policy" == "no-build" ]]; then
    echo "WARN: deferring strict agentfs-daemon verification until after nix develop warmup" >&2
    return 0
  fi

  echo "FAIL: agentfs-daemon $label failed after service repair" >&2
  return "$status"
}

ah_linux_vm_nix_conf_has_cache_trust() {
  local nix_conf="${1:-/etc/nix/nix.conf}"
  local text

  text="$(sudo -n cat "$nix_conf" 2>/dev/null)" || return 1
  [[ "$text" == *"$AH_NIX_CACHE_URL"* ]] || return 1
  [[ "$text" == *"$AH_NIX_CACHE_KEY"* ]] || return 1
  grep -Eq "^(extra-)?trusted-users = ([^#]*[[:space:]])?agent([[:space:]]|$)" <<<"$text" || return 1
}

ah_linux_vm_ensure_nix_cache_trust() {
  if [[ "$BASE_FLAVOR" != "nixos" ]]; then
    return 0
  fi
  if ! command -v nix >/dev/null 2>&1; then
    return 0
  fi
  if ! ah_project_can_sudo; then
    echo "WARN: sudo unavailable; cannot repair Nix binary-cache trust for agent" >&2
    return 0
  fi

  local nix_conf=/etc/nix/nix.conf
  if ah_linux_vm_nix_conf_has_cache_trust "$nix_conf"; then
    return 0
  fi

  echo ">>> ensuring Nix daemon trusts the Agent Harbor binary cache for agent" >&2
  local tmp
  tmp="$(mktemp)"
  if sudo -n test -r "$nix_conf" 2>/dev/null; then
    sudo -n cat "$nix_conf" >"$tmp"
  fi
  {
    cat <<'EOF'

# Agent Harbor Linux VM bootstrap compatibility repair.
# Fresh flake-built base images set this through nix.settings; this block
# keeps already-imported cached base images from ignoring flake cache config.
extra-trusted-users = agent
accept-flake-config = true
EOF
    if [[ -n "$AH_NIX_CACHE_URL" ]]; then
      cat <<EOF
extra-substituters = $AH_NIX_CACHE_URL
extra-trusted-substituters = $AH_NIX_CACHE_URL
extra-trusted-public-keys = $AH_NIX_CACHE_KEY
EOF
    fi
  } >>"$tmp"

  sudo -n install -d -m 0755 /etc/nix
  sudo -n rm -f "$nix_conf"
  sudo -n install -m 0644 "$tmp" "$nix_conf"
  rm -f "$tmp"

  if command -v systemctl >/dev/null 2>&1 && [[ -d /run/systemd/system ]]; then
    sudo -n systemctl restart nix-daemon.service || true
  fi
}

ah_linux_vm_install_local_ah_systemd_overrides() {
  if [[ "$BASE_FLAVOR" != "nixos" ]]; then
    return 0
  fi
  if [[ ! -x /usr/local/bin/ah ]]; then
    return 0
  fi
  if ! command -v systemctl >/dev/null 2>&1 || [[ ! -d /run/systemd/system ]]; then
    return 0
  fi
  if ! ah_project_can_sudo; then
    echo "WARN: sudo unavailable; cannot install systemd drop-ins for /usr/local/bin/ah" >&2
    return 0
  fi

  local override_root=""
  if ! override_root="$(ah_linux_vm_systemd_override_root ah)"; then
    return 0
  fi

  local runtime_nix_devshell="${AH_AGENT_NIX_DEVSHELL:-${AH_NIX_DEVSHELL:-ci}}"
  local runtime_nix_develop="${AH_AGENT_NIX_DEVELOP:-auto}"
  case "$runtime_nix_devshell" in
  "" | *[!A-Za-z0-9_.:-]*)
    echo "FAIL: invalid AH_AGENT_NIX_DEVSHELL/AH_NIX_DEVSHELL value '$runtime_nix_devshell'" >&2
    return 2
    ;;
  esac
  case "$runtime_nix_develop" in
  "" | *[!A-Za-z0-9_.:-]*)
    echo "FAIL: invalid AH_AGENT_NIX_DEVELOP value '$runtime_nix_develop'" >&2
    return 2
    ;;
  esac

  echo ">>> installing systemd drop-ins for host-built ah under $override_root" >&2
  sudo -n install -d -m 0755 \
    "$override_root/ah-bootstrap-from-carrier.service.d" \
    "$override_root/ah-enrollment-daemon.service.d"

  sudo -n tee "$override_root/ah-bootstrap-from-carrier.service.d/10-local-ah.conf" >/dev/null <<'UNIT'
[Unit]
After=cloud-config.service
ConditionPathExists=
Wants=cloud-config.service

[Service]
ExecStart=
# The recipe backend's /run drop-in owns the carrierless build exception.
# This persistent stale-image repair must remain strict after image capture.
ExecStart=/usr/local/bin/ah server bootstrap-from-carrier
Environment=AH_BOOTSTRAP_JSON_PATH=/var/lib/ah/enrollment-daemon/bootstrap.json
Environment=HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime
Environment=XDG_DATA_HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime/.local/share
Environment=XDG_STATE_HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime/.local/state
Environment=XDG_CACHE_HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime/.cache
ProtectHome=false
ReadWritePaths=
ReadWritePaths=/var/lib/ah /var/lib/cloud
UNIT

  sudo -n tee "$override_root/ah-enrollment-daemon.service.d/10-local-ah.conf" >/dev/null <<UNIT
[Service]
ExecStart=
ExecStart=/usr/local/bin/ah server enrollment-agent --state-dir /var/lib/ah/enrollment-daemon --idle-shutdown never
Environment=PATH=/usr/local/bin:/home/agent/.nix-profile/bin:/home/agent/.local/bin:/nix/var/nix/profiles/default/bin:/run/wrappers/bin:/run/current-system/sw/bin:/bin:/usr/bin
Environment=AGENTFS_INTERPOSE_SOCKET=/var/lib/agentfs-daemon/agentfs.sock
Environment=AH_NIX_DEVSHELL=$runtime_nix_devshell
Environment=AH_AGENT_NIX_DEVSHELL=$runtime_nix_devshell
Environment=AH_AGENT_NIX_DEVELOP=$runtime_nix_develop
NoNewPrivileges=false
# Cached Layer-2 images may still carry ProtectHome=true, which hides
# /home/agent from ExecuteAgent credential staging. Keep the stale unit
# repaired even before the base image is rebuilt.
ProtectHome=tmpfs
StateDirectory=
StateDirectory=ah/enrollment-daemon
ReadWritePaths=
ReadWritePaths=/var/lib/ah/enrollment-daemon /home/agent
BindPaths=
BindPaths=/home/agent
SystemCallFilter=
SystemCallFilter=@system-service @chown
SystemCallFilter=~@resources
CapabilityBoundingSet=CAP_CHOWN CAP_DAC_OVERRIDE CAP_SETUID CAP_SETGID
AmbientCapabilities=CAP_CHOWN
UNIT

  sudo -n install -d -m 0755 /etc/sudoers.d
  {
    echo 'Defaults:ah-enroll env_keep += "PATH PWD NIX_CONFIG NIX_SSL_CERT_FILE SSL_CERT_FILE AH_NIX_DEVSHELL AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP AGENTFS_INTERPOSE_SOCKET AGENTFS_INTERPOSE_EXE AGENTFS_INTERPOSE_RUNTIME_DIR AGENTFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES OPENAI_API_BASE OPENAI_BASE_URL HTTP_PROXY HTTPS_PROXY NO_PROXY"'
    echo 'ah-enroll ALL=(root) NOPASSWD: SETENV: /usr/local/bin/ah --log-file /dev/null server drop-privs-exec *'
  } | sudo -n tee /etc/sudoers.d/ah-enroll-local-ah >/dev/null
  sudo -n chmod 0440 /etc/sudoers.d/ah-enroll-local-ah

  sudo -n systemctl daemon-reload || true
  sudo -n systemctl reset-failed ah-bootstrap-from-carrier.service ah-enrollment-daemon.service || true
  if systemctl is-enabled --quiet ah-enrollment-daemon.service; then
    sudo -n systemctl restart ah-enrollment-daemon.service || true
  fi
}

ah_linux_vm_install_agentfs_daemon_systemd_override() {
  local build_policy="${1:-build}"
  if [[ "$BASE_FLAVOR" != "nixos" ]]; then
    return 0
  fi
  if ! command -v systemctl >/dev/null 2>&1 || [[ ! -d /run/systemd/system ]]; then
    return 0
  fi
  if ! ah_project_can_sudo; then
    echo "WARN: sudo unavailable; cannot repair agentfs-daemon.service" >&2
    return 0
  fi

  local daemon_source="${AH_HOST_AGENTFS_DAEMON_BINARY:-/tmp/ah-vm-build/host-agentfs-daemon}"
  if [[ ! -x "$daemon_source" && -x "$SOURCE_TARGET_ROOT/debug/agentfs-daemon" ]]; then
    daemon_source="$SOURCE_TARGET_ROOT/debug/agentfs-daemon"
  fi

  if [[ ! -x "$daemon_source" ]]; then
    if [[ "$build_policy" == "no-build" ]]; then
      echo ">>> host-built agentfs-daemon missing; deferring in-VM build until after nix develop warmup" >&2
      return 0
    fi
    echo ">>> building agentfs-daemon for in-VM service repair" >&2
    ah_project_run_devshell_command cargo build -p agentfs-daemon --locked
    daemon_source="$TARGET_ROOT/debug/agentfs-daemon"
  fi

  if [[ ! -x "$daemon_source" ]]; then
    echo "FAIL: agentfs-daemon binary unavailable after build at '$daemon_source'" >&2
    return 6
  fi

  echo ">>> installing agentfs-daemon from $daemon_source" >&2
  local override_root=""
  if ! override_root="$(ah_linux_vm_systemd_override_root agentfs-daemon)"; then
    if [[ "$build_policy" == "no-build" ]]; then
      return 0
    fi
    echo "FAIL: no writable systemd override root for agentfs-daemon repair" >&2
    return 6
  fi

  local agentfs_group=root
  if getent group ah-enroll-client >/dev/null 2>&1; then
    agentfs_group=ah-enroll-client
  fi

  sudo -n install -d -m 0755 /usr/local/bin
  sudo -n install -m 0755 "$daemon_source" /usr/local/bin/agentfs-daemon
  sudo -n install -d -o root -g "$agentfs_group" -m 2750 /var/lib/agentfs-daemon
  sudo -n install -d -o root -g root -m 0750 /var/lib/agentfs-daemon/backstore
  sudo -n install -d -m 0755 "$override_root/agentfs-daemon.service.d"
  sudo -n tee "$override_root/agentfs-daemon.service.d/10-local-agentfs-daemon.conf" >/dev/null <<'UNIT'
[Service]
ExecStart=
ExecStartPre=/run/current-system/sw/bin/sh -c 'agentfs_group=root; if /run/current-system/sw/bin/getent group ah-enroll-client >/dev/null 2>&1; then agentfs_group=ah-enroll-client; fi; /run/current-system/sw/bin/install -d -o root -g "$agentfs_group" -m 2750 /var/lib/agentfs-daemon; /run/current-system/sw/bin/install -d -o root -g root -m 0750 /var/lib/agentfs-daemon/backstore; /run/current-system/sw/bin/rm -f /var/lib/agentfs-daemon/agentfs.sock'
ExecStart=/usr/local/bin/agentfs-daemon /var/lib/agentfs-daemon/agentfs.sock --backstore-mode HostFs --backstore-root /var/lib/agentfs-daemon/backstore
UMask=0007
UNIT

  ah_linux_vm_agentfs_systemctl "$build_policy" "daemon-reload" daemon-reload
  ah_linux_vm_agentfs_systemctl "$build_policy" "reset-failed" reset-failed agentfs-daemon.service
  ah_linux_vm_agentfs_systemctl "$build_policy" "enable/start" enable --now agentfs-daemon.service
  ah_linux_vm_agentfs_systemctl "$build_policy" "active check" is-active --quiet agentfs-daemon.service

  if [[ "$build_policy" == "no-build" ]]; then
    if ! sudo -n test -S /var/lib/agentfs-daemon/agentfs.sock 2>/dev/null; then
      echo "WARN: deferring strict agentfs-daemon socket verification until after nix develop warmup" >&2
    fi
    return 0
  fi

  sudo -n test -S /var/lib/agentfs-daemon/agentfs.sock
  if id ah-enroll >/dev/null 2>&1; then
    sudo -n -u ah-enroll test -w /var/lib/agentfs-daemon/agentfs.sock
  fi
}

if [[ "$PROJECT_ROOT" == "$SOURCE_ROOT" ]]; then
  echo "FAIL: Linux VM project build root must not be the mounted source root" >&2
  echo "      source/build root: $PROJECT_ROOT" >&2
  exit 2
fi

if [[ ! -r "$COMMON" ]]; then
  echo "FAIL: shared project bootstrap component missing at '$COMMON'" >&2
  exit 2
fi
# shellcheck source=scripts/dev-vm/stages/agent-harbor-project-common.sh
source "$COMMON"

echo "==> [Linux VM bootstrap] starting on $(hostname) as $USER_NAME" >&2
echo "    base flavor:  $BASE_FLAVOR" >&2
echo "    source root:  $SOURCE_ROOT" >&2
echo "    project root: $PROJECT_ROOT" >&2

if [[ "$DEPENDENCIES_PRIMED" == "1" ]]; then
  # Dependency-first provisioning has already materialized the frozen carrier
  # at PROJECT_ROOT. SOURCE_ROOT is intentionally still the bounded warmup
  # context and is not a Git repository; cloning or fetching from it would
  # either fail or destroy the carrier's exact staged/unstaged state.
  ah_project_verify_source_root "$PROJECT_ROOT"
  if [[ ! -e "$PROJECT_ROOT/platform/.git" ]]; then
    echo "FAIL: platform submodule is not available at '$PROJECT_ROOT/platform'" >&2
    exit 2
  fi
else
  ah_project_checkout_from_source "$SOURCE_ROOT" "$PROJECT_ROOT" 1
fi
cd "$PROJECT_ROOT"
if [[ "$DEPENDENCIES_PRIMED" == "1" ]] &&
  [[ "$(cat .ah-layer3-dependencies-primed 2>/dev/null || true)" != "ah-layer3-dependencies/v1" ]]; then
  echo "FAIL: dependency-first Layer-3 marker is missing or invalid" >&2
  exit 2
fi

if ! command -v ah >/dev/null 2>&1; then
  echo "FAIL: 'ah' not on PATH; Layer-2 Linux VM base must ship it" >&2
  exit 3
fi
echo "    ah:     $(command -v ah || echo '(missing)')" >&2
ah --version >&2

HOST_AH="${AH_HOST_AH_BINARY:-/tmp/ah-vm-build/host-ah}"
if [[ ! -x "$HOST_AH" && -x "$SOURCE_TARGET_ROOT/debug/ah" ]]; then
  HOST_AH="$SOURCE_TARGET_ROOT/debug/ah"
fi
if [[ -x "$HOST_AH" ]]; then
  BAKED_AH_VER="$(ah --version 2>/dev/null || echo unknown)"
  echo ">>> installing host build of ah from $HOST_AH (baked was: $BAKED_AH_VER)" >&2
  sudo -n install -d -m 0755 /usr/local/bin
  sudo -n install -m 0755 "$HOST_AH" /usr/local/bin/ah
  hash -r 2>/dev/null || true
  echo "    ah:     $(command -v ah) (after host override)" >&2
  ah --version >&2
  ah_linux_vm_install_local_ah_systemd_overrides
else
  echo "WARN: host-built ah missing; keeping base-image binary" >&2
fi
ah_project_install_agentfs_interpose_shim "$SOURCE_ROOT"
ah_linux_vm_install_agentfs_daemon_systemd_override no-build

if [[ "$BASE_FLAVOR" != "ubuntu" ]]; then
  if ! command -v nix >/dev/null 2>&1; then
    echo "FAIL: '$BASE_FLAVOR' Linux VM flavor requires nix on PATH" >&2
    exit 4
  fi
  ah_project_source_nix_profiles "$USER_HOME" || true
  echo "    nix:    $(command -v nix) ($(nix --version 2>&1 | head -1))" >&2

  ah_linux_vm_ensure_nix_cache_trust

  if [[ -x "$USER_HOME/.local/bin/setup-nix-substituters" ]]; then
    "$USER_HOME/.local/bin/setup-nix-substituters"
  fi

  if [[ -f flake.nix ]]; then
    if [[ "$DEPENDENCIES_PRIMED" != "1" ]]; then
      echo ">>> warming nix develop..." >&2
      ah_project_warm_nix_develop "$PROJECT_ROOT"
      ah_project_install_cached_devshell "$PROJECT_ROOT"
    fi
    ah_project_verify_cached_devshell_agent_clis
    ah_linux_vm_install_agentfs_daemon_systemd_override
  else
    echo "FAIL: no flake.nix at $PROJECT_ROOT" >&2
    exit 5
  fi
else
  echo "    nix:    intentionally absent for ubuntu flavor" >&2
fi

if [[ -f package.json && -f yarn.lock && "$DEPENDENCIES_PRIMED" != "1" ]]; then
  nix_required=1
  if [[ "$BASE_FLAVOR" == "ubuntu" ]]; then
    nix_required=0
  fi
  ah_project_yarn_install "$PROJECT_ROOT" "$nix_required"
fi

echo ">>> [Linux VM bootstrap] verification" >&2
if [[ "$BASE_FLAVOR" != "ubuntu" ]]; then
  ah_project_run_devshell_command true >/dev/null
  echo "    development environment: usable" >&2
  ah_project_verify_devshell_agent_clis
fi
if [[ -f package.json && -f yarn.lock ]]; then
  if [[ ! -f node_modules/.yarn-state.yml ]]; then
    echo "FAIL: node_modules/.yarn-state.yml missing after yarn install" >&2
    exit 7
  fi
  echo "    node_modules: populated" >&2
fi

case "$0" in
*/*) stage_action_dir=${0%/*} ;;
*) stage_action_dir=. ;;
esac
STAGE_STATE="$stage_action_dir/check.sh"
if [[ -x "$STAGE_STATE" ]]; then
  "$STAGE_STATE" record "$0"
fi
echo "==> [Linux VM bootstrap] done." >&2
