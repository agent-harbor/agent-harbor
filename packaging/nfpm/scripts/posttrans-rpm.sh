#!/bin/sh
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# RPM %posttrans of agent-harbor (BPP-M2p): runs once, after every package of
# the transaction is installed and every old one removed.
#
# RPM runs the old package's %postun after the new package's %post
# (https://rpm-software-management.github.io/rpm/manual/spec.html, "Ordering").
# Two things an earlier package's removal scripts can undo, which only this
# point of the transaction sees:
#
# - electron-builder's agent-harbor (the YUM repository's 0.6.17-1 was one)
#   removes /usr/bin/agent-harbor-gui in its %postun (after-remove.tpl:
#   update-alternatives --remove, else rm -f). It is this package's file, the
#   stable launcher of the activated app: restore it from /usr/bin/ah, the
#   same launcher, which picks the tool by its own name.
# - an earlier package's %preun on final erase stops and disables the
#   snapshot daemon. If its socket is not enabled afterwards, say how to
#   enable it, as postinstall.sh does on a first install.

set -u

gui_launcher="${AH_NFPM_GUI_LAUNCHER:-/usr/bin/agent-harbor-gui}"
stable_launcher="${AH_NFPM_STABLE_LAUNCHER:-/usr/bin/ah}"
if [ "$(id -u)" = "0" ] && [ -f "$stable_launcher" ] && { [ -L "$gui_launcher" ] || [ ! -e "$gui_launcher" ]; }; then
  rm -f "$gui_launcher" 2>/dev/null || true
  cp -p "$stable_launcher" "$gui_launcher" 2>/dev/null || true
fi

systemd_runtime_dir="${AH_NFPM_SYSTEMD_RUNTIME_DIR:-/run/systemd/system}"
if [ -d "$systemd_runtime_dir" ] && command -v systemctl >/dev/null 2>&1 &&
  ! systemctl is-enabled --quiet ah-fs-snapshots-daemon.socket 2>/dev/null; then
  echo ""
  echo "The ah-fs-snapshots-daemon socket is not enabled. Allow trusted users"
  echo "to use it and enable it with:"
  echo "  sudo gpasswd -a <user> agent-harbor"
  echo "  sudo systemctl enable --now ah-fs-snapshots-daemon.socket"
  echo ""
fi

exit 0
