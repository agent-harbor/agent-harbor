#!/bin/sh
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Post-installation script for agent-harbor packages.
#
# Note: Native package payloads are staged as versioned activation-store data.
# The AgentHarborFS interpose shim is a deliberate shared-library payload and must
# remain side-by-side with the version that live sandboxed processes loaded.
#
# M21: This script now handles systemd service setup for ah-fs-snapshots-daemon.

set -eu

activation_store="${AH_ACTIVATION_STORE:-/var/lib/agent-harbor}"
package_source_root="${AH_PACKAGE_SOURCE_ROOT:-/usr/lib/agent-harbor/pkg}"
runtime_channel="${AH_NFPM_RUNTIME_CHANNEL:-native-linux}"

bootstrap_package_script_environment() {
  # Alpine apk maintainer scripts run with a sanitized environment that omits
  # HOME, USER, LOGNAME, and XDG_STATE_HOME. The activation command may need
  # those variables when it starts a successor daemon, so provide conservative
  # defaults matching the script's effective user.
  if [ -z "${HOME:-}" ]; then
    script_home=""
    if command -v getent >/dev/null 2>&1; then
      script_home="$(getent passwd "$(id -u)" 2>/dev/null | cut -d: -f6 || true)"
    fi
    if [ -z "$script_home" ] && [ "$(id -u)" = "0" ]; then
      script_home="/root"
    fi
    if [ -z "$script_home" ]; then
      script_home="/tmp"
    fi
    HOME="$script_home"
    export HOME
  fi

  if [ -z "${USER:-}" ]; then
    USER="$(id -un 2>/dev/null || printf 'user')"
    export USER
  fi

  if [ -z "${LOGNAME:-}" ]; then
    LOGNAME="$USER"
    export LOGNAME
  fi

  if [ -z "${XDG_STATE_HOME:-}" ]; then
    XDG_STATE_HOME="${HOME}/.local/state"
    export XDG_STATE_HOME
  fi
}

merge_missing_package_files() {
  source_dir="$1"
  target_dir="$2"

  mkdir -p "$target_dir"
  (
    cd "$source_dir"
    find . -mindepth 1 -print
  ) | while IFS= read -r relative_path; do
    source_path="${source_dir}/${relative_path}"
    target_path="${target_dir}/${relative_path}"

    if [ -d "$source_path" ] && [ ! -L "$source_path" ]; then
      mkdir -p "$target_path"
    elif [ ! -e "$target_path" ] && [ ! -L "$target_path" ]; then
      mkdir -p "$(dirname "$target_path")"
      cp -a "$source_path" "$target_path"
    fi
  done
}

detect_package_source_dir() {
  if [ -n "${AH_NFPM_INSTALLED_VERSION_DIR:-}" ]; then
    printf '%s\n' "$AH_NFPM_INSTALLED_VERSION_DIR"
    return 0
  fi

  if [ -n "${AH_NFPM_VERSION:-}" ]; then
    printf '%s/%s\n' "$package_source_root" "$AH_NFPM_VERSION"
    return 0
  fi

  if [ ! -d "$package_source_root" ]; then
    return 1
  fi

  find "$package_source_root" -mindepth 1 -maxdepth 1 -type d 2>/dev/null |
    sort |
    tail -n 1
}

activate_installed_version() {
  source_dir="$(detect_package_source_dir || true)"
  if [ -z "${source_dir:-}" ] || [ ! -d "$source_dir" ]; then
    echo "Agent Harbor package source root not found; skipping installed-version activation."
    return 0
  fi

  version_id="${AH_NFPM_VERSION:-$(basename "$source_dir")}"
  version_dir="${activation_store}/versions/${version_id}"

  if [ ! -d "$version_dir" ]; then
    staging_parent="${activation_store}/.staging"
    staging_dir="${staging_parent}/nfpm-${version_id}.$$"
    mkdir -p "${activation_store}/versions" "$staging_parent"
    rm -rf "$staging_dir"
    mkdir -p "$staging_dir"
    cp -a "${source_dir}/." "$staging_dir/"
    mv "$staging_dir" "$version_dir"
  else
    merge_missing_package_files "$source_dir" "$version_dir"
  fi

  ah_bin="${AH_NFPM_AH_BIN:-${version_dir}/bin/ah}"
  if [ ! -x "$ah_bin" ]; then
    echo "Agent Harbor staged payload does not contain executable bin/ah: ${ah_bin}; skipping activation."
    return 0
  fi

  set -- daemon activate-installed-version \
    --installed-version-dir "$version_dir" \
    --storage-mode managed \
    --version-id "$version_id" \
    --activation-store "$activation_store" \
    --runtime-channel "$runtime_channel"

  if [ -n "${AH_NFPM_DAEMON_PID_FILE:-}" ]; then
    set -- "$@" --pid-file "$AH_NFPM_DAEMON_PID_FILE"
  fi
  if [ -n "${AH_NFPM_DAEMON_CONTROL_SOCK:-}" ]; then
    set -- "$@" --control-sock "$AH_NFPM_DAEMON_CONTROL_SOCK"
  fi

  "$ah_bin" "$@"
}

bootstrap_package_script_environment
activate_installed_version

# Reload systemd to pick up the new service file (if systemd is available)
# The daemon-reload is necessary after installing new service files.
# See: https://www.freedesktop.org/software/systemd/man/systemctl.html#daemon-reload
if command -v systemctl >/dev/null 2>&1; then
  # Check if systemd is running (not just installed)
  # This handles chroot/container environments where systemctl exists but systemd isn't PID 1
  # AH_NFPM_SYSTEMD_RUNTIME_DIR is test-only and defaults to systemd's normal runtime marker.
  systemd_runtime_dir="${AH_NFPM_SYSTEMD_RUNTIME_DIR:-/run/systemd/system}"
  systemd_service_file="${AH_NFPM_SYSTEMD_SERVICE_FILE:-/usr/lib/systemd/system/ah-fs-snapshots-daemon.service}"
  if [ -d "$systemd_runtime_dir" ] && [ -f "$systemd_service_file" ]; then
    systemctl daemon-reload || true

    # Inform the user how to enable and start the service
    # We don't enable/start automatically to avoid unexpected behavior
    echo ""
    echo "The ah-fs-snapshots-daemon systemd service has been installed."
    echo "To enable and start it, run:"
    echo "  sudo systemctl enable ah-fs-snapshots-daemon"
    echo "  sudo systemctl start ah-fs-snapshots-daemon"
    echo ""
  fi
fi

exit 0
