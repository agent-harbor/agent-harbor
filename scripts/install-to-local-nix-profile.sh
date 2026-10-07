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

# Install the canonical units from packaging/systemd, pointing ExecStart at the
# profile's daemon. Copying (rather than restating) them keeps this path in
# lockstep with the native packages.
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
units_dir="$repo_root/packaging/systemd"
SERVICE_FILE="$(mktemp)"
sed "s|/usr/bin/ah-fs-snapshots-daemon|$DAEMON_BIN|g" \
  "$units_dir/ah-fs-snapshots-daemon.service" >"$SERVICE_FILE"

echo "==> Installing systemd units to /etc/systemd/system (requires sudo)..."
sudo cp "$SERVICE_FILE" /etc/systemd/system/ah-fs-snapshots-daemon.service
sudo cp "$units_dir/ah-fs-snapshots-daemon.socket" /etc/systemd/system/ah-fs-snapshots-daemon.socket
sudo chmod 0644 /etc/systemd/system/ah-fs-snapshots-daemon.service \
  /etc/systemd/system/ah-fs-snapshots-daemon.socket
rm -f "$SERVICE_FILE"
getent group agent-harbor >/dev/null || sudo groupadd -r agent-harbor
sudo systemctl daemon-reload

echo "==> Done. Allow trusted users and enable the socket-activated daemon with:"
echo "    sudo gpasswd -a \"\$USER\" agent-harbor"
echo "    sudo systemctl enable --now ah-fs-snapshots-daemon.socket"
echo "    (allow datasets with a drop-in; see the comments in the service unit)"
