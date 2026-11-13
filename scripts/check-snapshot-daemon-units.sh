#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# check-snapshot-daemon-units.sh
#
# Guards the Linux system-service contract for ah-fs-snapshots-daemon
# (specs/FS-Snapshots/FS-Snapshots-Overview.md, "Linux"):
#
#   1. The standalone installer (install/lib/common.sh) restates the canonical
#      units in packaging/systemd verbatim, directive for directive. It cannot
#      read them at install time, so drift is only caught here.
#   2. No unit gives the daemon a private mount namespace. Every
#      filesystem-namespacing directive hides the clones the daemon mounts from
#      the clients it mounts them for
#      (issue 2026-09-27-system-daemon-cannot-serve-zfs-cow-overlay, closed in 35425c1f9e).
#   3. The socket unit listens on the machine-wide path the client resolves
#      (LINUX_SYSTEM_SOCKET_DIR in crates/ah-domain-types/src/workspace.rs), and
#      the service passes that same path to the daemon.
#
# Usage: scripts/check-snapshot-daemon-units.sh   (or: just check-snapshot-daemon-units)

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
UNITS_DIR="$REPO_ROOT/packaging/systemd"
INSTALLER="$REPO_ROOT/install/lib/common.sh"
WORKSPACE_RS="$REPO_ROOT/crates/ah-domain-types/src/workspace.rs"
SOCKET_NAME="ah-fs-snapshots-daemon"

failures=0
fail() {
  echo "FAIL: $*" >&2
  failures=$((failures + 1))
}

# Directives only: drop comments and blank lines, keep order.
directives() {
  grep -v -E '^[[:space:]]*(#|$)' "$1"
}

# Extract the body of the installer heredoc that writes "$tmp_dir/<unit>".
installer_unit() {
  local unit="$1"
  awk -v unit="$unit" '
    index($0, "\"$tmp_dir/" unit "\" <<") { inside = 1; next }
    inside && /^EOF$/ { exit }
    inside { print }
  ' "$INSTALLER"
}

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

system_dir="$(sed -n 's/^pub const LINUX_SYSTEM_SOCKET_DIR: &str = "\(.*\)";$/\1/p' "$WORKSPACE_RS")"
if [[ -z "$system_dir" ]]; then
  fail "could not read LINUX_SYSTEM_SOCKET_DIR from $WORKSPACE_RS"
fi
system_socket="$system_dir/$SOCKET_NAME"

for unit in "$SOCKET_NAME.socket" "$SOCKET_NAME.service"; do
  canonical="$UNITS_DIR/$unit"
  if [[ ! -f "$canonical" ]]; then
    fail "missing canonical unit $canonical"
    continue
  fi

  # The installer interpolates the resolved daemon binary into ExecStart.
  installer_unit "$unit" | sed 's|^ExecStart=\$daemon_bin |ExecStart=/usr/bin/ah-fs-snapshots-daemon |' |
    grep -v -E '^[[:space:]]*(#|$)' >"$tmp/installer-$unit" || true
  directives "$canonical" >"$tmp/canonical-$unit"
  if [[ ! -s "$tmp/installer-$unit" ]]; then
    fail "install/lib/common.sh no longer writes $unit"
  elif ! diff -u "$tmp/canonical-$unit" "$tmp/installer-$unit" >"$tmp/diff-$unit"; then
    fail "install/lib/common.sh's $unit differs from packaging/systemd/$unit:"
    cat "$tmp/diff-$unit" >&2
  fi

  for source in "$tmp/canonical-$unit" "$tmp/installer-$unit"; do
    if grep -n -E '^(ProtectSystem|ProtectHome|PrivateTmp|ReadWritePaths|ReadOnlyPaths|InaccessiblePaths|BindPaths|BindReadOnlyPaths|TemporaryFileSystem|PrivateDevices|ProtectKernelTunables|ProtectKernelModules|ProtectKernelLogs|ProtectControlGroups|ProtectProc|ProcSubset|RootDirectory|RootImage|MountAPIVFS)=' "$source" >"$tmp/ns"; then
      fail "$unit ($(basename "$source")) creates a private mount namespace:"
      cat "$tmp/ns" >&2
    fi
    if grep -q -E '^PrivateMounts=(yes|true|1|on)$' "$source"; then
      fail "$unit ($(basename "$source")) sets PrivateMounts=yes"
    fi
  done
done

if ! grep -q -x "ListenStream=$system_socket" "$UNITS_DIR/$SOCKET_NAME.socket"; then
  fail "the socket unit does not listen on the client's system socket $system_socket"
fi
if ! grep -q -E "^ExecStart=.* --socket-path $system_socket( |\$)" "$UNITS_DIR/$SOCKET_NAME.service"; then
  fail "the service does not pass --socket-path $system_socket"
fi

# Package upgrades never stop the daemon; it is replaced by exiting when idle
# (specs/Daemon-Hot-Upgrades.md, "Privileged Snapshot Daemon Replacement").
# Without the flag an upgraded host runs the old daemon until it reboots.
if ! grep -q -E "^ExecStart=.* --idle-exit-after [0-9]+(s|m|min|h)?( |\$)" "$UNITS_DIR/$SOCKET_NAME.service"; then
  fail "the service does not pass --idle-exit-after, so upgrades never replace the daemon"
fi

if ((failures > 0)); then
  echo "$failures snapshot daemon unit check(s) failed" >&2
  exit 1
fi
echo "snapshot daemon units: OK (socket $system_socket)"
