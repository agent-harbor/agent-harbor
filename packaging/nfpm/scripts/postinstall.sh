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
# IS-M6: on Alpine it names the OpenRC steps for the same daemon instead, and
# asks a running daemon to hot-upgrade itself (idle re-exec).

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
    # A reflink (copy-on-write clone) where the filesystem supports it
    # (Btrfs, XFS, bcachefs; cp(1) --reflink=auto), else an ordinary copy:
    # the activated version is independent of the package files either way,
    # but a clone of the ~1 GB payload takes no space until either changes
    # (BPP-M2p size follow-up). busybox cp (Alpine) has no --reflink, so it is
    # probed first.
    if cp --reflink=auto /dev/null "${staging_parent}/.reflink-probe.$$" 2>/dev/null; then
      rm -f "${staging_parent}/.reflink-probe.$$"
      cp -a --reflink=auto "${source_dir}/." "$staging_dir/"
    else
      cp -a "${source_dir}/." "$staging_dir/"
    fi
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

# Connecting to the snapshot daemon's socket grants root-level snapshot,
# clone and mount operations, so it is limited to a dedicated group (see
# packaging/systemd/ah-fs-snapshots-daemon.socket). Membership is the
# operator's decision; the package only creates the empty group.
ensure_snapshot_daemon_group() {
  if [ "$(id -u)" != "0" ] || getent group agent-harbor >/dev/null 2>&1; then
    return 0
  fi
  if command -v groupadd >/dev/null 2>&1; then
    groupadd -r agent-harbor || true
  elif command -v addgroup >/dev/null 2>&1; then
    addgroup -S agent-harbor || true
  fi
}

# --- Desktop integration (BPP-M2p) ----------------------------------------
#
# electron-builder builds no Linux .deb or .rpm since BPP-M2p, so this package
# does what its after-install.tpl did for the app it carries
# (node_modules/app-builder-lib/templates/linux/; specs/Packaging.md § Package
# Hierarchy, PKG-AREQ10). Every step is best effort: a desktop integration
# failure never fails the install of the CLI. Only root changes the system;
# the maintainer-script tests run this file as a developer.

electron_relative="opt/agent-harbor/electron"
gui_launcher="${AH_NFPM_GUI_LAUNCHER:-/usr/bin/agent-harbor-gui}"
apparmor_dir="${AH_NFPM_APPARMOR_DIR:-/etc/apparmor.d}"

# Chromium's setuid sandbox helper (https://chromium.googlesource.com/chromium/src/+/main/docs/linux/suid_sandbox_development.md):
# setuid root only where unprivileged user namespaces do not work, else an
# ordinary executable, electron-builder's rule. Both copies are set: the
# activated one under versions/<v>/, which the desktop entry and `ah` start,
# and the package-source one the launcher falls back to.
set_chrome_sandbox_mode() {
  [ "$(id -u)" = "0" ] || return 0
  if [ -L /proc/self/ns/user ] && unshare --user true >/dev/null 2>&1; then
    mode=0755
  else
    mode=4755
  fi
  for sandbox in "$@"; do
    if [ -f "$sandbox" ] && [ ! -L "$sandbox" ]; then
      chown root:root "$sandbox" 2>/dev/null || true
      chmod "$mode" "$sandbox" 2>/dev/null || true
    fi
  done
}

# /usr/bin/agent-harbor-gui is a file of this package (the stable launcher,
# which runs the activated app). An upgrade from electron-builder's
# agent-harbor runs that package's removal script after this one, and it
# deletes the link it made (update-alternatives --remove, else rm -f). RPM's
# %posttrans and this script restore it from /usr/bin/ah, the same launcher.
restore_gui_launcher() {
  [ "$(id -u)" = "0" ] || return 0
  stable_launcher="${AH_NFPM_STABLE_LAUNCHER:-/usr/bin/ah}"
  if [ -f "$stable_launcher" ] && { [ -L "$gui_launcher" ] || [ ! -e "$gui_launcher" ]; }; then
    rm -f "$gui_launcher" 2>/dev/null || true
    cp -p "$stable_launcher" "$gui_launcher" 2>/dev/null || true
  fi
}

# The scheme handler (x-scheme-handler/agent-harbor) and the MIME cache. The
# distributions' file triggers usually do the same; running them here, as
# electron-builder's script did, covers the hosts without the triggers.
refresh_desktop_databases() {
  [ "$(id -u)" = "0" ] || return 0
  if command -v update-mime-database >/dev/null 2>&1; then
    update-mime-database /usr/share/mime >/dev/null 2>&1 || true
  fi
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database /usr/share/applications >/dev/null 2>&1 || true
  fi
}

