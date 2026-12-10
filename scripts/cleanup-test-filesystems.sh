#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Source shared configuration
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
# Prefer NixOS's setuid sudo wrapper over the plain store copy.
source "$SCRIPT_DIR/lib/suid-wrappers-path.sh"
source "$SCRIPT_DIR/test-filesystems-config.sh"
source "$SCRIPT_DIR/lib/zfs-test-cleanup.sh"

is_interactive_terminal() {
  [ -t 0 ] && [ -t 1 ]
}

confirm_yes() {
  local prompt="$1"
  local reply

  if ! is_interactive_terminal; then
    return 1
  fi

  printf "%s [y/N] " "$prompt"
  IFS= read -r reply || return 1
  case "$reply" in
  y | Y | yes | YES | Yes)
    return 0
    ;;
  *)
    return 1
    ;;
  esac
}

path_has_directory_entry() {
  local path="$1"
  local parent
  local base
  local entry

  parent="$(dirname "$path")"
  base="$(basename "$path")"
  [ -d "$parent" ] || return 1

  for entry in "$parent"/* "$parent"/.[!.]* "$parent"/..?*; do
    if [ "$entry" = "$parent/$base" ]; then
      return 0
    fi
  done

  return 1
}

print_fskit_manual_recovery() {
  cat <<EOF
Manual FSKit recovery commands:
  sudo launchctl kickstart -k system/com.apple.filesystems.fskitd
  sudo launchctl kickstart -k system/com.apple.fskit.fskit_helper
  sudo /sbin/umount -f "$FSKIT_MOUNT_POINT"
  sudo /sbin/umount -f "$FSKIT_BUMP_MOUNT_POINT"
  just cleanup-test-filesystems

If the mountpoint still returns Input/output error after restarting FSKit,
rebooting macOS may be required.
EOF
}

offer_fskit_recovery() {
  local found=0
  local mountpoint

  for mountpoint in "$FSKIT_MOUNT_POINT" "$FSKIT_BUMP_MOUNT_POINT"; do
    if path_has_directory_entry "$mountpoint"; then
      found=1
      echo "FSKit mountpoint still exists after teardown: $mountpoint" >&2
    fi
  done

  if [ "$found" -eq 0 ]; then
    return 1
  fi

  echo "FSKit mountpoint cleanup appears stale or busy." >&2
  echo "Restarting macOS FSKit services may clear the kernel-side state." >&2

  if ! is_interactive_terminal; then
    print_fskit_manual_recovery >&2
    return 1
  fi

  if ! confirm_yes "Run FSKit recovery commands now?"; then
    print_fskit_manual_recovery >&2
    return 1
  fi

  echo "Running FSKit recovery commands..."
  sudo launchctl kickstart -k system/com.apple.filesystems.fskitd || true
  sudo launchctl kickstart -k system/com.apple.fskit.fskit_helper || true
  sudo /sbin/umount -f "$FSKIT_MOUNT_POINT" 2>/dev/null || true
  sudo /sbin/umount -f "$FSKIT_BUMP_MOUNT_POINT" 2>/dev/null || true
  rmdir "$FSKIT_MOUNT_POINT" 2>/dev/null || true
  rmdir "$FSKIT_BUMP_MOUNT_POINT" 2>/dev/null || true
}

echo "Cleaning up test filesystems..."
ZFS_CLEANUP_FAILED=0

# Clean up ZFS — handle both native and file-backed modes.
if command -v zfs >/dev/null 2>&1; then
  if [ -n "${AH_ZFS_TEST_DATASET:-}" ]; then
    SHARED_ZFS_TEST_DATASET="$AH_ZFS_TEST_DATASET"
  elif [ -n "${AH_ZFS_NATIVE_PARENT:-}" ]; then
    SHARED_ZFS_TEST_DATASET="$AH_ZFS_NATIVE_PARENT/$ZFS_POOL/test_dataset"
  else
    SHARED_ZFS_TEST_DATASET="$ZFS_POOL/test_dataset"
  fi
  if ! cleanup_legacy_zfs_workspace_pairs_exact "$SHARED_ZFS_TEST_DATASET"; then
    ZFS_CLEANUP_FAILED=1
  fi
  if ! cleanup_branch_zfs_workspace_chains_exact "$SHARED_ZFS_TEST_DATASET"; then
    ZFS_CLEANUP_FAILED=1
  fi
  if ! cleanup_scoped_zfs_test_residue_exact "$SHARED_ZFS_TEST_DATASET"; then
    ZFS_CLEANUP_FAILED=1
  fi

  # Clean up the native dataset if it exists. An empty baseline tree (the
  # parent and test_dataset, no snapshot, no data) is kept, since
  # create-test-filesystems reuses it; anything else is destroyed one exact
  # resource at a time and fails the cleanup when that destroy fails.
  if [ -n "${AH_ZFS_NATIVE_PARENT:-}" ]; then
    NATIVE_DATASET="$AH_ZFS_NATIVE_PARENT/$ZFS_POOL"
    if zfs list "$NATIVE_DATASET" >/dev/null 2>&1; then
      echo "Cleaning native ZFS test tree $NATIVE_DATASET one exact resource at a time..."
      if ! cleanup_native_zfs_test_tree_exact "$NATIVE_DATASET"; then
        ZFS_CLEANUP_FAILED=1
      fi
    fi
  fi

  # Also clean up file-backed pool if it exists (leftover from old setup).
  if zpool list "$ZFS_POOL" >/dev/null 2>&1; then
    echo "Destroying file-backed ZFS pool $ZFS_POOL..."
    if ! destroy_zfs_test_tree_exact "$ZFS_POOL"; then
      ZFS_CLEANUP_FAILED=1
    fi
    if ! sudo zpool destroy "$ZFS_POOL" 2>/dev/null; then
      ZFS_CLEANUP_FAILED=1
    fi
  fi

  # Remove backing file if present.
  if [ -f "$ZFS_FILE" ]; then
    echo "Removing ZFS backing file..."
    rm -f "$ZFS_FILE"
  fi
fi

# Clean up Btrfs
BTRFS_MOUNT="$CACHE_DIR/btrfs_mount"
if [ -b "$BTRFS_LOOP" ] || mountpoint -q "$BTRFS_MOUNT" 2>/dev/null; then
  echo "Unmounting and cleaning up Btrfs..."
  if mountpoint -q "$BTRFS_MOUNT" 2>/dev/null; then
    # A plain umount fails if the mount is momentarily busy (e.g. a process
    # still holds a CWD or open file under it). Report who's holding it, then
    # retry and fall back to a lazy unmount so a transient holder doesn't dead-end
    # the whole cleanup at the final "still mounted" guard.
    if ! sudo umount "$BTRFS_MOUNT" 2>/dev/null; then
      echo "  Btrfs mount busy; processes holding $BTRFS_MOUNT:" >&2
      sudo fuser -vm "$BTRFS_MOUNT" 2>&1 | sed 's/^/    /' >&2 || true
      sudo umount "$BTRFS_MOUNT" 2>/dev/null ||
        sudo umount -l "$BTRFS_MOUNT" 2>/dev/null ||
        echo "  WARNING: Failed to unmount $BTRFS_MOUNT" >&2
    fi
  fi
  sudo losetup -d "$BTRFS_LOOP" 2>/dev/null || true
fi

# Drop the mountpoint itself, now that nothing is mounted on it. An older
# create-test-filesystems.sh made this directory with `sudo mkdir -p`, so on a
# host that has run one it is root-owned and only root can unlink it. rmdir
# (not rm -rf) so a still-mounted or non-empty directory is left intact for the
# guard further down to report.
if [ -d "$BTRFS_MOUNT" ] && ! mountpoint -q "$BTRFS_MOUNT" 2>/dev/null; then
  rmdir "$BTRFS_MOUNT" 2>/dev/null ||
    sudo rmdir "$BTRFS_MOUNT" 2>/dev/null ||
    true
fi

# Clean up FUSE/AgentHarborFS
echo "Cleaning up FUSE/AgentHarborFS test filesystem..."
if [ -f "$FUSE_PID_FILE" ]; then
  FUSE_PID=$(cat "$FUSE_PID_FILE" 2>/dev/null || echo "")
  if [ -n "$FUSE_PID" ] && kill -0 "$FUSE_PID" 2>/dev/null; then
    echo "Stopping FUSE host (PID $FUSE_PID)..."
    kill "$FUSE_PID" 2>/dev/null || true
    sleep 1
    # Force kill if still running
    if kill -0 "$FUSE_PID" 2>/dev/null; then
      kill -9 "$FUSE_PID" 2>/dev/null || true
    fi
  fi
  rm -f "$FUSE_PID_FILE"
fi

if mount | grep -q "$FUSE_MOUNT_POINT"; then
  echo "Unmounting FUSE filesystem..."
  fusermount -u "$FUSE_MOUNT_POINT" 2>/dev/null ||
    fusermount3 -u "$FUSE_MOUNT_POINT" 2>/dev/null ||
    umount "$FUSE_MOUNT_POINT" 2>/dev/null ||
    umount -f "$FUSE_MOUNT_POINT" 2>/dev/null ||
    diskutil unmount force "$FUSE_MOUNT_POINT" 2>/dev/null ||
    true
fi

if [ -d "$FUSE_MOUNT_POINT" ]; then
  rmdir "$FUSE_MOUNT_POINT" 2>/dev/null || true
fi
rm -f "$FUSE_CONFIG_FILE"

# Clean up APFS (macOS only)
if [[ "$(uname -s)" == "Darwin" ]]; then
  echo "Cleaning up APFS test filesystem..."
  # Detach the APFS volume if mounted (fast path for the common case).
  hdiutil detach "/Volumes/$APFS_VOLNAME" 2>/dev/null || true
  # Also detach any leaked/duplicate attachments of the reusable cache images
  # (apfs_backing.sparseimage, fskit_backing.dmg) that a prior aborted run left
  # behind. These are keyed by backing-file path, not mount point, so this
  # catches attachments that `hdiutil detach /Volumes/...` and the FSKit
  # device-file teardown below cannot see. Must run before `rm -f` so we do not
  # unlink a still-attached image (which would strand the attachment).
  "$SCRIPT_DIR/detach-cache-image-attachments.sh" || true
  # Remove the sparse image file
  rm -f "$APFS_FILE"
fi

# Clean up FSKit/AgentHarborFS (macOS only)
if [[ "$(uname -s)" == "Darwin" ]]; then
  echo "Cleaning up FSKit/AgentHarborFS test filesystems..."

  # The teardown uses `ah system unmount-fskit`, which handles unmount
  # (with force fallback), hdiutil detach (using the saved device path),
  # backing-image deletion, and mount-point directory cleanup as a single
  # idempotent step. See `crates/ah-cli/src/system.rs::unmount_fskit`.
  AH_BIN="$TARGET_ROOT/debug/ah"

  if [ -x "$AH_BIN" ]; then
    "$AH_BIN" system unmount-fskit \
      --mount-point "$FSKIT_MOUNT_POINT" \
      --device-file "$FSKIT_DEVICE_FILE" \
      --remove-image "$FSKIT_FILE" || true
    "$AH_BIN" system unmount-fskit \
      --mount-point "$FSKIT_BUMP_MOUNT_POINT" \
      --device-file "$FSKIT_BUMP_DEVICE_FILE" \
      --remove-image "$FSKIT_BUMP_FILE" || true
  else
    echo "WARNING: $AH_BIN not built; skipping FSKit teardown. Run \`just build-rust-test-binaries\` first." >&2
  fi

  # Drop the current-mount pointers and the now-empty unique-mount base dirs so a
  # later resolve falls back to the legacy path rather than a removed directory
  # (M6, §3.2). rmdir is used so a still-mounted/non-empty dir is left intact.
  rm -f "$FSKIT_MOUNT_POINTER" "$FSKIT_BUMP_MOUNT_POINTER" 2>/dev/null || true
  rmdir "$FSKIT_MOUNT_BASE" "$FSKIT_BUMP_MOUNT_BASE" 2>/dev/null || true

  # --- Clean up orphaned agentharborfs-fskit-* attachments ---
  # FSKitMode::setup() attaches a raw disk image per mount; a test process that
  # is killed before teardown runs leaks the attachment (and its backing image).
  # These leaks are attached-but-not-mounted, so they are invisible to mount(8);
  # the shared sweep enumerates them via `hdiutil info` and detaches them, which
  # is critical because macOS `fskitd` leaks a descriptor per attached image and
  # wedges every FSKit mount once it hits its file-descriptor ceiling. The sweep
  # also reaps orphaned ah-remote-session-daemon processes from killed runs.
  "$SCRIPT_DIR/cleanup-leaked-fskit-attachments.sh" || true

  # Also clean up any leftover temp directories under $TMPDIR (the sweep removes
  # the per-attachment backing dirs, but a directory whose attachment was
  # already gone is only cleaned here).
  find "${TMPDIR:-/tmp}" -maxdepth 1 -name 'agentharborfs-fskit-*' -type d -exec rm -rf {} + 2>/dev/null || true

  # Escalation: if the FSKit stack is wedged — phantom livefsd registrations
  # left by unclean teardown (which fail future mounts with LiveFS error 516),
  # or fskitd near its descriptor ceiling — reset it WITHOUT a reboot. The
  # script self-gates: it acts only when it confirms exhaustion/phantoms AND no
  # live AgentHarborFS mount is present, so it is safe to call unconditionally.
  "$SCRIPT_DIR/reset-fskitd.sh" || true

  # Clean up capacity-mode BumpAllocator backing files. New development/test
  # builds place them under the worktree-local AGENTHARBORFS_BUMP_BACKING_DIR. Older
  # installed FSKit extensions created them in the app-extension container temp
  # directory, so remove that legacy pattern as well to recover from interrupted
  # test runs.
  if [[ -n "${AGENTHARBORFS_BUMP_BACKING_DIR:-}" ]]; then
    case "$AGENTHARBORFS_BUMP_BACKING_DIR" in
    "$REPO_ROOT"/target/*)
      rm -rf "$AGENTHARBORFS_BUMP_BACKING_DIR"
      mkdir -p "$AGENTHARBORFS_BUMP_BACKING_DIR"
      ;;
    *)
      echo "WARNING: refusing to clean non-worktree AGENTHARBORFS_BUMP_BACKING_DIR=$AGENTHARBORFS_BUMP_BACKING_DIR" >&2
      ;;
    esac
  fi
  LEGACY_BUMP_TMP="$HOME/Library/Containers/com.agentharbor.AgentHarbor.AgentHarborFS/Data/tmp"
  if [[ -d "$LEGACY_BUMP_TMP" ]]; then
    find "$LEGACY_BUMP_TMP" -maxdepth 1 -name 'agentharborfs-bump-*.raw' -type f -delete 2>/dev/null || true
  fi
fi

# Clean up WinFsp/AgentHarborFS (Windows/MSYS only)
if [[ "$(uname -s)" == MSYS_NT* ]] || [[ "$(uname -s)" == MINGW* ]]; then
  echo "Cleaning up WinFsp/AgentHarborFS test filesystem..."
  if [ -f "$WIN_WINFSP_PID_FILE" ]; then
    WINFSP_PID=$(cat "$WIN_WINFSP_PID_FILE" 2>/dev/null || echo "")
    if [ -n "$WINFSP_PID" ]; then
      # Use taskkill to terminate the process tree (cmd.exe + WinFsp host)
      taskkill //f //t //pid "$WINFSP_PID" >/dev/null 2>&1 || true
      echo "Stopped WinFsp host (PID $WINFSP_PID)"
    fi
    rm -f "$WIN_WINFSP_PID_FILE"
  fi
fi

# Remove files (only if no filesystems are still mounted under it)
if mount | grep -q "$CACHE_DIR"; then
  echo "WARNING: Filesystems still mounted under $CACHE_DIR — skipping removal" >&2
  echo "Run 'mount | grep $CACHE_DIR' to see what's still mounted." >&2
  if [[ "$(uname -s)" != "Darwin" ]] || ! offer_fskit_recovery || mount | grep -q "$CACHE_DIR"; then
    exit 1
  fi
fi

# Remove the shared cache directory. A plain `rm -rf` is not enough on a host
# where any earlier run created part of it as root (an older
# create-test-filesystems.sh, or these scripts invoked through sudo): unlinking
# an entry needs write permission on its parent, so one root-owned directory
# stops the whole removal and the next worktree's clean-restart never gets to
# recreate the test filesystems. Escalate instead of failing -- the guard above
# has already established that nothing is mounted underneath.
remove_cache_dir() {
  rm -rf "$CACHE_DIR" 2>/dev/null && return 0

  case "$CACHE_DIR" in
  "$HOME"/.cache/?*) ;;
  *)
    echo "ERROR: refusing to sudo-remove a CACHE_DIR outside \$HOME/.cache: $CACHE_DIR" >&2
    return 1
    ;;
  esac

  echo "  $CACHE_DIR holds root-owned leftovers from another worktree; removing with sudo..."
  sudo rm -rf "$CACHE_DIR"
}

if ! remove_cache_dir; then
  if [[ "$(uname -s)" != "Darwin" ]] || ! offer_fskit_recovery || ! remove_cache_dir; then
    echo "ERROR: Failed to remove $CACHE_DIR after cleanup." >&2
    exit 1
  fi
fi

if [ "$ZFS_CLEANUP_FAILED" -ne 0 ]; then
  echo "ERROR: exact ZFS test cleanup left residue; see warnings above." >&2
  exit 1
fi

echo "Cleanup complete."
