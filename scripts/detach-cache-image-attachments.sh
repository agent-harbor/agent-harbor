#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Detach every hdiutil disk-image attachment whose backing file lives under the
# agent-harbor cache directory ($CACHE_DIR) — i.e. the reusable test images
# `apfs_backing.sparseimage` and `fskit_backing.dmg`, plus any stale duplicates.
#
# Why this exists
# ---------------
# The cleanup path historically detached these by mount point
# (`hdiutil detach /Volumes/AH_test_apfs`) or by the saved device-file. When a
# run is aborted mid-way (e.g. `hdiutil create -fs APFS` fails, or an FSKit
# mount fails and the process exits), the attachment survives but is no longer
# reachable by mount point / device-file, so it leaks. Leaked attachments cause:
#   * APFS: `hdiutil create` / attach failing with "Resource busy", and
#     duplicate `AH_test_apfs` volumes that fool `hdiutil info | grep` checks.
#   * FSKit: fskitd keeps a stale mount-point registration for the leaked
#     attachment, so the next mount at the same path fails with LiveFS
#     `NSCocoaErrorDomain Code=516` ("Failed to store the mount point").
# Enumerating by backing-file path (via `hdiutil info -plist`) catches all of
# them regardless of mount/device-file state.
#
# fskitd probes every attached image and holds a descriptor on it; it is
# SIP-protected and cannot be restarted. If it is pinning a leaked attachment,
# `hdiutil detach -force` cannot free it and a reboot is required — this script
# reports that clearly and exits 0 so it never dead-ends a larger cleanup.

set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
  exit 0
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/test-filesystems-config.sh"

if ! command -v python3 >/dev/null 2>&1; then
  echo "detach-cache-image-attachments: python3 not found; skipping" >&2
  exit 0
fi

# Resolve the cache dir to its physical path so the prefix match is robust
# against symlinks (e.g. /Users vs /System/Volumes/Data/Users).
CACHE_REAL="$(cd "$CACHE_DIR" 2>/dev/null && pwd -P || echo "$CACHE_DIR")"

echo "Detaching leaked agent-harbor cache image attachments (under $CACHE_DIR)..."

ATTACHMENTS=()
while IFS= read -r line; do
  [[ -n "$line" ]] && ATTACHMENTS+=("$line")
done < <(
  hdiutil info -plist 2>/dev/null | CACHE_DIR="$CACHE_DIR" CACHE_REAL="$CACHE_REAL" python3 -c '
import os, sys, plistlib, re
prefixes = {p for p in (os.environ.get("CACHE_DIR",""), os.environ.get("CACHE_REAL","")) if p}
try:
    info = plistlib.loads(sys.stdin.buffer.read())
except Exception:
    sys.exit(0)
for im in info.get("images", []):
    path = im.get("image-path", "") or ""
    if not any(path.startswith(pre.rstrip("/") + "/") for pre in prefixes):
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

if [[ ${#ATTACHMENTS[@]} -eq 0 ]]; then
  echo "No agent-harbor cache image attachments found."
else
  echo "Found ${#ATTACHMENTS[@]} agent-harbor cache image attachment(s)."
  for line in "${ATTACHMENTS[@]}"; do
    dev="${line%%$'\t'*}"
    path="${line#*$'\t'}"
    # Cleanly unmount any volume on this device first. NEVER force-unmount an
    # FSKit mount: `diskutil unmountDisk force` / `umount -f` do not tear down
    # the FileProvider-backed volume — they leave a "zombie" that stays
    # registered in livefsd (blocking future mounts at that path with error
    # 516) and keeps the device pinned. A clean `umount` removes the livefsd
    # registration and releases the device (and even recovers a prior zombie).
    while IFS= read -r mp; do
      [[ -n "$mp" ]] || continue
      umount "$mp" 2>/dev/null || true
    done < <(mount | awk -v d="$dev" '$1 == d { print $3 }')
    ok=false
    for _ in 1 2 3 4 5; do
      if hdiutil detach "$dev" >/dev/null 2>&1 ||
        hdiutil detach -force "$dev" >/dev/null 2>&1; then
        ok=true
        break
      fi
      sleep 1
    done
    if $ok; then
      echo "  detached $dev ($(basename "$path"))"
      detached=$((detached + 1))
    else
      echo "  BUSY $dev ($(basename "$path")) — fskitd is pinning it" >&2
      busy=$((busy + 1))
    fi
  done
fi

if [[ "$busy" -gt 0 ]]; then
  cat >&2 <<EOF

WARNING: $busy cache image attachment(s) could not be detached ("Resource
busy") because macOS \`fskitd\` is pinning their descriptors. \`fskitd\` cannot
be restarted via \`launchctl\` under SIP, but it CAN be reset reboot-free with
\`sudo killall fskitd\`. Run \`scripts/reset-fskitd.sh\` (or \`just
cleanup-test-filesystems\`, which escalates to it) to release them without a
reboot. Until then, APFS create may report "Resource busy" and FSKit mounts may
fail with LiveFS error 516.
EOF
fi

echo "Cache image detach complete (detached=$detached, busy=$busy)."
