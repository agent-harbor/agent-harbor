#!/usr/bin/env -S bash -p
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Linux VM wrapper for the agent-harbor Layer-3 project image. Keep this
# file focused on VM substrate details: source-share location, optional
# host-built `ah` injection, and Linux service/user assumptions. Shared
# project setup belongs in `agent-harbor-project-common.sh`.

set -euo pipefail

# Keep this bootstrap byte-for-byte synchronized with both Agent Harbor
# finalizers. It cannot live in checkout-controlled project-common code because
# inherited Bash functions must be removed before any trust-boundary command or
# later shell-script executable runs. Privileged Bash prevents initial import;
# the fixed `env` re-exec also removes raw function and shell-startup entries so
# descendants cannot import them again, while preserving operational state such
# as Nix paths, interposition variables, and recipe inputs.
ah_provider_sanitize_exported_functions() {
  local env_bin=""
  local candidate environment_entry environment_name
  local -a unset_arguments=()

  for candidate in \
    /usr/bin/env \
    /bin/env \
    /run/current-system/sw/bin/env \
    /nix/var/nix/profiles/default/bin/env; do
    if [[ -f "$candidate" && -x "$candidate" ]]; then
      env_bin="$candidate"
      break
    fi
  done
  if [[ -z "$env_bin" ]]; then
    echo "trusted environment sanitization tooling is unavailable" >&2
    return 1
  fi

  while IFS= read -r environment_entry; do
    environment_name="${environment_entry%%=*}"
    case "$environment_name" in
    BASH_ENV | ENV | SHELLOPTS | BASHOPTS | CDPATH | GLOBIGNORE | BASH_FUNC_*%%)
      unset_arguments+=(-u "$environment_name")
      ;;
    esac
  done < <("$env_bin")

  if ((${#unset_arguments[@]} > 0)); then
    exec "$env_bin" "${unset_arguments[@]}" \
      "$BASH" --noprofile --norc -p "$0" "$@"
  fi
}

ah_provider_sanitize_exported_functions "$@" || exit 1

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
FROZEN_CHECKOUT_MATERIALIZED="${AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED:-0}"
BOUNDARY_COMMAND_PATH="/usr/local/sbin:/usr/local/bin:/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:/usr/sbin:/usr/bin:/sbin:/bin"
AH_COMMAND_PATH="/usr/local/bin:$USER_HOME/.nix-profile/bin:$USER_HOME/.local/bin:/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:/usr/bin:/bin"
COMMON="$SOURCE_ROOT/scripts/dev-vm/stages/agent-harbor-project-common.sh"
if [[ ! -r "$COMMON" && -r /tmp/ah-vm-build/scripts/dev-vm/stages/agent-harbor-project-common.sh ]]; then
  COMMON=/tmp/ah-vm-build/scripts/dev-vm/stages/agent-harbor-project-common.sh
fi

# Resolve only executable filesystem entries under the provider's fixed path.
# A PATH-scoped `command -v` can return an inherited Bash function and cause a
# later bare-name invocation to execute project-controlled code.
ah_linux_vm_boundary_executable() {
  local name="$1"
  local search_path="${2:-$BOUNDARY_COMMAND_PATH}"
  local remaining="$search_path"
  local directory candidate

  while :; do
    if [[ "$remaining" == *:* ]]; then
      directory="${remaining%%:*}"
      remaining="${remaining#*:}"
    else
      directory="$remaining"
      remaining=""
    fi
    candidate="$directory/$name"
    if [[ -f "$candidate" && -x "$candidate" ]]; then
      printf '%s\n' "$candidate"
      return 0
    fi
    [[ -n "$remaining" ]] || return 1
  done
}

ah_linux_vm_project_roots_are_equal() {
  if [[ "$SOURCE_ROOT" == "$PROJECT_ROOT" ]]; then
    return 0
  fi
  [[ -d "$SOURCE_ROOT" && -d "$PROJECT_ROOT" ]] || return 1
  [[ "$(cd "$SOURCE_ROOT" && pwd -P)" == "$(cd "$PROJECT_ROOT" && pwd -P)" ]]
}

# This guard intentionally remains local to the provider-delivered stage
# action and runs before COMMON is sourced. Sharing it through the checkout's
# project-common helper would move the isolation decision behind
# project-controlled code. It may be deduplicated only into another
# provider-delivered, ownership-validated action that is available here first.
ah_linux_vm_require_materialized_checkout() {
  if [[ "$DEPENDENCIES_PRIMED" != "1" || "$FROZEN_CHECKOUT_MATERIALIZED" != "1" ]]; then
    echo "dependency-first Layer-4 checkout flags are absent"
    return 1
  fi

  local marker="$PROJECT_ROOT/.ah-layer3-checkout-materialized"
  local marker_version marker_identity marker_extra marker_metadata marker_size stat_bin findmnt_bin
  if [[ ! -f "$marker" || -L "$marker" ]]; then
    echo "frozen-checkout materialization marker is missing or unsafe"
    return 1
  fi
  stat_bin="$(ah_linux_vm_boundary_executable stat)" || {
    echo "trusted mount-boundary inspection tooling is unavailable"
    return 1
  }
  findmnt_bin="$(ah_linux_vm_boundary_executable findmnt)" || {
    echo "trusted mount-boundary inspection tooling is unavailable"
    return 1
  }
  marker_version="ah-layer3-checkout-materialized/v1"
  marker_size=$((${#marker_version} + 66))
  marker_metadata="$("$stat_bin" -c '%u:%a:%s:%h' -- "$marker" 2>/dev/null)" || {
    echo "frozen-checkout materialization marker metadata is unreadable"
    return 1
  }
  if [[ "$marker_metadata" != "$EUID:600:$marker_size:1" ]]; then
    echo "frozen-checkout materialization marker owner, mode, size, or link count is unsafe"
    return 1
  fi
  if ! {
    IFS= read -r marker_version &&
      IFS= read -r marker_identity &&
      ! IFS= read -r marker_extra
  } <"$marker"; then
    echo "frozen-checkout materialization marker is unreadable or not newline-terminated"
    return 1
  fi
  if [[ "$marker_version" != "ah-layer3-checkout-materialized/v1" ]] ||
    [[ ! "$marker_identity" =~ ^[0-9a-f]{64}$ ]]; then
    echo "frozen-checkout materialization marker is invalid"
    return 1
  fi
  # The identity is deliberately not treated as an authentication token: no
  # second dynamic value available to this stage is more trusted than the
  # provider marker itself. Its bytes invalidate stage-state reuse; isolation
  # is established by the explicit dependency-first recipe flag, reserved
  # provider publication, and the mount-boundary check together.

  local project_real mount_root mount_real
  project_real="$(CDPATH= cd -- "$PROJECT_ROOT" && pwd -P)" || {
    echo "project root cannot be canonicalized"
    return 1
  }
  # `stat -c %m` infers boundaries from device IDs and misses bind mounts
  # whose source is on the same filesystem. findmnt reads the kernel mount
  # table, so the deepest bind/virtiofs/filesystem mount containing the
  # checkout remains visible even when PROJECT_ROOT is nested below it.
  mount_root="$("$findmnt_bin" --target "$project_real" --noheadings --first-only --output TARGET 2>/dev/null)" || {
    echo "source/build root mount boundary cannot be inspected"
    return 1
  }
  if [[ "$mount_root" != /* ]]; then
    echo "source/build root mount boundary is not absolute"
    return 1
  fi
  mount_real="$(CDPATH= cd -- "$mount_root" && pwd -P)" || {
    echo "source/build root mount boundary cannot be canonicalized"
    return 1
  }
  if [[ "$project_real" == "/" ]]; then
    echo "source/build root is the guest root mount point"
    return 1
  fi
  if [[ "$mount_real" == "/" ]]; then
    return 0
  fi
  case "$project_real" in
  "$mount_real" | "$mount_real"/*)
    echo "source/build root is on a non-root mounted filesystem at $mount_real"
    return 1
    ;;
  *)
    echo "source/build root mount boundary is inconsistent with its canonical path"
    return 1
    ;;
  esac
}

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

ah_linux_vm_agentharborfs_systemctl() {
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
    echo "WARN: agentharborfs-daemon $label failed (attempt $attempt/3, status $status)" >&2
    attempt=$((attempt + 1))
    sleep 2
  done

  if [[ "$build_policy" == "no-build" ]]; then
    echo "WARN: deferring strict agentharborfs-daemon verification until after nix develop warmup" >&2
    return 0
  fi

  echo "FAIL: agentharborfs-daemon $label failed after service repair" >&2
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
Environment=AGENTHARBORFS_INTERPOSE_SOCKET=/var/lib/agentharborfs-daemon/agentharborfs.sock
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
    echo 'Defaults:ah-enroll env_keep += "PATH PWD NIX_CONFIG NIX_SSL_CERT_FILE SSL_CERT_FILE AH_NIX_DEVSHELL AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP AGENTHARBORFS_INTERPOSE_SOCKET AGENTHARBORFS_INTERPOSE_EXE AGENTHARBORFS_INTERPOSE_RUNTIME_DIR AGENTHARBORFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES OPENAI_API_BASE OPENAI_BASE_URL HTTP_PROXY HTTPS_PROXY NO_PROXY"'
    echo 'ah-enroll ALL=(root) NOPASSWD: SETENV: /usr/local/bin/ah --log-file /dev/null server drop-privs-exec *'
  } | sudo -n tee /etc/sudoers.d/ah-enroll-local-ah >/dev/null
  sudo -n chmod 0440 /etc/sudoers.d/ah-enroll-local-ah

  sudo -n systemctl daemon-reload || true
  sudo -n systemctl reset-failed ah-bootstrap-from-carrier.service ah-enrollment-daemon.service || true
  if systemctl is-enabled --quiet ah-enrollment-daemon.service; then
    sudo -n systemctl restart ah-enrollment-daemon.service || true
  fi
}

ah_linux_vm_install_agentharborfs_daemon_systemd_override() {
  local build_policy="${1:-build}"
  if [[ "$BASE_FLAVOR" != "nixos" ]]; then
    return 0
  fi
  if ! command -v systemctl >/dev/null 2>&1 || [[ ! -d /run/systemd/system ]]; then
    return 0
  fi
  if ! ah_project_can_sudo; then
    echo "WARN: sudo unavailable; cannot repair agentharborfs-daemon.service" >&2
    return 0
  fi

  local daemon_source="${AH_HOST_AGENTHARBORFS_DAEMON_BINARY:-/tmp/ah-vm-build/host-agentharborfs-daemon}"
  if [[ ! -x "$daemon_source" && -x "$SOURCE_TARGET_ROOT/debug/agentharborfs-daemon" ]]; then
    daemon_source="$SOURCE_TARGET_ROOT/debug/agentharborfs-daemon"
  fi

  if [[ ! -x "$daemon_source" ]]; then
    if [[ "$build_policy" == "no-build" ]]; then
      echo ">>> host-built agentharborfs-daemon missing; deferring in-VM build until after nix develop warmup" >&2
      return 0
    fi
    echo ">>> building agentharborfs-daemon for in-VM service repair" >&2
    ah_project_run_devshell_command cargo build -p agentharborfs-daemon --locked
    daemon_source="$TARGET_ROOT/debug/agentharborfs-daemon"
  fi

  if [[ ! -x "$daemon_source" ]]; then
    echo "FAIL: agentharborfs-daemon binary unavailable after build at '$daemon_source'" >&2
    return 6
  fi

  echo ">>> installing agentharborfs-daemon from $daemon_source" >&2
  local override_root=""
  if ! override_root="$(ah_linux_vm_systemd_override_root agentharborfs-daemon)"; then
    if [[ "$build_policy" == "no-build" ]]; then
      return 0
    fi
    echo "FAIL: no writable systemd override root for agentharborfs-daemon repair" >&2
    return 6
  fi

  local agentharborfs_group=root
  if getent group ah-enroll-client >/dev/null 2>&1; then
    agentharborfs_group=ah-enroll-client
  fi

  sudo -n install -d -o root -g root -m 0755 /usr/local/bin
  sudo -n install -o root -g root -m 0755 \
    "$daemon_source" /usr/local/bin/agentharborfs-daemon
  sudo -n install -d -o root -g "$agentharborfs_group" -m 2750 /var/lib/agentharborfs-daemon
  sudo -n install -d -o root -g root -m 0750 /var/lib/agentharborfs-daemon/backstore
  # The setgid state directory propagates its bit to newly created children;
  # clear it explicitly so the root-only backstore remains exactly 0750.
  sudo -n chmod g-s /var/lib/agentharborfs-daemon/backstore
  sudo -n install -d -o root -g root -m 0755 "$override_root/multi-user.target.d"

  # A drop-in cannot create a unit that is absent from a stale Layer-2 image.
  # Install a complete compatibility unit at the highest-priority mutable
  # systemd location selected above. The target drop-in provides persistent
  # boot activation even when NixOS keeps /etc/systemd/system immutable and
  # systemctl can therefore only create a runtime enablement symlink.
  local unit_path="$override_root/agentharborfs-daemon.service"
  local unit_tmp=""
  unit_tmp="$(mktemp)"
  cat >"$unit_tmp" <<'UNIT'
[Unit]
Description=AgentHarborFS control-plane daemon (in-VM compatibility unit)
Documentation=https://github.com/blocksense-network/agent-harbor
After=local-fs.target
ConditionPathIsExecutable=/usr/local/bin/agentharborfs-daemon

[Service]
Type=simple
ExecStartPre=/run/current-system/sw/bin/sh -c 'agentharborfs_group=root; if /run/current-system/sw/bin/getent group ah-enroll-client >/dev/null 2>&1; then agentharborfs_group=ah-enroll-client; fi; /run/current-system/sw/bin/install -d -o root -g "$agentharborfs_group" -m 2750 /var/lib/agentharborfs-daemon; /run/current-system/sw/bin/install -d -o root -g root -m 0750 /var/lib/agentharborfs-daemon/backstore; /run/current-system/sw/bin/chmod g-s /var/lib/agentharborfs-daemon/backstore; /run/current-system/sw/bin/rm -f /var/lib/agentharborfs-daemon/agentharborfs.sock'
ExecStart=/usr/local/bin/agentharborfs-daemon /var/lib/agentharborfs-daemon/agentharborfs.sock --backstore-mode HostFs --backstore-root /var/lib/agentharborfs-daemon/backstore
User=root
Group=root
Restart=on-failure
RestartSec=5
UMask=0007
ProtectSystem=strict
ProtectHome=false
PrivateTmp=false
ReadWritePaths=/var/lib/agentharborfs-daemon /run
StandardOutput=journal
StandardError=journal
SyslogIdentifier=agentharborfs-daemon
Environment=RUST_LOG=info

[Install]
WantedBy=multi-user.target
UNIT
  if ! sudo -n install -o root -g root -m 0644 "$unit_tmp" "$unit_path"; then
    rm -f "$unit_tmp"
    echo "FAIL: cannot install root-owned agentharborfs-daemon compatibility unit at '$unit_path'" >&2
    return 6
  fi
  rm -f "$unit_tmp"

  local target_dropin="$override_root/multi-user.target.d/50-agentharborfs-daemon.conf"
  unit_tmp="$(mktemp)"
  cat >"$unit_tmp" <<'UNIT'
[Unit]
Wants=agentharborfs-daemon.service
UNIT
  if ! sudo -n install -o root -g root -m 0644 "$unit_tmp" "$target_dropin"; then
    rm -f "$unit_tmp"
    echo "FAIL: cannot install persistent agentharborfs-daemon target dependency at '$target_dropin'" >&2
    return 6
  fi
  rm -f "$unit_tmp"

  # Remove the obsolete bootstrap-owned drop-in. Leaving it in place would
  # append a second ExecStartPre to the complete compatibility unit.
  sudo -n rm -f \
    "$override_root/agentharborfs-daemon.service.d/10-local-agentharborfs-daemon.conf"

  ah_linux_vm_agentharborfs_systemctl "$build_policy" "daemon-reload" daemon-reload
  local loaded_fragment=""
  loaded_fragment="$(ah_linux_vm_agentharborfs_systemctl \
    "$build_policy" \
    "unit load check" \
    show --property=FragmentPath --value agentharborfs-daemon.service)"
  if [[ "$loaded_fragment" != "$unit_path" ]]; then
    if [[ "$build_policy" == "no-build" ]]; then
      echo "WARN: deferring strict agentharborfs-daemon unit-path verification until after nix develop warmup (loaded '$loaded_fragment', expected '$unit_path')" >&2
      return 0
    fi
    echo "FAIL: systemd loaded agentharborfs-daemon.service from '$loaded_fragment', expected '$unit_path'" >&2
    return 6
  fi
  ah_linux_vm_agentharborfs_systemctl "$build_policy" "reset-failed" reset-failed agentharborfs-daemon.service
  ah_linux_vm_agentharborfs_systemctl "$build_policy" "runtime enable" enable --runtime agentharborfs-daemon.service
  ah_linux_vm_agentharborfs_systemctl "$build_policy" "restart" restart agentharborfs-daemon.service
  ah_linux_vm_agentharborfs_systemctl "$build_policy" "enabled check" is-enabled --quiet agentharborfs-daemon.service
  ah_linux_vm_agentharborfs_systemctl "$build_policy" "active check" is-active --quiet agentharborfs-daemon.service

  if [[ "$build_policy" == "no-build" ]]; then
    if ! sudo -n test -S /var/lib/agentharborfs-daemon/agentharborfs.sock 2>/dev/null; then
      echo "WARN: deferring strict agentharborfs-daemon socket verification until after nix develop warmup" >&2
    fi
    return 0
  fi

  sudo -n test -S /var/lib/agentharborfs-daemon/agentharborfs.sock
  if "$id_bin" ah-enroll >/dev/null 2>&1; then
    sudo -n -u ah-enroll test -w /var/lib/agentharborfs-daemon/agentharborfs.sock
  fi
}

if ah_linux_vm_project_roots_are_equal; then
  equal_root_rejection=""
  if ! equal_root_rejection="$(ah_linux_vm_require_materialized_checkout)"; then
    echo "FAIL: Linux VM project build root may equal the source root only for a guest-local dependency-first Layer-4 checkout" >&2
    echo "      source/build root: $PROJECT_ROOT" >&2
    echo "      reason: $equal_root_rejection" >&2
    exit 2
  fi
fi

id_bin="$(ah_linux_vm_boundary_executable id)" || {
  echo "FAIL: trusted user identity tooling is unavailable" >&2
  exit 2
}
USER_NAME="$("$id_bin" -un)" || {
  echo "FAIL: current guest user identity cannot be resolved" >&2
  exit 2
}
if [[ ! "$USER_NAME" =~ ^[A-Za-z_][A-Za-z0-9_.-]*\$?$ || ${#USER_NAME} -gt 256 ]]; then
  echo "FAIL: current guest user identity is malformed" >&2
  exit 2
fi
AH_BIN="$(ah_linux_vm_boundary_executable ah "$AH_COMMAND_PATH")" || {
  echo "FAIL: provider-installed 'ah' executable is unavailable" >&2
  exit 3
}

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
  # at PROJECT_ROOT. The source variable can still name the bounded warmup
  # context, or the finalizer can explicitly identify PROJECT_ROOT itself as
  # the guest-local materialized checkout. Never clone or fetch in either case:
  # doing so would destroy the carrier's exact staged/unstaged state.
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

echo "    ah:     $AH_BIN" >&2
"$AH_BIN" --version >&2

HOST_AH="${AH_HOST_AH_BINARY:-/tmp/ah-vm-build/host-ah}"
if [[ ! -x "$HOST_AH" && -x "$SOURCE_TARGET_ROOT/debug/ah" ]]; then
  HOST_AH="$SOURCE_TARGET_ROOT/debug/ah"
fi
if [[ -x "$HOST_AH" ]]; then
  BAKED_AH_VER="$("$AH_BIN" --version 2>/dev/null || echo unknown)"
  echo ">>> installing host build of ah from $HOST_AH (baked was: $BAKED_AH_VER)" >&2
  sudo -n install -d -m 0755 /usr/local/bin
  sudo -n install -m 0755 "$HOST_AH" /usr/local/bin/ah
  hash -r 2>/dev/null || true
  AH_BIN=/usr/local/bin/ah
  [[ -f "$AH_BIN" && -x "$AH_BIN" ]] || {
    echo "FAIL: host ah override was not installed as an executable regular file" >&2
    exit 3
  }
  echo "    ah:     $AH_BIN (after host override)" >&2
  "$AH_BIN" --version >&2
  ah_linux_vm_install_local_ah_systemd_overrides
else
  echo "WARN: host-built ah missing; keeping base-image binary" >&2
fi
ah_project_install_agentharborfs_interpose_shim "$SOURCE_ROOT"
ah_linux_vm_install_agentharborfs_daemon_systemd_override no-build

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
    ah_linux_vm_install_agentharborfs_daemon_systemd_override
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
