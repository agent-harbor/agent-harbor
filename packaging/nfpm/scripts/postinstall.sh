#!/bin/sh
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Post-installation script for agent-harbor packages.
#
# Note: Core binaries (ah, agentfs-fuse, ah-fs-snapshots-daemon) are statically
# linked with musl, so no dynamic library configuration is needed.
#
# M21: This script now handles systemd service setup for ah-fs-snapshots-daemon.

# Reload systemd to pick up the new service file (if systemd is available)
# The daemon-reload is necessary after installing new service files.
# See: https://www.freedesktop.org/software/systemd/man/systemctl.html#daemon-reload
if command -v systemctl >/dev/null 2>&1; then
  # Check if systemd is running (not just installed)
  # This handles chroot/container environments where systemctl exists but systemd isn't PID 1
  # AH_NFPM_SYSTEMD_RUNTIME_DIR is test-only and defaults to systemd's normal runtime marker.
  systemd_runtime_dir="${AH_NFPM_SYSTEMD_RUNTIME_DIR:-/run/systemd/system}"
  if [ -d "$systemd_runtime_dir" ]; then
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
