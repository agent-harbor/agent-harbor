#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Manage a per-worktree sudoers drop-in granting passwordless sudo on the
# AgentHarborFS daemon start/stop/restart scripts.  Used by
# `just enable-agent-iteration-on-daemon` /
# `just disable-agent-iteration-on-daemon` so an AI coding agent can
# restart the daemon across iterations of a debugging loop without the
# user having to type their password on every restart.
#
# The drop-in name embeds the worktree-specific workspace identifier
# (the same one used in the daemon's socket path, e.g. `main-9bb84e3e`),
# so multiple checkouts of the repo can co-exist with independent
# drop-ins.  The granted commands are the absolute paths to the
# scripts in *this* worktree — installing two worktrees never makes
# either's drop-in apply to the other.

set -euo pipefail

# This script manages the sudoers drop-in of this checkout's per-worktree test
# snapshots daemon, so it resolves that daemon's socket: the dev shell does not
# select it (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
ACTION="${1:-}"

if [[ "$ACTION" != "enable" && "$ACTION" != "disable" ]]; then
  echo "Usage: $0 {enable|disable}" >&2
  exit 64
fi

# Locate daemonctl for workspace-identifier derivation.  Built by the
# Just target before invoking us, so it should exist by now.
DAEMONCTL=""
for candidate in "$TARGET_ROOT/release/ah-fs-snapshots-daemonctl" "$TARGET_ROOT/debug/ah-fs-snapshots-daemonctl"; do
  if [[ -x "$candidate" ]]; then
    DAEMONCTL="$candidate"
    break
  fi
done
if [[ -z "$DAEMONCTL" ]]; then
  echo "ERROR: ah-fs-snapshots-daemonctl binary not found in target/release or target/debug." >&2
  echo "       Run: cargo build --release -p ah-fs-snapshots-daemon" >&2
  exit 1
fi

# Workspace identifier — extract from the daemon socket path so both we
# and the daemon agree on the value.  Path looks like
# /run/user/1000/agentharborfsd/<identifier>/ah-fs-snapshots-daemon; we want
# the directory component just before the basename.
SOCKET_PATH="$("$DAEMONCTL" print-socket-path)"
WORKSPACE_ID="$(basename "$(dirname "$SOCKET_PATH")")"
if [[ -z "$WORKSPACE_ID" || "$WORKSPACE_ID" == "/" ]]; then
  echo "ERROR: failed to derive workspace identifier from socket path: $SOCKET_PATH" >&2
  exit 1
fi

DROP_IN="/etc/sudoers.d/ah-agent-iteration-$WORKSPACE_ID"
USER_NAME="${SUDO_USER:-$USER}"

# Sudoers \`Cmnd_Alias\` identifiers must be all-caps alphanumerics +
# underscore, starting with a letter.  The workspace identifier
# (e.g. \`main-9bb84e3e\`) has a hyphen and lowercase chars, so build
# a sanitized variant for use as the alias name.
WORKSPACE_ID_ALIAS="$(echo "$WORKSPACE_ID" | tr -c '[:alnum:]' '_' | tr '[:lower:]' '[:upper:]')"

case "$ACTION" in
enable)
  # Render the drop-in to a tempfile, validate via `visudo -c`, then
  # install atomically as root.  visudo refuses to install if the
  # syntax is wrong, which guards against bricking sudo access.
  TMP="$(mktemp)"
  trap 'rm -f "$TMP"' EXIT
  cat >"$TMP" <<EOF
