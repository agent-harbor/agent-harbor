#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

echo "==> Installing Agent Harbor to Nix profile from local source..."
nix profile install .#agent-harbor

# Resolve the daemon binary from the freshly installed profile
DAEMON_BIN="$(command -v ah-fs-snapshots-daemon 2>/dev/null || true)"
if [[ -z "$DAEMON_BIN" ]]; then
  echo "Warning: ah-fs-snapshots-daemon not found in PATH after install."
  echo "You may need to restart your shell or add ~/.nix-profile/bin to PATH."
  exit 0
fi
# Resolve through symlinks to get the Nix store path (stable across GC)
DAEMON_BIN="$(readlink -f "$DAEMON_BIN")"
echo "==> Daemon binary: $DAEMON_BIN"

# Only set up the systemd unit on Linux
if [[ "$(uname -s)" != "Linux" ]]; then
  echo "==> Not Linux — skipping systemd setup."
  echo "    On macOS, run: sudo ah-fs-snapshots-daemon install"
  exit 0
fi

# Generate the unit file — using printf to avoid just heredoc parsing issues
UNIT_FILE="$(mktemp)"
printf '%s\n' \
  "[Unit]" \
  "Description=Agent Harbor Filesystem Snapshots Daemon" \
  "After=network.target local-fs.target" \
  "Wants=zfs.target" \
  "" \
  "[Service]" \
  "Type=simple" \
  "ExecStart=$DAEMON_BIN" \
  "Restart=on-failure" \
  "RestartSec=5" \
  "TimeoutStopSec=30" \
  "NoNewPrivileges=no" \
  "ProtectSystem=strict" \
  "ProtectHome=read-only" \
  "PrivateTmp=yes" \
  "ReadWritePaths=/mnt /var/lib/agent-harbor /run/agent-harbor" \
  "RestrictAddressFamilies=AF_UNIX AF_LOCAL" \
  "StandardOutput=journal" \
  "StandardError=journal" \
  "SyslogIdentifier=ah-fs-snapshots-daemon" \
  "" \
  "[Install]" \
  "WantedBy=multi-user.target" \
  >"$UNIT_FILE"

UNIT_PATH="/etc/systemd/system/ah-fs-snapshots-daemon.service"
echo "==> Installing systemd unit to $UNIT_PATH (requires sudo)..."
sudo cp "$UNIT_FILE" "$UNIT_PATH"
sudo chmod 0644 "$UNIT_PATH"
rm -f "$UNIT_FILE"
sudo systemctl daemon-reload

echo "==> Done. Enable and start the daemon with:"
echo "    sudo systemctl enable --now ah-fs-snapshots-daemon"
