#!/bin/sh
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Pre-removal script for agent-harbor packages.
#
# Note: Core binaries are statically linked, so no cleanup is needed.
#
# M21: This script now handles stopping the ah-fs-snapshots-daemon service before removal.

# Stop and disable the ah-fs-snapshots-daemon systemd service (if running)
# This must happen before the binary and service file are removed.
# See: https://www.freedesktop.org/software/systemd/man/systemctl.html
if command -v systemctl >/dev/null 2>&1; then
  # Check if systemd is running (not just installed)
  # This handles chroot/container environments where systemctl exists but systemd isn't PID 1
  if [ -d /run/systemd/system ]; then
    # Stop the service if it's running
    # Use --no-block to avoid waiting for the stop to complete (faster uninstall)
    systemctl stop ah-fs-snapshots-daemon 2>/dev/null || true

    # Disable the service so it doesn't try to start on boot after removal
    systemctl disable ah-fs-snapshots-daemon 2>/dev/null || true
  fi
fi

# Clean up any legacy ld.so.conf file from older package versions
rm -f /etc/ld.so.conf.d/agent-harbor.conf 2>/dev/null || true

exit 0