# Managed by 'just enable-agent-iteration-on-daemon' for worktree:
#     $REPO_ROOT
# Workspace identifier: $WORKSPACE_ID
# Remove with 'just disable-agent-iteration-on-daemon'.
#
# Grants $USER_NAME passwordless sudo for the three daemon-lifecycle
# scripts in this worktree only.  The scripts internally invoke other
# privileged commands (systemctl, systemd-run, mount, etc.); since
# they're executed as root via this rule, those internal calls run
# as root too and never re-prompt.
#
# Cmnd_Alias is required for per-command \`Defaults!\` overrides —
# sudoers won't accept raw paths there.  The alias name embeds the
# workspace identifier so multiple worktrees can co-exist without
# alias collisions.
Cmnd_Alias AH_ITER_${WORKSPACE_ID_ALIAS} = $REPO_ROOT/scripts/start-ah-fs-snapshots-daemon.sh, $REPO_ROOT/scripts/stop-ah-fs-snapshots-daemon.sh, $REPO_ROOT/scripts/restart-ah-fs-snapshots-daemon.sh
# Preserve AH_DEV_MODE through sudo so the daemon binds its socket
# at the worktree-suffixed path (\`/run/user/<uid>/agentharborfsd/<id>/\`)
# that the user's daemonctl resolves to.  Without this, the daemon
# would bind at the un-suffixed system-wide path while the user's
# tools query the worktree-suffixed one — a silent split-brain.
Defaults!AH_ITER_${WORKSPACE_ID_ALIAS} env_keep += "AH_DEV_MODE AH_DAEMON_LOG_LEVEL AH_DAEMON_RUST_LOG AGENTHARBORFS_FUSE_PASSTHROUGH AGENTHARBORFS_FUSE_PROFILE_OPS_FILE AGENTHARBORFS_FUSE_BACKSTORE AGENTHARBORFS_FUSE_HOSTFS_ROOT"
$USER_NAME ALL=(root) NOPASSWD: AH_ITER_${WORKSPACE_ID_ALIAS}
EOF

  # \`visudo -cf <file>\` validates syntax without requiring root —
  # the file is just a regular tempfile in our own \$TMPDIR.  Avoiding
  # \`sudo visudo\` here keeps validation independent of the NOPASSWD
  # rule we're trying to install (which would create a chicken-and-egg
  # problem on first install or after a sudo timestamp timeout).
  if ! visudo -cf "$TMP" >/dev/null; then
    echo "ERROR: generated sudoers fragment failed visudo validation. Contents:" >&2
    cat "$TMP" >&2
    exit 1
  fi

  # /etc/sudoers.d/ may not exist (e.g. NixOS without the includedir
  # directive in /etc/sudoers).  Create it and verify the system's
  # sudoers actually includes it before claiming success.
  sudo install -d -m 0750 -o root -g root /etc/sudoers.d
  sudo install -m 0440 -o root -g root "$TMP" "$DROP_IN"

  echo
  echo "Installed: $DROP_IN"
  echo
  echo "Granted commands (run these without password prompt):"
  echo "  sudo $REPO_ROOT/scripts/start-ah-fs-snapshots-daemon.sh"
  echo "  sudo $REPO_ROOT/scripts/stop-ah-fs-snapshots-daemon.sh"
  echo "  sudo $REPO_ROOT/scripts/restart-ah-fs-snapshots-daemon.sh"
  echo

  # Verify the drop-in is actually being loaded.  A naive `sudo -nl
  # <script>` check is fooled by broad rules like `(ALL : ALL)
  # SETENV: ALL` (which permits the command but still requires a
  # password); we need to confirm our specific drop-in file appears
  # as a rule source AND that its options include `!authenticate`.
  #
  # `sudo -nll` prints a per-rule report with `Sudoers entry: <path>`
  # headers.  If our drop-in is listed there, the system is reading
  # it.  We pair that with a grep for `!authenticate` against the
  # restart script to confirm the NOPASSWD tag survived.
  rules="$(sudo -nll 2>/dev/null || true)"
  if echo "$rules" | grep -qF "Sudoers entry: $DROP_IN" &&
    echo "$rules" | awk -v p="$REPO_ROOT/scripts/restart-ah-fs-snapshots-daemon.sh" '
            /^Sudoers entry:/ { in_block=0 }
            $0 ~ "Sudoers entry: " p { next }
            /Options:.*!authenticate/ { auth_off=1 }
            $0 ~ p { in_block=1 }
            END { exit !(auth_off && in_block) }
         '; then
    echo "Verified: drop-in is loaded by sudo and NOPASSWD applies."
  else
    echo "WARNING: drop-in installed but NOT picked up by sudo on this host."
    echo
    echo "  This usually means /etc/sudoers does not contain"
    echo "      @includedir /etc/sudoers.d"
    echo "  (or the older spelling \`#includedir\`).  On NixOS the file is"
    echo "  generated from configuration.nix, so add this to your config:"
    echo
    echo "      security.sudo.extraConfig = ''"
    echo "        @includedir /etc/sudoers.d"
    echo "      '';"
    echo
    echo "  …then \`sudo nixos-rebuild switch\` and re-run this target."
    echo "  Inspect live rules with: sudo -ll"
    exit 1
  fi
  ;;
disable)
  if [[ -f "$DROP_IN" ]]; then
    sudo rm -f "$DROP_IN"
    echo "Removed: $DROP_IN"
  else
    echo "Nothing to remove at $DROP_IN"
  fi
  ;;
esac
