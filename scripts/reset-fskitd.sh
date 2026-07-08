#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Reboot-free recovery for a wedged macOS FSKit stack.
#
# Two failure modes accumulate from unclean FSKit teardown (a force-unmount, a
# force-detach of a live backing device, or — historically — repeated failed
# mounts):
#
#   1. Phantom mount registrations: `livefsd`'s settings file
#      (/Library/Application Support/livefsd/settings.plist) keeps a `mountedOn`
#      entry for a volume that is no longer actually mounted. The next mount at
#      that path fails inside fskitd with LiveFS `NSCocoaErrorDomain Code=516`
#      ("Failed to store the mount point").
#   2. Descriptor exhaustion: `fskitd` opens (and pins) one /dev/rdiskN per
#      attached image and never releases leaked ones; once it nears its
#      RLIMIT_NOFILE ceiling, EVERY FSKit mount fails with a sandbox-init
#      SIGTRAP and fskitd logs "Too many open files".
#
# `fskitd` holds this state in memory and is SIP-protected, so editing the
# settings file or `launchctl kickstart -k` cannot fix it. BUT `sudo killall
# fskitd` is NOT SIP-blocked, and fskitd is launch-on-demand — so the reboot-
# free reset is: kill fskitd, clear the now-stale livefsd registrations while it
# is down (the edit sticks because nothing rewrites the file), then let the next
# FSKit operation respawn a fresh fskitd against a clean registry. A fresh
# fskitd also starts with zero pinned descriptors, curing the exhaustion.
#
# Usage:
#   reset-fskitd.sh --check   # exit 0 if a reset is warranted, 1 if not
#   reset-fskitd.sh           # reset only if warranted (confirmed exhaustion/phantom)
#   reset-fskitd.sh --force   # reset unconditionally (still requires no live FSKit mounts)
#
# Requires root (uses `killall` and edits a root-owned settings file). Intended
# to be invoked by the privileged ah-fs-snapshots daemon or by
# cleanup-test-filesystems.sh as an escalation.

set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
  exit 0
fi

SETTINGS="/Library/Application Support/livefsd/settings.plist"
# fskitd's default soft descriptor limit; treat "close to it" as exhaustion.
FD_WARN_THRESHOLD="${AH_FSKITD_FD_WARN:-200}"

MODE="reset"
case "${1:-}" in
--check) MODE="check" ;;
--force) MODE="force" ;;
"") MODE="reset" ;;
*)
  echo "usage: reset-fskitd.sh [--check|--force]" >&2
  exit 2
  ;;
esac

# --- Detection -------------------------------------------------------------

# Mount points currently backed by a live FSKit (AgentHarborFS) mount.
live_fskit_mounts() {
  mount 2>/dev/null | awk '/AgentHarborFS/ { print $3 }'
}

# Registrations in livefsd's settings whose mountedOn path is NOT actually
# mounted right now — i.e. phantoms left by unclean teardown.
phantom_count() {
  [[ -r "$SETTINGS" ]] || sudo test -r "$SETTINGS" || return 0
  local live
  live="$(live_fskit_mounts)"
  sudo plutil -p "$SETTINGS" 2>/dev/null |
    sed -n 's/.*"mountedOn" => "\(.*\)"/\1/p' |
    while IFS= read -r m; do
      [[ -n "$m" ]] || continue
      if ! grep -qxF "$m" <<<"$live"; then
        echo "$m"
      fi
    done | grep -c . || true
}

# fskitd open descriptor count (0 if not running).
fskitd_fd_count() {
  local pid
  pid="$(pgrep -x fskitd | head -1)"
  [[ -n "$pid" ]] || {
    echo 0
    return
  }
  sudo lsof -p "$pid" 2>/dev/null | grep -c CHR || true
}

PHANTOMS="$(phantom_count)"
FDCOUNT="$(fskitd_fd_count)"
WARRANTED=0
REASONS=()
if [[ "$PHANTOMS" -gt 0 ]]; then
  WARRANTED=1
  REASONS+=("$PHANTOMS phantom livefsd registration(s)")
fi
if [[ "$FDCOUNT" -ge "$FD_WARN_THRESHOLD" ]]; then
  WARRANTED=1
  REASONS+=("fskitd holding $FDCOUNT descriptors (>= $FD_WARN_THRESHOLD)")
fi

if [[ "$MODE" == "check" ]]; then
  if [[ "$WARRANTED" -eq 1 ]]; then
    echo "fskitd reset warranted: ${REASONS[*]}"
    exit 0
  fi
  echo "fskitd reset not warranted (phantoms=$PHANTOMS, fskitd_fds=$FDCOUNT)."
  exit 1
fi

if [[ "$MODE" == "reset" && "$WARRANTED" -eq 0 ]]; then
  echo "fskitd reset not warranted (phantoms=$PHANTOMS, fskitd_fds=$FDCOUNT); skipping. Use --force to override."
  exit 0
fi

# --- Safety gate: never reset while a real FSKit volume is mounted ---------
LIVE="$(live_fskit_mounts)"
if [[ -n "$LIVE" ]]; then
  echo "Refusing to reset fskitd: live AgentHarborFS mount(s) present:" >&2
  echo "$LIVE" | sed 's/^/  /' >&2
  echo "Unmount them first (clean 'umount <path>'), then re-run." >&2
  exit 1
fi

# --- Reset -----------------------------------------------------------------
echo "Resetting fskitd (reason: ${REASONS[*]:-forced})..."

# 1. Kill fskitd. Not SIP-blocked (unlike `launchctl kickstart -k`). It is
#    launch-on-demand, so it stays down until the next FSKit operation.
sudo killall fskitd 2>/dev/null || true
# Give launchd/the kernel a moment to tear it down.
for _ in 1 2 3 4 5; do
  pgrep -x fskitd >/dev/null 2>&1 || break
  sleep 1
done

# 2. Clear stale registrations while fskitd is down (the edit sticks because
#    nothing is running to rewrite the file from memory). With no live FSKit
#    mount, every remaining entry is stale.
if sudo test -f "$SETTINGS"; then
  sudo /usr/libexec/PlistBuddy -c "Delete :mounts" -c "Add :mounts array" "$SETTINGS" >/dev/null 2>&1 ||
    echo "  (could not rewrite $SETTINGS; a fresh fskitd will still reconcile it)" >&2
  echo "  cleared livefsd mount registry"
fi

# 3. Reclaim leaked cache-image attachments — now detachable since fskitd
#    released its descriptor pins.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -x "$SCRIPT_DIR/detach-cache-image-attachments.sh" ]]; then
  "$SCRIPT_DIR/detach-cache-image-attachments.sh" || true
fi

echo "fskitd reset complete. A fresh fskitd will spawn on the next FSKit mount."
