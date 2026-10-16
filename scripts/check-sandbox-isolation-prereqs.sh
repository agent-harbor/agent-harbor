#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Prerequisites of the Linux sandbox isolation suites
# (`just test-sandbox-isolation`, AH4 gate t_ah_sandbox_isolation_confirmed).
#
# Prints one line per capability and exits non-zero if any is missing. The
# suites FAIL rather than skip without these, so this runs first in CI to turn
# "a runner lacks X" into one readable line instead of a wall of test failures.
#
# With --provision it first tries to provide the one prerequisite a fresh
# ephemeral runner usually lacks: a systemd *user* manager for the runner user
# (cgroup-v2 delegation goes through `systemd-run --user --scope`). The Incus
# runner golden runs the Actions runner as an unprivileged user with
# passwordless sudo but no login session, so lingering is enabled for that
# user. It only ever touches the current user, and only when sudo works
# non-interactively. Under GitHub Actions the resulting XDG_RUNTIME_DIR /
# DBUS_SESSION_BUS_ADDRESS are exported to later steps via $GITHUB_ENV.
set -uo pipefail

provision=0
[[ "${1:-}" == "--provision" ]] && provision=1

uid="$(id -u)"
missing=0
report() { # report <ok|MISSING> <name> <detail>
  printf '%-8s %-34s %s\n' "$1" "$2" "$3"
  [[ "$1" == ok ]] || missing=1
}

export_env() {
  export "$1=$2"
  if [[ -n "${GITHUB_ENV:-}" ]]; then
    echo "$1=$2" >>"$GITHUB_ENV"
  fi
}

user_manager_ready() {
  XDG_RUNTIME_DIR="/run/user/$uid" DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/$uid/bus" \
    systemd-run --user --scope --quiet -p Delegate=yes true >/dev/null 2>&1
}

if ((provision)) && ! user_manager_ready; then
  if sudo -n true 2>/dev/null; then
    sudo -n loginctl enable-linger "$(id -un)" || true
    for _ in $(seq 1 50); do
      [[ -S "/run/user/$uid/bus" ]] && break
      sleep 0.2
    done
  fi
fi
if [[ -S "/run/user/$uid/bus" ]]; then
  export_env XDG_RUNTIME_DIR "/run/user/$uid"
  export_env DBUS_SESSION_BUS_ADDRESS "unix:path=/run/user/$uid/bus"
fi

# Kernel: mount_setattr/open_tree/move_mount need >= 5.12.
kver="$(uname -r)"
IFS=. read -r kmaj kmin _ <<<"$kver"
if ((kmaj > 5 || (kmaj == 5 && kmin >= 12))); then
  report ok "kernel >= 5.12" "$kver"
else
  report MISSING "kernel >= 5.12" "$kver"
fi

if [[ "$(stat -fc %T /sys/fs/cgroup 2>/dev/null)" == cgroup2fs ]]; then
  report ok "cgroup v2" "/sys/fs/cgroup"
else
  report MISSING "cgroup v2" "/sys/fs/cgroup is not cgroup2fs"
fi

if unshare -Urm true 2>/dev/null; then
  report ok "unprivileged user namespaces" "unshare -Urm"
else
  report MISSING "unprivileged user namespaces" "unshare -Urm failed"
fi

if unshare -Urmn --pid --fork --mount-proc true 2>/dev/null; then
  report ok "pid+net namespaces in a userns" "unshare -Urmn --pid"
else
  report MISSING "pid+net namespaces in a userns" "unshare -Urmn --pid --fork failed"
fi

overlay_dir="$(mktemp -d)"
mkdir -p "$overlay_dir/l" "$overlay_dir/m"
overlay_probe='mount -t tmpfs tmpfs "$0/m" && mkdir "$0/m/u" "$0/m/w" "$0/m/o" && mount -t overlay overlay -o "userxattr,lowerdir=$0/l,upperdir=$0/m/u,workdir=$0/m/w" "$0/m/o"'
if unshare -Urm sh -c "$overlay_probe" "$overlay_dir" 2>/dev/null; then
  report ok "overlayfs in a userns" "userxattr"
else
  report MISSING "overlayfs in a userns" "mount -t overlay -o userxattr failed"
fi
rm -rf "$overlay_dir"

if user_manager_ready; then
  report ok "cgroup delegation" "systemd-run --user --scope -p Delegate=yes"
else
  report MISSING "cgroup delegation" "no systemd user manager (try --provision on a runner with sudo)"
fi

# slirp4netns is the sandbox's egress uplink (sandbox-core's egress allowlist
# e2e records a skip without it, and a skip here is a silent pass).
for tool in python3 setsid unshare sleep sh slirp4netns; do
  if command -v "$tool" >/dev/null 2>&1; then
    report ok "tool: $tool" "$(command -v "$tool")"
  else
    report MISSING "tool: $tool" "not on PATH"
  fi
done

if ((missing)); then
  echo "Linux sandbox isolation prerequisites are missing; see docs/Sandbox-Isolation-Testing.md" >&2
  exit 1
fi
