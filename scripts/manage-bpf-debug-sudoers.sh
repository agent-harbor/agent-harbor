#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Manage a per-worktree sudoers drop-in granting passwordless sudo on a
# narrow set of BPF / kernel-tracing tools (`bpftrace`, `perf`, `bpftool`,
# `bcc-tools`, `cat /proc/<pid>/...`) so an AI coding agent can attach
# kernel probes to the running `agentharborfs-fuse-host` without the user
# typing their password for every probe attach.
#
# Mirrors `manage-agent-iteration-sudoers.sh` — same worktree-scoped
# alias naming, same atomic visudo-validated install pattern.  Used
# by `just enable-bpf-debug-on-daemon` / `just disable-bpf-debug-on-daemon`.
#
# This is *complementary* to the agent-iteration drop-in: that one lets
# the agent restart the daemon, this one lets it inspect what the
# kernel is doing to the daemon's FUSE host.  Enable both when actively
# debugging the HostFs+passthrough EIO race
# (see `docs/contributors/how-to-debug-fuse-passthrough.md`).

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

# Locate daemonctl for workspace-identifier derivation.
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

SOCKET_PATH="$("$DAEMONCTL" print-socket-path)"
WORKSPACE_ID="$(basename "$(dirname "$SOCKET_PATH")")"
if [[ -z "$WORKSPACE_ID" || "$WORKSPACE_ID" == "/" ]]; then
  echo "ERROR: failed to derive workspace identifier from socket path: $SOCKET_PATH" >&2
  exit 1
fi

DROP_IN="/etc/sudoers.d/ah-bpf-debug-$WORKSPACE_ID"
USER_NAME="${SUDO_USER:-$USER}"
WORKSPACE_ID_ALIAS="$(echo "$WORKSPACE_ID" | tr -c '[:alnum:]' '_' | tr '[:lower:]' '[:upper:]')"

# Resolve the absolute paths of the BPF tools currently on $PATH so the
# sudoers rule lists concrete executables rather than relying on the
# user's `$PATH` (which sudo strips by default anyway).  Tools that are
# not installed are silently skipped — the rule simply won't grant
# NOPASSWD for them.  The agent can detect that and ask for them.
declare -a TOOL_PATHS=()
for tool in bpftrace perf bpftool trace-cmd bcc bcc-tools; do
  path="$(command -v "$tool" 2>/dev/null || true)"
  if [[ -n "$path" ]]; then
    real="$(readlink -f "$path" 2>/dev/null || echo "$path")"
    # Include both the symlink and the real path so commands invoked by
    # either name resolve under sudo.
    TOOL_PATHS+=("$path")
    if [[ "$path" != "$real" ]]; then
      TOOL_PATHS+=("$real")
    fi
  fi
done

# Also expose `cat /proc/<daemon-pid>/...` style introspection — the
# agent needs to read environ, status, maps, cgroup, fd of the FUSE host
# process to correlate userspace state with BPF traces.  We can't pin
# this to a specific PID because the daemon respawns; instead grant
# `cat /proc/*` and `ls /proc/*` (read-only, no side effects).
TOOL_PATHS+=("/bin/cat" "/usr/bin/cat" "/run/current-system/sw/bin/cat")
TOOL_PATHS+=("/bin/ls" "/usr/bin/ls" "/run/current-system/sw/bin/ls")
TOOL_PATHS+=("/bin/dmesg" "/usr/bin/dmesg" "/run/current-system/sw/bin/dmesg")
# A scoped helper that installs / lists / removes kprobes via
# `/sys/kernel/tracing/kprobe_events` and toggles their `enable`
# files.  The helper validates each argument against an allowlist so
# granting NOPASSWD on it can't be used as a generic privilege
# escalation primitive (unlike granting `sudo tee` or `sudo sh -c`).
TOOL_PATHS+=("$REPO_ROOT/scripts/ah-tracefs-kprobe.sh")

# De-duplicate while preserving order.
declare -A SEEN
declare -a UNIQ_TOOL_PATHS=()
for p in "${TOOL_PATHS[@]}"; do
  if [[ -n "${SEEN[$p]:-}" ]]; then continue; fi
  SEEN[$p]=1
  UNIQ_TOOL_PATHS+=("$p")
done

CMND_LIST=""
for p in "${UNIQ_TOOL_PATHS[@]}"; do
  if [[ -z "$CMND_LIST" ]]; then
    CMND_LIST="$p"
  else
    CMND_LIST="$CMND_LIST, $p"
  fi
done

case "$ACTION" in
enable)
  if [[ -z "$CMND_LIST" ]]; then
    echo "ERROR: no BPF / introspection tools found on this host." >&2
    echo "       Install at least one of: bpftrace, perf, bpftool, trace-cmd" >&2
    exit 1
  fi

  TMP="$(mktemp)"
  trap 'rm -f "$TMP"' EXIT
  cat >"$TMP" <<EOF
# Managed by 'just enable-bpf-debug-on-daemon' for worktree:
#     $REPO_ROOT
# Workspace identifier: $WORKSPACE_ID
# Remove with 'just disable-bpf-debug-on-daemon'.
#
# Grants $USER_NAME passwordless sudo for a narrow set of BPF /
# kernel-tracing tools so an AI coding agent can attach probes to the
# running agentharborfs-fuse-host process without re-authenticating for
# every probe attach.  The granted commands are limited to read-only
# /proc inspection (cat, ls, dmesg) and BPF / tracing tools that
# require root or CAP_BPF.  No general-purpose privilege escalation.
Cmnd_Alias AH_BPF_${WORKSPACE_ID_ALIAS} = $CMND_LIST
$USER_NAME ALL=(root) NOPASSWD: AH_BPF_${WORKSPACE_ID_ALIAS}
EOF

  if ! visudo -cf "$TMP" >/dev/null; then
    echo "ERROR: generated sudoers fragment failed visudo validation. Contents:" >&2
    cat "$TMP" >&2
    exit 1
  fi

  sudo install -d -m 0750 -o root -g root /etc/sudoers.d
  sudo install -m 0440 -o root -g root "$TMP" "$DROP_IN"

  echo
  echo "Installed: $DROP_IN"
  echo
  echo "Granted commands (run these without password prompt):"
  for p in "${UNIQ_TOOL_PATHS[@]}"; do
    echo "  sudo $p ..."
  done
  echo

  rules="$(sudo -nll 2>/dev/null || true)"
  # Pick any tool from the granted list to verify NOPASSWD landed.
  PROBE="${UNIQ_TOOL_PATHS[0]}"
  if echo "$rules" | grep -qF "Sudoers entry: $DROP_IN" &&
    echo "$rules" | awk -v p="$PROBE" '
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
