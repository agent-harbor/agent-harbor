#!/bin/sh
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M11: enrollment-daemon postinstall — create the three Unix groups
# (`ah-enroll`, `ah-enroll-admin`, `ah-enroll-client`) and the
# `ah-enroll` service user required by Executor-Enrollment.md §2.3.1.
#
# This script is idempotent: re-running it with all groups + the user
# already present succeeds silently. Distro packages (deb / rpm) call
# it from their postinst hook; on NixOS the equivalent is the module
# `services.agent-harbor.enrollment-daemon` (M12).
#
# Run as root.

set -eu

# Names defined in `crates/ah-cli/src/server/perm_setup.rs`. Keep in
# lockstep with the daemon's GROUP_AH_ENROLL{,_ADMIN,_CLIENT} constants.
GROUP_AH_ENROLL="ah-enroll"
GROUP_AH_ENROLL_ADMIN="ah-enroll-admin"
GROUP_AH_ENROLL_CLIENT="ah-enroll-client"
USER_AH_ENROLL="ah-enroll"

# `$RUNTIME` lives at /run on systemd hosts; the systemd-tmpfiles
# fragment below makes sure the per-host directory exists at boot
# without relying on a one-shot service.
RUNTIME_DIR="/run/agent-harbor"
TMPFILES_FRAGMENT="/usr/lib/tmpfiles.d/agent-harbor-enrollment-daemon.conf"
SUDOERS_DIR="/etc/sudoers.d"
SUDOERS_FRAGMENT="$SUDOERS_DIR/agent-harbor-ah-enroll-agent"

group_exists() {
  getent group "$1" >/dev/null 2>&1
}

user_exists() {
  getent passwd "$1" >/dev/null 2>&1
}

ensure_group() {
  name="$1"
  if group_exists "$name"; then
    return 0
  fi
  if command -v groupadd >/dev/null 2>&1; then
    groupadd -r "$name"
  elif command -v addgroup >/dev/null 2>&1; then
    # Busybox / Alpine fallback.
    addgroup -S "$name"
  else
    echo "ERROR: no groupadd or addgroup found; cannot create '$name'" >&2
    return 1
  fi
}

ensure_user() {
  name="$1"
  primary_group="$2"
  if user_exists "$name"; then
    return 0
  fi
  if command -v useradd >/dev/null 2>&1; then
    useradd -r -g "$primary_group" -M -s /sbin/nologin \
      -d /var/lib/agent-harbor/enrollment-daemon "$name"
  elif command -v adduser >/dev/null 2>&1; then
    # Busybox / Alpine fallback.
    adduser -S -G "$primary_group" -H -s /sbin/nologin "$name"
  else
    echo "ERROR: no useradd or adduser found; cannot create '$name'" >&2
    return 1
  fi
}

ensure_user_in_group() {
  user="$1"
  group="$2"
  if command -v gpasswd >/dev/null 2>&1; then
    gpasswd -a "$user" "$group" >/dev/null
  elif command -v usermod >/dev/null 2>&1; then
    usermod -a -G "$group" "$user"
  elif command -v addgroup >/dev/null 2>&1; then
    addgroup "$user" "$group" >/dev/null
  else
    echo "ERROR: no gpasswd, usermod, or addgroup found; cannot add '$user' to '$group'" >&2
    return 1
  fi
}

ensure_tmpfiles_fragment() {
  # Without systemd-tmpfiles we still try to create the runtime dir
  # directly so the daemon can write to it immediately after install.
  if [ ! -d "$RUNTIME_DIR" ]; then
    mkdir -p "$RUNTIME_DIR"
    chown "$USER_AH_ENROLL":"$GROUP_AH_ENROLL" "$RUNTIME_DIR" 2>/dev/null || true
    chmod 0755 "$RUNTIME_DIR" 2>/dev/null || true
  fi

  if [ ! -f "$TMPFILES_FRAGMENT" ]; then
    cat >"$TMPFILES_FRAGMENT" <<EOF
# Created by agent-harbor enrollment-daemon postinstall.
# See specs/Executor-Enrollment.md §2.3.1 for the rationale.
d $RUNTIME_DIR 0755 $USER_AH_ENROLL $GROUP_AH_ENROLL -
EOF
  fi

  if command -v systemd-tmpfiles >/dev/null 2>&1; then
    systemd-tmpfiles --create "$TMPFILES_FRAGMENT" 2>/dev/null || true
  fi
}

ensure_sudoers_fragment() {
  if [ ! -d /etc ]; then
    return 0
  fi

  mkdir -p "$SUDOERS_DIR"
  cat >"$SUDOERS_FRAGMENT" <<EOF
# Created by agent-harbor enrollment-daemon postinstall.
# Allows the ah-enrollment-daemon service account to run only the
# internal helper that immediately drops privileges to the agent user.
Defaults:$USER_AH_ENROLL env_keep += "PATH PWD NIX_CONFIG NIX_SSL_CERT_FILE SSL_CERT_FILE AH_NIX_DEVSHELL AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP AGENTHARBORFS_INTERPOSE_SOCKET AGENTHARBORFS_INTERPOSE_EXE AGENTHARBORFS_INTERPOSE_RUNTIME_DIR AGENTHARBORFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES OPENAI_API_BASE OPENAI_BASE_URL HTTP_PROXY HTTPS_PROXY NO_PROXY"
$USER_AH_ENROLL ALL=(root) NOPASSWD: SETENV: /usr/bin/ah --log-file /dev/null server drop-privs-exec *
$USER_AH_ENROLL ALL=(root) NOPASSWD: SETENV: /usr/local/bin/ah --log-file /dev/null server drop-privs-exec *
EOF
  chmod 0440 "$SUDOERS_FRAGMENT"
}

main() {
  if [ "$(id -u)" != "0" ]; then
    echo "ERROR: enrollment-daemon postinstall must run as root" >&2
    exit 1
  fi

  ensure_group "$GROUP_AH_ENROLL"
  ensure_group "$GROUP_AH_ENROLL_ADMIN"
  ensure_group "$GROUP_AH_ENROLL_CLIENT"
  ensure_user "$USER_AH_ENROLL" "$GROUP_AH_ENROLL"
  ensure_user_in_group "$USER_AH_ENROLL" "$GROUP_AH_ENROLL_ADMIN"
  ensure_user_in_group "$USER_AH_ENROLL" "$GROUP_AH_ENROLL_CLIENT"
  ensure_tmpfiles_fragment
  ensure_sudoers_fragment

  cat <<'EOM'

agent-harbor enrollment-daemon: groups and service user provisioned.

Operators can now grant themselves admin / client privileges with:
  sudo gpasswd -a <user> ah-enroll-admin    # to make and manage operator enrollments
  sudo gpasswd -a <user> ah-enroll-client   # to post AHR records via the local sockets

After modifying group membership, log out and back in (or run
`newgrp <group>`) for the new GIDs to take effect in the user's
session.
EOM
}

main "$@"
