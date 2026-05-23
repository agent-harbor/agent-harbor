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
fi

# Clean up any legacy ld.so.conf file from older package versions
rm -f /etc/ld.so.conf.d/agent-harbor.conf 2>/dev/null || true

exit 0
