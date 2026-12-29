#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# check-snapshot-daemon-units.sh
#
# Guards the Linux system-service contract for ah-fs-snapshots-daemon
# (specs/FS-Snapshots/FS-Snapshots-Overview.md, "Linux"):
#
#   1. The native packages install the canonical units in packaging/systemd
#      unchanged. On a Linux host that is not NixOS they are the only thing
#      that installs them (specs/Packaging.md, "NixOS and Hosts with Nix"), so
#      every systemd package format (deb, rpm, archlinux) must carry
#      packaging/systemd/<unit> to /usr/lib/systemd/system/<unit>
#      (packaging/nfpm/agent-harbor.yaml; scripts/build-lightweight-packages.sh
#      expands ${SYSTEMD_DIR} to packaging/systemd), and must install the
#      program the service's ExecStart runs. The installer's hand-written copy
#      of the units went with its Nix route; nothing else restates them.
#   2. No unit gives the daemon a private mount namespace. Every
#      filesystem-namespacing directive hides the clones the daemon mounts from
#      the clients it mounts them for
#      (issue 2026-09-27-system-daemon-cannot-serve-zfs-cow-overlay, closed in 35425c1f9e).
#   3. The socket unit listens on the machine-wide path the client resolves
#      (LINUX_SYSTEM_SOCKET_DIR in crates/ah-domain-types/src/workspace.rs), and
#      the service passes that same path to the daemon.
#
# Every rule fails when what it looks for is missing, so the check cannot pass
# by finding nothing; tests/check-snapshot-daemon-units-test breaks each input
# in turn to show it.
#
# Usage: scripts/check-snapshot-daemon-units.sh   (or: just check-snapshot-daemon-units)

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
UNITS_DIR="$REPO_ROOT/packaging/systemd"
NFPM_CONFIG="$REPO_ROOT/packaging/nfpm/agent-harbor.yaml"
PACKAGE_BUILDER="$REPO_ROOT/scripts/build-lightweight-packages.sh"
WORKSPACE_RS="$REPO_ROOT/crates/ah-domain-types/src/workspace.rs"
SOCKET_NAME="ah-fs-snapshots-daemon"
# The package formats whose systems run systemd; the .apk carries an OpenRC
# service instead (packaging/openrc), which this check does not cover.
SYSTEMD_FORMATS=(deb rpm archlinux)
SYSTEMD_UNIT_DIR="/usr/lib/systemd/system"

failures=0
fail() {
  echo "FAIL: $*" >&2
  failures=$((failures + 1))
}

# Directives only: drop comments and blank lines, keep order.
directives() {
  grep -v -E '^[[:space:]]*(#|$)' "$1" || true
}

