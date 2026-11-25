#!/bin/sh
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Pre-removal script for agent-harbor packages.
#
# Note: Core binaries are statically linked, so no cleanup is needed.

is_final_removal() {
  case "${1:-}" in
  "" | remove | purge | 0)
    return 0
    ;;
  upgrade | failed-upgrade | abort-upgrade | deconfigure | 1)
    return 1
    ;;
  *)
    # Some nFPM backends with separate upgrade hooks pass no standardized
    # remove action, or pass package-version arguments, for final removal.
    return 0
    ;;
  esac
}

# Stop and disable the ah-fs-snapshots-daemon systemd service only during final
# package removal. Package upgrades must not stop long-running Agent Harbor
# services or runner payloads; see Debian maintainer-script upgrade calls and
# RPM preun `$1 == 0` final erase guidance:
# https://www.debian.org/doc/debian-policy/ch-maintainerscripts.html
# https://docs.redhat.com/en/documentation/red_hat_enterprise_linux/8/html/packaging_and_distributing_software/advanced-topics
if is_final_removal "$@"; then
  if command -v systemctl >/dev/null 2>&1; then
    # Check if systemd is running (not just installed). This handles
    # chroot/container environments where systemctl exists but systemd is not
    # PID 1. AH_NFPM_SYSTEMD_RUNTIME_DIR is test-only and defaults to systemd's
    # normal runtime marker.
    systemd_runtime_dir="${AH_NFPM_SYSTEMD_RUNTIME_DIR:-/run/systemd/system}"
    if [ -d "$systemd_runtime_dir" ]; then
      # Use --no-block to avoid waiting for the stop to complete.
      systemctl stop ah-fs-snapshots-daemon 2>/dev/null || true

      # Disable the service so it does not try to start on boot after removal.
      systemctl disable ah-fs-snapshots-daemon 2>/dev/null || true
    fi
  fi

  # The same for the OpenRC service only the .apk installs (IS-M6): stop it,
  # and take it out of every runlevel, so no runlevel keeps a link to an init
  # script the removal deletes. apk runs this hook (.pre-deinstall) only on
  # removal; an upgrade runs .pre-upgrade instead
  # (https://wiki.alpinelinux.org/wiki/APKBUILD_Reference#install).
  # AH_NFPM_OPENRC_SERVICE_FILE is test-only (tests/nfpm_openrc_service_test.py).
  openrc_service_file="${AH_NFPM_OPENRC_SERVICE_FILE:-/etc/init.d/ah-fs-snapshots-daemon}"
  if [ -f "$openrc_service_file" ] && command -v rc-service >/dev/null 2>&1; then
    rc-service ah-fs-snapshots-daemon stop 2>/dev/null || true
    rc-update --all del ah-fs-snapshots-daemon 2>/dev/null || true
  fi
fi

# Remove the uninstalling user's per-user login registration.
#
# Packaging.md §"Installed Services vs. Activated Modes": a postinstall MUST NOT
# register a login item, and uninstall MUST remove one, "since nothing else
# will". The asymmetry is deliberate — the registration is written by
# `ah server autostart enable` / `ah-background install` under the user's own
# ~/.config, so nothing in the package's file list covers it and it would
# otherwise survive as a unit pointing at a binary that is gone.
#
# Only the *uninstalling* user's registration is removed. Walking every home
# directory on the machine would be a package deciding something for accounts
# whose owners did not run this command.
if is_final_removal "$@"; then
  # $SUDO_USER is the human who ran `sudo apt remove`; $AH_UNINSTALL_HOME is the
  # test seam. Fall back to $HOME only when there is no sudo indirection, so a
  # root-owned $HOME does not stand in for a real user's profile.
  uninstall_home="${AH_UNINSTALL_HOME:-}"
  if [ -z "$uninstall_home" ] && [ -n "${SUDO_USER:-}" ]; then
    uninstall_home=$(eval echo "~${SUDO_USER}")
  fi
  # Only fall back to $HOME when this really is a package removal running as
  # root. Without the euid guard, a maintainer-script test invoked by a
  # developer would delete that developer's own login items.
  if [ -z "$uninstall_home" ] && [ -z "${SUDO_USER:-}" ] && [ "$(id -u)" = "0" ]; then
    uninstall_home="${HOME:-}"
  fi

  if [ -n "$uninstall_home" ] && [ -d "$uninstall_home" ]; then
    unit_dir="${XDG_CONFIG_HOME:-$uninstall_home/.config}/systemd/user"
    # agent-harbor-tier1 is the background process's registration from before
    # it was renamed (ah-tier1 -> ah-background). The background process's
    # enable link is under graphical-session.target.wants when it was
    # registered from a session with that target, else under
    # default.target.wants (specs/Agent-Harbor-GUI.md, "Background Process
    # Login Start From an AppImage", rule 4); both are removed.
    for unit in agent-harbor-daemon.service agent-harbor-background.service agent-harbor-tier1.service; do
      rm -f "$unit_dir/$unit" 2>/dev/null || true
      rm -f "$unit_dir/default.target.wants/$unit" 2>/dev/null || true
      rm -f "$unit_dir/graphical-session.target.wants/$unit" 2>/dev/null || true
    done
    # macOS profiles can exist on a machine served by these archives too
    # (Homebrew on Linux aside, the cask's `zap` covers the normal path); the
    # LaunchAgents are cheap to clear and harmless when absent.
    for label in com.agent-harbor.daemon com.agent-harbor.background com.agent-harbor.tier1; do
      rm -f "$uninstall_home/Library/LaunchAgents/$label.plist" 2>/dev/null || true
    done
  fi
fi

# The AppArmor profile postinstall.sh copied in (BPP-M2p): no package owns
# it, so the final removal unloads it from the running kernel and deletes it,
# as electron-builder's after-remove.tpl does
# (https://wiki.debian.org/AppArmor/HowToUse). An upgrade keeps it: the new
# version's postinstall replaces it. AH_NFPM_APPARMOR_DIR is a test seam.
if is_final_removal "$@" && [ "$(id -u)" = "0" ]; then
  apparmor_profile="${AH_NFPM_APPARMOR_DIR:-/etc/apparmor.d}/agent-harbor"
  if [ -f "$apparmor_profile" ]; then
    if command -v apparmor_status >/dev/null 2>&1 && apparmor_status --enabled >/dev/null 2>&1 &&
      ! { [ -x /usr/bin/ischroot ] && /usr/bin/ischroot; } && command -v apparmor_parser >/dev/null 2>&1; then
      apparmor_parser --remove "$apparmor_profile" >/dev/null 2>&1 || true
    fi
    rm -f "$apparmor_profile" 2>/dev/null || true
  fi
fi

# Clean up any legacy ld.so.conf file from older package versions
rm -f /etc/ld.so.conf.d/agent-harbor.conf 2>/dev/null || true

exit 0