# Ubuntu 24.04 restricts unprivileged user namespaces through AppArmor
# (kernel.apparmor_restrict_unprivileged_userns=1,
# https://ubuntu.com/blog/ubuntu-23-10-restricted-unprivileged-user-namespaces),
# so Electron's sandbox needs a profile that allows `userns`. Installed when
# AppArmor is enabled and the parser accepts the profile (abi/4.0: 24.04 and
# later; 22.04's parser refuses it, and the app runs there without one), as
# electron-builder does
# (https://wiki.debian.org/AppArmor/HowToUse#Dumping_profiles). The profile
# is copied, not owned by the package, so a host without abi/4.0 never has it.
install_apparmor_profile() {
  [ "$(id -u)" = "0" ] || return 0
  profile_source="$1"
  [ -f "$profile_source" ] || return 0
  command -v apparmor_status >/dev/null 2>&1 || return 0
  apparmor_status --enabled >/dev/null 2>&1 || return 0
  command -v apparmor_parser >/dev/null 2>&1 || return 0
  if ! apparmor_parser --skip-kernel-load --debug "$profile_source" >/dev/null 2>&1; then
    echo "Skipping the Agent Harbor AppArmor profile: this AppArmor does not support it."
    return 0
  fi
  mkdir -p "$apparmor_dir" && cp -f "$profile_source" "${apparmor_dir}/agent-harbor" || return 0
  # Loading a profile is meaningless in a chroot (an image being built).
  if ! { [ -x /usr/bin/ischroot ] && /usr/bin/ischroot; }; then
    apparmor_parser --replace --write-cache --skip-read-cache "${apparmor_dir}/agent-harbor" >/dev/null 2>&1 || true
  fi
}

# electron-builder's package installed /etc/apparmor.d/agent-harbor-gui for
# /opt/Agent Harbor/, which no package owns and nothing else removes. Only a
# profile that names that path is removed: a file of the same name that
# someone else wrote is left alone.
remove_stale_electron_builder_profile() {
  [ "$(id -u)" = "0" ] || return 0
  stale="${apparmor_dir}/agent-harbor-gui"
  if [ -f "$stale" ] && grep -q '/opt/Agent Harbor/' "$stale" 2>/dev/null; then
    if command -v apparmor_parser >/dev/null 2>&1; then
      apparmor_parser --remove "$stale" >/dev/null 2>&1 || true
    fi
    rm -f "$stale" 2>/dev/null || true
  fi
}

integrate_desktop() {
  [ -n "${source_dir:-}" ] && [ -d "$source_dir" ] || return 0
  set_chrome_sandbox_mode "${version_dir:-}/${electron_relative}/chrome-sandbox" \
    "${source_dir}/${electron_relative}/chrome-sandbox"
  restore_gui_launcher
  refresh_desktop_databases
  remove_stale_electron_builder_profile
  install_apparmor_profile "${source_dir}/share/agent-harbor/apparmor/agent-harbor"
}

bootstrap_package_script_environment
activate_installed_version
ensure_snapshot_daemon_group
integrate_desktop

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

    # Inform the user how to enable the socket-activated daemon.
    # We don't enable/start automatically to avoid unexpected behavior
    echo ""
    echo "The ah-fs-snapshots-daemon systemd units have been installed."
    echo "Allow trusted users to use it and enable its socket with:"
    echo "  sudo gpasswd -a <user> agent-harbor"
    echo "  sudo systemctl enable --now ah-fs-snapshots-daemon.socket"
    echo "Allow datasets with a drop-in for ah-fs-snapshots-daemon.service"
    echo "(see the comments in that unit); the daemon refuses all others."
    echo ""
  fi
fi

# OpenRC (IS-M6): only the .apk installs this init script, since Alpine runs
# OpenRC rather than systemd. Like the systemd branch above, the service is
# not added to a runlevel or started here: which users may reach the root
# daemon, and which datasets it may touch, are the operator's decisions, and
# until both are made the daemon would serve no one. busybox addgroup joins
# the group because Alpine has no gpasswd unless shadow is installed.
# install/install.sh prints the same steps on Alpine. The variable is a
# test-only seam (tests/nfpm_openrc_service_test.py).
openrc_service_file="${AH_NFPM_OPENRC_SERVICE_FILE:-/etc/init.d/ah-fs-snapshots-daemon}"
if [ -f "$openrc_service_file" ]; then
  echo ""
  echo "The ah-fs-snapshots-daemon OpenRC service has been installed."
  echo "Allow trusted users to use it, and start it now and at boot, with:"
  echo "  sudo addgroup <user> agent-harbor"
  echo "  sudo rc-update add ah-fs-snapshots-daemon default"
  echo "  sudo rc-service ah-fs-snapshots-daemon start"
  echo "Allow datasets in /etc/conf.d/ah-fs-snapshots-daemon (see the comments"
  echo "in /etc/init.d/ah-fs-snapshots-daemon); the daemon refuses all others."
  echo ""

  # Hot upgrade (specs/Daemon-Hot-Upgrades.md, "Under OpenRC: idle re-exec"):
  # current.json now names this version, so ask a running daemon to replace
  # its image with it at its first moment without live work. A stopped
  # service, a fresh install, a chroot or an image build has no daemon to ask,
  # and its next start runs this version anyway. `upgrade` waits up to 5
  # seconds and prints the outcome: replaced, deferred by live work, or (exit
  # 1) overdue, failed or not replaceable ("Deadline"). The outcome is printed
  # and never fails the package transaction: the old daemon keeps serving.
  if command -v rc-service >/dev/null 2>&1 &&
    rc-service -q ah-fs-snapshots-daemon status >/dev/null 2>&1; then
    rc-service ah-fs-snapshots-daemon upgrade || true
  fi
fi

exit 0
