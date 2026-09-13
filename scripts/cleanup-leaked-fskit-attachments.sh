#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Sweep leaked AgentHarborFS FSKit disk-image attachments that accumulate when test
# processes are killed (SIGKILL / timeout / Ctrl-C) before FSKitMode::teardown()
# runs.
#
# Background
# ----------
# Every FSKit mount attaches a raw disk image via `hdiutil attach` (see
# crates/agentharborfs/src/modes/fskit.rs). Normal teardown detaches it, but a
# hard-killed process leaves the attachment behind - and because the process was
# killed, the Rust `TempDir` guard never runs either, so the backing image file
# also survives. macOS `fskitd` leaks one /dev/rdiskN descriptor per attached
# image and is SIP-protected (it cannot be restarted with `launchctl kickstart`),
# so once ~256 images accumulate, `fskitd` hits its RLIMIT_NOFILE ceiling and
# EVERY FSKit mount fails: the FS-module extensions it launches trap during
# sandbox initialization (EXC_BREAKPOINT / SIGTRAP) and `fskitd` logs
# "Too many open files". At that point only a reboot clears the wedged daemon.
#
# This sweep detaches the leaked attachments to keep `fskitd` below its
# descriptor ceiling, preventing the wedge from ever happening.
#
# Safety
# ------
# Only attachments whose backing-image path contains the `agentharborfs-fskit-`
# tempfile prefix are touched - never other disk images (installers, CI DMGs,
# the reusable APFS/FSKit test images, etc.). It is safe to run at any time, but
# is intended to run when no FSKit test suite is active (e.g. from
# `cleanup-test-filesystems.sh`).
#
# If some attachments are already wedged into `fskitd` (detach reports
# "Resource busy"), the daemon is already at its ceiling and a reboot is
# required; this script reports that and exits 0 so it never dead-ends a larger
# cleanup.

set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
  exit 0
fi

if ! command -v python3 >/dev/null 2>&1; then
  echo "cleanup-leaked-fskit-attachments: python3 not found; skipping sweep" >&2
  exit 0
fi

echo "Sweeping leaked AgentHarborFS FSKit attachments..."

# Enumerate (whole-disk-dev<TAB>image-path) for every attached image whose
# backing path contains the FSKitMode tempfile prefix. Parsing `hdiutil info
# -plist` (rather than mount(8)) is essential: the leaked attachments are
# attached-but-not-mounted and therefore invisible to `mount`.
LEAKED=()
while IFS= read -r line; do
  [[ -n "$line" ]] && LEAKED+=("$line")
done < <(
  hdiutil info -plist 2>/dev/null | python3 -c '
import sys, plistlib, re
try:
    info = plistlib.loads(sys.stdin.buffer.read())
except Exception:
    sys.exit(0)
for im in info.get("images", []):
    path = im.get("image-path", "") or ""
    if "agentharborfs-fskit-" not in path:
        continue
    entities = im.get("system-entities", []) or []
    whole = None
    for e in entities:
        dev = e.get("dev-entry") or ""
        if re.fullmatch(r"/dev/disk\d+", dev):
            whole = dev
            break
    if whole is None:
        for e in entities:
            if e.get("dev-entry"):
                whole = e["dev-entry"]
                break
    if whole:
        print(f"{whole}\t{path}")
'
)

detached=0
busy=0
busy_devs=()

if [[ ${#LEAKED[@]} -gt 0 ]]; then
  echo "Found ${#LEAKED[@]} leaked agentharborfs-fskit attachment(s)."
  for line in "${LEAKED[@]}"; do
    dev="${line%%$'\t'*}"
    path="${line#*$'\t'}"

    # A still-mounted volume makes `hdiutil detach` report "Resource busy".
    # Unmount it CLEANLY first — never `umount -f` / `diskutil unmount force`:
    # a forced unmount does not tear down the FileProvider-backed FSKit mount,
    # it leaves a zombie that stays registered in livefsd and keeps the device
    # pinned. A clean `umount` removes the registration and releases the device.
    while IFS= read -r mp; do
      [[ -n "$mp" ]] || continue
      umount "$mp" 2>/dev/null || true
    done < <(mount | awk -v dev="$dev" '$1 == dev { print $3 }')

    if hdiutil detach "$dev" >/dev/null 2>&1 ||
      hdiutil detach -force "$dev" >/dev/null 2>&1; then
      detached=$((detached + 1))
      # Remove the leaked backing-image directory (the TempDir that never
      # dropped). Guard on the `agentharborfs-fskit-` prefix so we never rm anything
      # unexpected.
      dir="$(dirname "$path")"
      case "$(basename "$dir")" in
      agentharborfs-fskit-*) rm -rf "$dir" 2>/dev/null || true ;;
      esac
    else
      busy=$((busy + 1))
      busy_devs+=("$dev")
    fi
  done
  echo "Detached $detached leaked attachment(s); $busy still busy."
else
  echo "No leaked agentharborfs-fskit attachments found."
fi

# Reap orphaned `ah-remote-session-daemon` processes (parent reparented to
# launchd, PID 1) left behind by the same killed test runs. Only truly orphaned
# ones are touched, so a daemon still owned by a live test runner is left alone.
reaped=0
orphans=()
while IFS= read -r pid; do
  [[ -n "$pid" ]] || continue
  ppid="$(ps -o ppid= -p "$pid" 2>/dev/null | tr -d ' ')"
  if [[ "$ppid" == "1" ]]; then
    orphans+=("$pid")
  fi
done < <(pgrep -f 'ah-remote-session-daemon' 2>/dev/null || true)

if [[ ${#orphans[@]} -gt 0 ]]; then
  echo "Reaping ${#orphans[@]} orphaned ah-remote-session-daemon process(es)..."
  for pid in "${orphans[@]}"; do
    kill "$pid" 2>/dev/null || true
  done
  sleep 1
  for pid in "${orphans[@]}"; do
    if kill -0 "$pid" 2>/dev/null; then
      kill -9 "$pid" 2>/dev/null || true
    fi
    reaped=$((reaped + 1))
  done
fi

if [[ "$busy" -gt 0 ]]; then
  cat >&2 <<EOF

WARNING: $busy leaked FSKit attachment(s) could not be detached ("Resource
busy"). This means macOS \`fskitd\` still holds their device descriptors and is
likely already at its file-descriptor ceiling - new FSKit mounts will fail with
a sandbox-init SIGTRAP. \`fskitd\` is SIP-protected and cannot be restarted, so
a REBOOT is required to clear it. After rebooting, re-run this sweep (or
\`just cleanup-test-filesystems\`) to reclaim the remaining attachments.
EOF
fi

echo "FSKit leak sweep complete (detached=$detached, busy=$busy, daemons_reaped=$reaped)."