# The entries of the nfpm config's top-level `contents:` list, one per line as
# "src<TAB>dst<TAB>packager"; packager is empty for an entry every format
# carries (https://nfpm.goreleaser.com/docs/configuration/, contents.packager).
nfpm_contents() {
  awk '
    function value(line) { sub(/^[^:]*:[[:space:]]*/, "", line); gsub(/["\047]/, "", line); return line }
    function emit() { if (have) print src "\t" dst "\t" pkg; have = 0; src = dst = pkg = "" }
    /^contents:/ { inside = 1; next }
    inside && /^[^[:space:]#]/ { emit(); inside = 0 }
    !inside { next }
    /^  - / { emit(); have = 1; sub(/^  - /, "    ") }
    have && /^    src:/ { src = value($0) }
    have && /^    dst:/ { dst = value($0) }
    have && /^    packager:/ { pkg = value($0) }
    END { if (inside) emit() }
  ' "$NFPM_CONFIG"
}

# has_entry SRC DST FORMAT: whether the package of FORMAT installs SRC as DST.
# An empty FORMAT asks for an entry every format carries.
has_entry() {
  awk -F'\t' -v src="$1" -v dst="$2" -v fmt="$3" '
    $1 == src && $2 == dst && ($3 == "" || (fmt != "" && $3 == fmt)) { found = 1 }
    END { exit !found }
  ' "$tmp/contents"
}

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

system_dir="$(sed -n 's/^pub const LINUX_SYSTEM_SOCKET_DIR: &str = "\(.*\)";$/\1/p' "$WORKSPACE_RS")"
if [[ -z "$system_dir" ]]; then
  fail "could not read LINUX_SYSTEM_SOCKET_DIR from $WORKSPACE_RS"
fi
system_socket="$system_dir/$SOCKET_NAME"

if [[ -f "$NFPM_CONFIG" ]]; then
  nfpm_contents >"$tmp/contents"
else
  : >"$tmp/contents"
fi
if [[ ! -s "$tmp/contents" ]]; then
  fail "no contents entries read from $NFPM_CONFIG"
fi
# shellcheck disable=SC2016 # the builder's line, ${...} as written there
if ! grep -q -F 'local SYSTEMD_DIR="${PROJECT_ROOT}/packaging/systemd"' "$PACKAGE_BUILDER" 2>/dev/null; then
  fail "scripts/build-lightweight-packages.sh no longer expands \${SYSTEMD_DIR} to packaging/systemd"
fi

for unit in "$SOCKET_NAME.socket" "$SOCKET_NAME.service"; do
  canonical="$UNITS_DIR/$unit"
  if [[ ! -f "$canonical" ]]; then
    fail "missing canonical unit $canonical"
    continue
  fi
  directives "$canonical" >"$tmp/canonical-$unit"
  if [[ ! -s "$tmp/canonical-$unit" ]]; then
    fail "packaging/systemd/$unit has no directives"
  fi

  for format in "${SYSTEMD_FORMATS[@]}"; do
    # shellcheck disable=SC2016 # ${SYSTEMD_DIR} is the config's literal text
    if ! has_entry '${SYSTEMD_DIR}/'"$unit" "$SYSTEMD_UNIT_DIR/$unit" "$format"; then
      fail "the $format package does not install packaging/systemd/$unit as $SYSTEMD_UNIT_DIR/$unit ($NFPM_CONFIG)"
    fi
  done

  if grep -n -E '^(ProtectSystem|ProtectHome|PrivateTmp|ReadWritePaths|ReadOnlyPaths|InaccessiblePaths|BindPaths|BindReadOnlyPaths|TemporaryFileSystem|PrivateDevices|ProtectKernelTunables|ProtectKernelModules|ProtectKernelLogs|ProtectControlGroups|ProtectProc|ProcSubset|RootDirectory|RootImage|MountAPIVFS)=' "$tmp/canonical-$unit" >"$tmp/ns"; then
    fail "$unit creates a private mount namespace:"
    cat "$tmp/ns" >&2
  fi
  if grep -q -E '^PrivateMounts=(yes|true|1|on)$' "$tmp/canonical-$unit"; then
    fail "$unit sets PrivateMounts=yes"
  fi
done

if [[ -f "$UNITS_DIR/$SOCKET_NAME.socket" ]] &&
  ! grep -q -x "ListenStream=$system_socket" "$UNITS_DIR/$SOCKET_NAME.socket"; then
  fail "the socket unit does not listen on the client's system socket $system_socket"
fi

service="$UNITS_DIR/$SOCKET_NAME.service"
if [[ -f "$service" ]]; then
  if ! grep -q -E "^ExecStart=.* --socket-path $system_socket( |\$)" "$service"; then
    fail "the service does not pass --socket-path $system_socket"
  fi

  # Package upgrades never stop the daemon; it is replaced by exiting when idle
  # (specs/Daemon-Hot-Upgrades.md, "Privileged Snapshot Daemon Replacement").
  # Without the flag an upgraded host runs the old daemon until it reboots.
  if ! grep -q -E "^ExecStart=.* --idle-exit-after [0-9]+(s|m|min|h)?( |\$)" "$service"; then
    fail "the service does not pass --idle-exit-after, so upgrades never replace the daemon"
  fi

  # The unit is only as good as the program it starts: the package must put
  # it where ExecStart looks, in every format.
  daemon_bin="$(sed -n 's/^ExecStart=\([^[:space:]]*\).*$/\1/p' "$service" | head -n 1)"
  if [[ -z "$daemon_bin" ]]; then
    fail "the service has no ExecStart"
  elif ! awk -F'\t' -v dst="$daemon_bin" '$2 == dst && $3 == "" { found = 1 } END { exit !found }' "$tmp/contents"; then
    fail "the packages do not install $daemon_bin, which the service's ExecStart runs ($NFPM_CONFIG)"
  fi
fi

if ((failures > 0)); then
  echo "$failures snapshot daemon unit check(s) failed" >&2
  exit 1
fi
echo "snapshot daemon units: OK (socket $system_socket; packaged for ${SYSTEMD_FORMATS[*]})"
