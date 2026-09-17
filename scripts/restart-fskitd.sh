#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Restart macOS `fskitd` so a freshly installed/updated AgentHarborFS FSKit extension
# is picked up (clears fskitd's in-memory extension cache / "blacklist"). fskitd
# is launch-on-demand, so "restart" means: stop it and let the next FSKit
# operation respawn a fresh one.
#
# Method selection (most appropriate first) — see
# specs/Public/AgentHarborFS/FsKit-Resource-Management.md (A2/A5):
#   1. Privileged daemon, NO sudo: if the ah-fs-snapshots daemon is running it
#      runs as root and can reset fskitd for us (`ah system reset-fskitd`).
#   2. sudo escalation, method chosen by SIP status:
#        - SIP DISABLED: `launchctl kickstart -k` (the "clean" restart; allowed).
#        - SIP ENABLED:  `killall fskitd` — kickstart is SIP-blocked here
#          ("Operation not permitted"), but killall is not.
#
# fskitd MUST NOT be killed while a live AgentHarborFS mount exists (a forced
# teardown zombies the mount), so we refuse in that case.
#
# Historical note: this script used to be `fskitd-kickstart.sh` and always ran
# `launchctl kickstart -k`, which silently no-ops under SIP (the common case) —
# so a freshly deployed extension was never actually picked up. Renamed and
# generalized to pick a method that actually works.
set -euo pipefail

[ "$(uname -s)" = "Darwin" ] || exit 0

FSKITD_SERVICE="system/com.apple.filesystems.fskitd"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

sip_enabled() {
  # Default to "enabled" (the safe assumption) if csrutil is unavailable.
  ! csrutil status 2>/dev/null | grep -qi "disabled"
}

live_agentharborfs_mount() {
  mount 2>/dev/null | grep -q "AgentHarborFS"
}

find_ah() {
  local c
  for c in "$REPO_ROOT/target/debug/ah" "$REPO_ROOT/target/release/ah"; do
    [ -x "$c" ] && {
      printf '%s' "$c"
      return 0
    }
  done
  command -v ah 2>/dev/null && return 0
  return 1
}

if live_agentharborfs_mount; then
  echo "⚠️  restart-fskitd: a live AgentHarborFS mount is present; refusing to" >&2
  echo "    restart fskitd (killing it would zombie the mount). Unmount first." >&2
  exit 1
fi

# 1) Prefer the privileged daemon — no interactive sudo needed.
if pgrep -f 'ah-fs-snapshots-daemon' >/dev/null 2>&1; then
  if AH_BIN="$(find_ah)" && "$AH_BIN" system reset-fskitd --force >/dev/null 2>&1; then
    echo "✅ restart-fskitd: fskitd reset via the ah-fs-snapshots daemon (no sudo)."
    exit 0
  fi
  echo "ℹ️  restart-fskitd: daemon present but reset via ah failed; escalating to sudo." >&2
fi

# 2) Escalate to sudo; choose the method by SIP status.
if sip_enabled; then
  echo "🔄 restart-fskitd: SIP enabled → sudo killall fskitd (kickstart is SIP-blocked)."
  if sudo /usr/bin/killall fskitd 2>/dev/null; then
    echo "✅ fskitd killed; a fresh instance respawns on the next FSKit operation."
  else
    echo "ℹ️  fskitd was not running (launch-on-demand); nothing to kill."
  fi
else
  echo "🔄 restart-fskitd: SIP disabled → sudo launchctl kickstart -k."
  sudo /bin/launchctl kickstart -k "$FSKITD_SERVICE" ||
    echo "⚠️  Failed to kickstart fskitd (continuing anyway)."
fi
