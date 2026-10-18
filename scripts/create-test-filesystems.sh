#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
# Prefer NixOS's setuid sudo wrapper over the plain store copy.
source "$SCRIPT_DIR/lib/suid-wrappers-path.sh"
source "$SCRIPT_DIR/test-filesystems-config.sh"
# Populates AH_TEST_FUSE_UNAVAILABLE when FUSE can't be used on this host so the
# FUSE/AgentHarborFS mount section below is skipped instead of building a FUSE host
# and failing at mount time (e.g. macOS without macFUSE).
source "$SCRIPT_DIR/lib/detect-fuse.sh"
# Defines and enforces the complete delegation required by the ZFS test
# lifecycle for both newly created and pre-existing datasets.
source "$SCRIPT_DIR/lib/zfs-test-delegation.sh"

# Run a `zfs` command unprivileged when the caller already holds the delegation
# for it, and only fall back to `sudo` when that genuinely fails.
#
# Native-dataset mode used to escalate unconditionally. That is wrong in two
# situations we now support. A developer whose parent dataset is already
# delegated (`zfs allow`) does not need `sudo` to create a child dataset, and a
# container holding a dataset delegated with `zfs zone` may have no `sudo` at
# all. See docs/research/Unprivileged-ZFS-Branching-And-Namespace-Delegation.md
# for what delegation does and does not cover — notably that it does NOT cover
# mounting outside a zone, which is why the privileged daemon still exists.
ah_zfs() {
  local out rc
  out="$(zfs "$@" 2>&1)"
  rc=$?
  if [ "$rc" -eq 0 ]; then
    return 0
  fi
  # A delegated `zfs create`/`clone` CREATES the dataset and still exits
  # non-zero, because ZFS on Linux will not let a non-root user mount it:
  #   "filesystem successfully created, but it may only be mounted by root"
  # That is success for our purposes — the daemon does the mounting. Escalating
  # here would re-run the command and fail with "dataset already exists".
  if printf '%s' "$out" | grep -q 'may only be mounted by root'; then
    return 0
  fi
  if ! command -v sudo >/dev/null 2>&1; then
    printf '%s\n' "$out" >&2
    return "$rc"
  fi
  sudo zfs "$@"
}

echo "Creating reusable test filesystems in $CACHE_DIR"
echo "These filesystems will be shared across git worktrees and persist between test runs."
echo ""

# Enable unprivileged user namespaces for Btrfs operations (Linux only)
if [[ "$(uname -s)" == "Linux" ]]; then
  echo "Enabling unprivileged user namespaces for Btrfs operations..."
  sudo sysctl -w kernel.unprivileged_userns_clone=1 >/dev/null 2>&1 || echo "Warning: Could not enable unprivileged user namespaces"
else
  echo "Skipping Linux-specific kernel configuration on $(uname -s)"
fi

# Compute GID for chown calls (Linux/macOS only; not needed on Windows/MSYS)
if [[ "$(uname -s)" != MSYS_NT* ]] && [[ "$(uname -s)" != MINGW* ]]; then
  GID=$(id -g "$USER")
fi

# Create cache directory. Owned by the invoking user even when this script is
# run through sudo, so the next worktree's cleanup can remove it (see
# ah_mkdir_user_owned in test-filesystems-config.sh).
ah_mkdir_user_owned "$CACHE_DIR"

# Check if ZFS is available
if command -v zfs >/dev/null 2>&1; then
  if [ -n "${AH_ZFS_NATIVE_PARENT:-}" ]; then
    # ── Native dataset mode ──────────────────────────────────────────
    # Create a child dataset on the host ZFS pool. This is much faster
    # than a file-backed pool because it uses real disk I/O.
    echo "Setting up ZFS test filesystem (native dataset under $AH_ZFS_NATIVE_PARENT)..."

    ZFS_DATASET="$AH_ZFS_NATIVE_PARENT/$ZFS_POOL/test_dataset"
    ZFS_PARENT="$AH_ZFS_NATIVE_PARENT/$ZFS_POOL"

    # Mountpoint for the test dataset.
    ZFS_NATIVE_MOUNT="/$AH_ZFS_NATIVE_PARENT/$ZFS_POOL"
    MOUNTPOINT="$ZFS_NATIVE_MOUNT/test_dataset"
    ZFS_DATASET_WAS_CREATED=0

    # canmount=noauto on both datasets: the host's zfs-mount.service must NOT
    # mount them at boot. When it did, services started at boot in their own
    # mount namespace (CI runner sandboxes, systemd units with private
    # mounts) captured the mount, and `cleanup-test-filesystems` then failed
    # with "dataset is busy" until those processes were replaced (observed on
    # high-mem-server after a reboot, 2026-10-14). This script mounts them
    # explicitly instead, on every run.
    ah_mount_native_test_dataset() {
      local ds="$1"
      if [ "$(zfs get -H -o value canmount "$ds")" != "noauto" ]; then
        sudo zfs set canmount=noauto "$ds"
      fi
      if [ "$(zfs get -H -o value mounted "$ds")" != "yes" ]; then
        sudo zfs mount "$ds"
      fi
    }

    # Create parent dataset if needed.
    if ! zfs list "$ZFS_PARENT" >/dev/null 2>&1; then
      echo "Creating dataset $ZFS_PARENT..."
      ah_zfs create -o canmount=noauto -o mountpoint="$ZFS_NATIVE_MOUNT" "$ZFS_PARENT"
    fi
    ah_mount_native_test_dataset "$ZFS_PARENT"

    # Create test_dataset if needed.
    if ! zfs list "$ZFS_DATASET" >/dev/null 2>&1; then
      echo "Creating dataset $ZFS_DATASET..."
      ah_zfs create -o canmount=noauto -o mountpoint="$ZFS_NATIVE_MOUNT/test_dataset" "$ZFS_DATASET"
      # Set a quota to prevent unbounded growth.
      # `quota` cannot be set from inside a user namespace (zfs-zone(8)), so a
      # delegated container leaves it to whoever provisioned the dataset.
      ah_zfs set quota="$AH_TEST_FS_SIZE" "$ZFS_PARENT" ||
        echo "Note: could not set quota on $ZFS_PARENT; the provisioner owns it."
      ZFS_DATASET_WAS_CREATED=1
      echo "Native ZFS dataset created at $ZFS_NATIVE_MOUNT/test_dataset (quota: $AH_TEST_FS_SIZE)."
    else
      echo "Native ZFS dataset $ZFS_DATASET already exists."
      # Fix mountpoint if it's 'none' (e.g., from a previous failed setup).
      MOUNTPOINT=$(zfs get -H -o value mountpoint "$ZFS_DATASET")
      if [ "$MOUNTPOINT" = "none" ] || [ "$MOUNTPOINT" = "-" ]; then
        echo "Fixing missing mountpoint..."
        ah_zfs set mountpoint="$ZFS_NATIVE_MOUNT/test_dataset" "$ZFS_DATASET"
        ah_zfs set mountpoint="$ZFS_NATIVE_MOUNT" "$ZFS_PARENT"
        MOUNTPOINT="$ZFS_NATIVE_MOUNT/test_dataset"
      fi

    fi
    ah_mount_native_test_dataset "$ZFS_DATASET"
    ah_ensure_zfs_test_dataset_access \
      "$USER" "$GID" "$ZFS_DATASET" "$MOUNTPOINT" "$ZFS_DATASET_WAS_CREATED"
  else
    # ── File-backed pool mode ────────────────────────────────────────
    echo "Setting up ZFS test filesystem (file-backed pool)..."

    # Create backing file if it doesn't exist
    if [ ! -f "$ZFS_FILE" ]; then
      echo "Creating ${AH_TEST_FS_SIZE} ZFS backing file..."
      sudo truncate -s "$AH_TEST_FS_SIZE" "$ZFS_FILE"
      sudo chown "$USER:$GID" "$ZFS_FILE"
    else
      echo "ZFS backing file already exists."
    fi

    # Create pool if it doesn't exist
    if ! zpool list "$ZFS_POOL" >/dev/null 2>&1; then
      echo "Creating ZFS pool (requires sudo)..."
      sudo zpool create "$ZFS_POOL" "$ZFS_FILE"
      sudo zfs create "$ZFS_POOL"/test_dataset

      if [[ "$(uname -s)" == "Darwin" ]]; then
        MOUNTPOINT="/Volumes/$ZFS_POOL/test_dataset"
      else
        MOUNTPOINT="/$ZFS_POOL/test_dataset"
      fi
      ah_ensure_zfs_test_dataset_access \
        "$USER" "$GID" "$ZFS_POOL/test_dataset" "$MOUNTPOINT" 1
      echo "ZFS pool created and permissions delegated to $USER."
    else
      echo "ZFS pool $ZFS_POOL already exists."

      if ! zfs list "$ZFS_POOL"/test_dataset >/dev/null 2>&1; then
        echo "Creating missing ZFS dataset..."
        sudo zfs create "$ZFS_POOL"/test_dataset

        if [[ "$(uname -s)" == "Darwin" ]]; then
          MOUNTPOINT="/Volumes/$ZFS_POOL/test_dataset"
        else
          MOUNTPOINT="/$ZFS_POOL/test_dataset"
        fi
        ah_ensure_zfs_test_dataset_access \
          "$USER" "$GID" "$ZFS_POOL/test_dataset" "$MOUNTPOINT" 1
        echo "ZFS dataset created and permissions delegated to $USER."
      else
        if [[ "$(uname -s)" == "Darwin" ]]; then
          MOUNTPOINT="/Volumes/$ZFS_POOL/test_dataset"
        else
          MOUNTPOINT="/$ZFS_POOL/test_dataset"
        fi
        ah_ensure_zfs_test_dataset_access \
          "$USER" "$GID" "$ZFS_POOL/test_dataset" "$MOUNTPOINT" 0
      fi
    fi
  fi
else
  echo "ZFS not available, skipping ZFS setup."
fi

# Check if Btrfs is available (skip on macOS)
if [[ "$(uname -s)" == "Darwin" ]]; then
  echo "Btrfs not supported on macOS, skipping Btrfs setup."
elif command -v mkfs.btrfs >/dev/null 2>&1; then
  echo "Setting up Btrfs test filesystem..."

  # Ensure the configured loop device node exists (some environments ship only /dev/loop0-7).
  if [ ! -b "$BTRFS_LOOP" ]; then
    if [ -e "$BTRFS_LOOP" ]; then
      echo "❌ Error: $BTRFS_LOOP exists but is not a block device"
      exit 1
    fi

    echo "Creating missing loop device node $BTRFS_LOOP (requires sudo)..."
    LOOP_MAJOR_HEX="$(stat -c '%t' /dev/loop0 2>/dev/null || true)"
    if [ -n "$LOOP_MAJOR_HEX" ]; then
      LOOP_MAJOR="$((16#$LOOP_MAJOR_HEX))"
    else
      LOOP_MAJOR=7
    fi

    sudo mknod "$BTRFS_LOOP" b "$LOOP_MAJOR" 99
    sudo chown root:disk "$BTRFS_LOOP" 2>/dev/null || true
    sudo chmod 660 "$BTRFS_LOOP" 2>/dev/null || true
  fi

  # Create backing file if it doesn't exist
  if [ ! -f "$BTRFS_FILE" ]; then
    echo "Creating ${AH_TEST_FS_SIZE} Btrfs backing file..."
    truncate -s "$AH_TEST_FS_SIZE" "$BTRFS_FILE"
  else
    echo "Btrfs backing file already exists."
  fi

  # Check if already mounted with correct options
  if mount | grep -q "$BTRFS_LOOP"; then
    if mount | grep -q "$BTRFS_LOOP.*user_subvol_rm_allowed"; then
      echo "Btrfs filesystem already mounted with correct options."
    else
      echo "Remounting Btrfs filesystem with correct options..."
      sudo mount -o remount,user_subvol_rm_allowed "$BTRFS_LOOP" "$CACHE_DIR/btrfs_mount"
      echo "Btrfs filesystem remounted with correct options."
    fi
  else
    echo "Setting up Btrfs loop device and mounting (requires sudo)..."

    # Set up loop device
    sudo losetup "$BTRFS_LOOP" "$BTRFS_FILE" 2>/dev/null || true

    # Format if not already formatted
    if ! sudo blkid "$BTRFS_LOOP" | grep -q btrfs; then
      sudo mkfs.btrfs -f "$BTRFS_LOOP"
    fi

    # Create mount point and mount with user subvolume deletion allowed.
    # The mountpoint is created as the invoking user, NOT with `sudo mkdir -p`:
    # that spelling left both the mountpoint and (whenever cleanup had already
    # removed it) $CACHE_DIR itself owned by root, and the next worktree's
    # cleanup could then no longer unlink either one.
    ah_mkdir_user_owned "$CACHE_DIR/btrfs_mount"
    sudo mount -o user_subvol_rm_allowed "$BTRFS_LOOP" "$CACHE_DIR/btrfs_mount"

    # Create subvolume if it doesn't exist
    if [ ! -d "$CACHE_DIR/btrfs_mount/test_subvol" ]; then
      sudo btrfs subvolume create "$CACHE_DIR/btrfs_mount/test_subvol"
    fi

    # Change ownership to user for delegation
    sudo chown -R "$USER:$GID" "$CACHE_DIR/btrfs_mount/test_subvol"

    echo "Btrfs filesystem created and mounted."
  fi

  # Always ensure qgroups are enabled on the parent fs so `btrfs qgroup
  # show -e --raw <subvol>` has numbers to report. Powers the bench-nim
  # `phase_snap_usage` column (Milestone 4, 2026-06-02). Runs even when
  # the fs was already mounted from a previous bootstrap (e.g. existing
  # installs upgraded into this milestone). Idempotent — re-enabling on
  # an already-enabled fs is a no-op + warning, swallowed here.
  if [ -d "$CACHE_DIR/btrfs_mount/test_subvol" ]; then
    sudo btrfs quota enable "$CACHE_DIR/btrfs_mount" 2>/dev/null || true
    # Rescan so qgroup counts catch up with existing content. Without the
    # rescan, freshly-enabled qgroups report 0 for both excl and rfer until
    # the next snapshot. `-w` waits for the rescan to complete.
    sudo btrfs quota rescan -w "$CACHE_DIR/btrfs_mount" 2>/dev/null || true
    echo "Btrfs qgroups enabled on $CACHE_DIR/btrfs_mount."
  fi
else
  echo "Btrfs not available, skipping Btrfs setup."
fi

# Set up persistent FUSE/AgentHarborFS mount
if ah_fuse_skip "FUSE/AgentHarborFS test filesystem setup"; then
  : # FUSE unavailable on this host — skip building the host and mounting.
else
  echo "Setting up FUSE/AgentHarborFS test filesystem..."

  # Build agentharborfs-fuse-host binary (always rebuild to avoid stale binaries)
  WORKSPACE_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
  echo "Building agentharborfs-fuse-host..."
  cargo build -p agentharborfs-fuse-host --features fuse --manifest-path "$WORKSPACE_ROOT/Cargo.toml"
  FUSE_HOST=""
  for profile in debug release; do
    candidate="$TARGET_ROOT/$profile/agentharborfs-fuse-host"
    if [ -x "$candidate" ]; then
      FUSE_HOST="$candidate"
      break
    fi
  done

  if [ -z "$FUSE_HOST" ]; then
    echo "❌ Failed to build agentharborfs-fuse-host"
    echo "   Skipping FUSE setup."
  else
    echo "Found agentharborfs-fuse-host: $FUSE_HOST"

    # Kill any stale fuse host on this mount point
    if [ -f "$FUSE_PID_FILE" ]; then
      OLD_PID=$(cat "$FUSE_PID_FILE" 2>/dev/null || echo "")
      if [ -n "$OLD_PID" ] && kill -0 "$OLD_PID" 2>/dev/null; then
        echo "Stopping existing FUSE host (PID $OLD_PID)..."
        kill "$OLD_PID" 2>/dev/null || true
        sleep 1
      fi
      rm -f "$FUSE_PID_FILE"
    fi

    # Unmount if already mounted
    if mount | grep -q "$FUSE_MOUNT_POINT"; then
      echo "Unmounting existing FUSE mount..."
      umount "$FUSE_MOUNT_POINT" 2>/dev/null || umount -f "$FUSE_MOUNT_POINT" 2>/dev/null || true
      sleep 1
    fi

    # Create mount point
    mkdir -p "$FUSE_MOUNT_POINT"

    # Write config file
    UID_NUM=$(id -u)
    GID_NUM=$(id -g)
    cat >"$FUSE_CONFIG_FILE" <<FUSE_EOF
{
  "backstore": "InMemory",
  "security": {
    "default_uid": $UID_NUM,
    "default_gid": $GID_NUM
  }
}
FUSE_EOF

    # Start agentharborfs-fuse-host as a background process
    echo "Starting agentharborfs-fuse-host..."
    "$FUSE_HOST" "$FUSE_MOUNT_POINT" --auto-unmount --config "$FUSE_CONFIG_FILE" &
    FUSE_PID=$!
    echo "$FUSE_PID" >"$FUSE_PID_FILE"
    echo "FUSE host started (PID $FUSE_PID)"

    # Wait for the mount to become ready (control file appears)
    FUSE_READY=false
    for i in $(seq 1 30); do
      if [ -f "$FUSE_MOUNT_POINT/.agentharborfs/control" ]; then
        FUSE_READY=true
        break
      fi
      sleep 0.5
    done

    if $FUSE_READY; then
      echo "✅ FUSE/AgentHarborFS test filesystem mounted at $FUSE_MOUNT_POINT (PID $FUSE_PID)"
    else
      echo "❌ Error: FUSE mount did not become ready within 15 seconds"
      kill "$FUSE_PID" 2>/dev/null || true
      rm -f "$FUSE_PID_FILE"
    fi
  fi
fi # end FUSE-available guard

# Set up APFS test filesystem (macOS only)
if [[ "$(uname -s)" == "Darwin" ]]; then
  echo "Setting up APFS test filesystem..."

  # Create sparse APFS image if it doesn't exist
  if [ ! -f "$APFS_FILE" ]; then
    # A prior aborted run can leave stale attachments of a since-deleted
    # apfs_backing.sparseimage (and duplicate `AH_test_apfs` volumes) that make
    # `hdiutil create` fail with "Resource busy". Detach any such leftovers
    # first so creation starts from a clean slate.
    "$SCRIPT_DIR/detach-cache-image-attachments.sh" || true
    echo "Creating ${AH_TEST_FS_SIZE} APFS sparse image..."
    hdiutil create -size "${AH_TEST_FS_SIZE,,}" -type SPARSE -fs APFS -volname "$APFS_VOLNAME" "$APFS_FILE"
  else
    echo "APFS sparse image already exists."
  fi

  # Attach the image if this specific backing file is not already attached.
  # Match on the backing-file path (image-path) rather than the volume name:
  # a leftover duplicate `AH_test_apfs` volume from another attachment would
  # otherwise make the check falsely pass and skip attaching the real image.
  if ! hdiutil info | grep -q "$APFS_FILE"; then
    echo "Attaching APFS image..."
    hdiutil attach "$APFS_FILE"
  else
    echo "APFS image already attached."
  fi

  # Set ownership on the mounted volume
  if [ -d "/Volumes/$APFS_VOLNAME" ]; then
    sudo chown -R "$USER:$GID" "/Volumes/$APFS_VOLNAME"
    echo "APFS test filesystem created and mounted at /Volumes/$APFS_VOLNAME"
  else
    echo "Warning: APFS volume not found at expected mount point /Volumes/$APFS_VOLNAME"
  fi
else
  echo "APFS setup skipped on $(uname -s) (macOS only)."
fi

# Set up FSKit/AgentHarborFS test filesystem (macOS only)
if [[ "$(uname -s)" == "Darwin" ]]; then
  echo "Setting up FSKit/AgentHarborFS test filesystem..."

  # Check if AgentHarborFS FSKit extension is activated
  if ! pluginkit -m -p com.apple.fskit.fsmodule 2>/dev/null | grep -q "com.agentharbor.AgentHarbor.AgentHarborFS"; then
    echo "⚠️  Warning: AgentHarborFS FSKit extension is not activated"
    echo "   Please activate it in System Settings → General → Login Items & Extensions"
    echo "   Skipping FSKit setup."
  else
    echo "✅ AgentHarborFS FSKit extension is activated"

    # The FSKit setup uses the agent-harbor CLI for every operation that
    # production code understands (image creation w/ marker, attach + mount,
    # BumpAllocator backstore configuration). The shell only orchestrates;
    # all FSKit-format details live behind `ah system <subcommand>`.
    AH_BIN="$TARGET_ROOT/debug/ah"

    # --- FSKit InMemory mount ---------------------------------------------
    # Allocate a UNIQUE per-mount path so a leaked phantom livefsd registration
    # at a prior path can never collide with this fresh mount (M6, §3.2), then
    # record it in the current-mount pointer so tests/tooling can discover it.
    FSKIT_MOUNT_POINT="$(allocate_fskit_mount_point "$FSKIT_MOUNT_BASE")"
    mkdir -p "$FSKIT_MOUNT_POINT"
    "$AH_BIN" system create-fskit-image \
      --backstore in-memory \
      --capacity-mb 20480 \
      "$FSKIT_FILE"
    "$AH_BIN" system mount-fskit-image \
      --image "$FSKIT_FILE" \
      --mount-point "$FSKIT_MOUNT_POINT" \
      --device-file "$FSKIT_DEVICE_FILE"
    write_fskit_mount_pointer "$FSKIT_MOUNT_POINTER" "$FSKIT_MOUNT_POINT"
    # AgentHarborFS uses synthetic inodes; chown -R confuses it. Set ownership on
    # the mount point only.
    sudo chown "$USER:$GID" "$FSKIT_MOUNT_POINT" 2>/dev/null || true
    echo "✅ FSKit InMemory test filesystem ready at $FSKIT_MOUNT_POINT"

    # --- FSKit BumpAllocator mount (kernel-assisted I/O) ------------------
    echo ""
    echo "Setting up FSKit/AgentHarborFS BumpAllocator test filesystem..."
    # Unique per-mount path + pointer, as for the InMemory mount above (M6).
    FSKIT_BUMP_MOUNT_POINT="$(allocate_fskit_mount_point "$FSKIT_BUMP_MOUNT_BASE")"
    mkdir -p "$FSKIT_BUMP_MOUNT_POINT"
    "$AH_BIN" system create-fskit-image \
      --backstore default \
      --capacity-mb 20480 \
      "$FSKIT_BUMP_FILE"
    "$AH_BIN" system mount-fskit-image \
      --image "$FSKIT_BUMP_FILE" \
      --mount-point "$FSKIT_BUMP_MOUNT_POINT" \
      --device-file "$FSKIT_BUMP_DEVICE_FILE"
    write_fskit_mount_pointer "$FSKIT_BUMP_MOUNT_POINTER" "$FSKIT_BUMP_MOUNT_POINT"
    sudo chown "$USER:$GID" "$FSKIT_BUMP_MOUNT_POINT" 2>/dev/null || true
    # Configure the BumpAllocator backstore via the user.afs.backstore xattr.
    # Uses "capacity" mode (a temp-file-backed bump allocator created
    # internally by the extension), since the sandbox can't open device
    # paths directly. 20480 MB == the BumpAllocator backing image capacity.
    "$AH_BIN" system configure-fskit-backstore \
      --capacity-mb 20480 \
      "$FSKIT_BUMP_MOUNT_POINT"
    echo "✅ FSKit BumpAllocator test filesystem ready at $FSKIT_BUMP_MOUNT_POINT"
  fi
else
  echo "FSKit setup skipped on $(uname -s) (macOS only)."
fi

# Set up WinFsp/AgentHarborFS test filesystem (Windows/MSYS only)
#
# On Windows, the WinFsp host runs as a child of the current shell. When the
# shell exits the host dies and the drive letter disappears. With one dev shell
# per worktree, reusing the same drive letter (default T:) is safe.
#
# The backing store is a directory inside the current git worktree so data
# persists across test runs but stays isolated per worktree.
if [[ "$(uname -s)" == MSYS_NT* ]] || [[ "$(uname -s)" == MINGW* ]]; then
  echo "Setting up WinFsp/AgentHarborFS test filesystem..."

  # Check if WinFsp is installed
  if [ ! -d "/c/Program Files (x86)/WinFsp" ] && [ ! -d "/c/Program Files/WinFsp" ]; then
    echo "WinFsp not installed. Run the DIY toolchain sync to install it:"
    echo "  Install WinFsp from https://github.com/winfsp/winfsp/releases"
    echo "Or download manually from https://winfsp.dev"
    echo "Skipping WinFsp setup."
  else
    WINFSP_HOST="$TARGET_ROOT/debug/agentharborfs-winfsp-host.exe"

    # Stop any running AgentHarborFS host first — the running process locks the
    # exe so cargo cannot overwrite it during a rebuild.
    if [ -d "${WIN_TEST_DRIVE}/" ] && [ -f "${WIN_TEST_DRIVE}/.agentharborfs/control" ]; then
      echo "Stopping previous AgentHarborFS WinFsp host at ${WIN_TEST_DRIVE}..."
      if [ -f "$WIN_WINFSP_PID_FILE" ]; then
        OLD_PID=$(cat "$WIN_WINFSP_PID_FILE")
        taskkill //f //t //pid "$OLD_PID" >/dev/null 2>&1 || true
        rm -f "$WIN_WINFSP_PID_FILE"
      fi
      # Wait for the drive to disappear
      for i in $(seq 1 10); do
        if [ ! -f "${WIN_TEST_DRIVE}/.agentharborfs/control" ]; then
          break
        fi
        sleep 1
      done
    fi

    # Always rebuild to pick up latest code changes
    echo "Building agentharborfs-winfsp-host..."
    cargo build -p agentharborfs-winfsp-host

    if [ -f "$WINFSP_HOST" ]; then
      # Worktree-local backing directory for AgentHarborFS hostfs backstore
      BACKING_DIR="$REPO_ROOT/tmp/agentharborfs-hostfs"
      mkdir -p "$BACKING_DIR"

      # Copy the freshly-built binary so the running host never locks the
      # cargo output and future rebuilds always succeed.
      WINFSP_HOST_COPY="$BACKING_DIR/agentharborfs-winfsp-host.exe"
      cp -f "$WINFSP_HOST" "$WINFSP_HOST_COPY"

      # Write config JSON with spill_directory pointing to the worktree backing dir
      mkdir -p "$CACHE_DIR"
      WIN_CONFIG_FILE="$CACHE_DIR/winfsp-config.json"
      BACKING_DIR_WIN="$(cygpath -w "$BACKING_DIR" | sed 's/\\/\\\\/g')"
      cat >"$WIN_CONFIG_FILE" <<JSONEOF
{
  "case_sensitivity": "InsensitivePreserving",
  "memory": {
    "max_bytes_in_memory": 536870912,
    "spill_directory": "$BACKING_DIR_WIN"
  },
  "limits": { "max_open_handles": 65536, "max_branches": 256, "max_snapshots": 4096 },
  "cache": { "attr_ttl_ms": 1000, "entry_ttl_ms": 1000, "negative_ttl_ms": 1000, "enable_readdir_plus": true, "auto_cache": true, "writeback_cache": false },
  "enable_xattrs": true,
  "enable_ads": true,
  "track_events": true
}
JSONEOF

      # Bail out if the drive letter is occupied by something other than AgentHarborFS
      if [ -d "${WIN_TEST_DRIVE}/" ] && [ ! -f "${WIN_TEST_DRIVE}/.agentharborfs/control" ]; then
        echo "Warning: ${WIN_TEST_DRIVE} is already in use by something else."
        echo "Set AH_WIN_TEST_DRIVE to use a different drive letter."
      else
        # Launch from the copied binary via PowerShell's Start-Process.
        # MSYS bash cannot background native Windows binaries — the MSYS
        # runtime fails to resolve api-ms-win-* API-set DLLs during
        # fork+exec.  PowerShell creates the process through Windows APIs
        # which handle API sets correctly.
        echo "Launching AgentHarborFS WinFsp host at ${WIN_TEST_DRIVE}..."
        echo "  Backing dir: $BACKING_DIR"
        echo "  Config: $WIN_CONFIG_FILE"
        WINFSP_HOST_COPY_WIN="$(cygpath -w "$WINFSP_HOST_COPY")"
        WIN_CONFIG_FILE_WIN="$(cygpath -w "$WIN_CONFIG_FILE")"
        WINFSP_PID=$(powershell.exe -NoProfile -Command "\$p = Start-Process -FilePath '$WINFSP_HOST_COPY_WIN' -ArgumentList '${WIN_TEST_DRIVE}','--config','$WIN_CONFIG_FILE_WIN' -PassThru -WindowStyle Hidden; Write-Output \$p.Id")
        echo "$WINFSP_PID" >"$WIN_WINFSP_PID_FILE"

        # Wait for mount to appear
        for i in $(seq 1 30); do
          if [ -f "${WIN_TEST_DRIVE}/.agentharborfs/control" ]; then
            echo "AgentHarborFS WinFsp host mounted at ${WIN_TEST_DRIVE} (PID $WINFSP_PID)"
            break
          fi
          sleep 1
        done

        if [ ! -f "${WIN_TEST_DRIVE}/.agentharborfs/control" ]; then
          echo "Error: WinFsp host failed to mount within 30s"
          taskkill //f //t //pid "$WINFSP_PID" >/dev/null 2>&1 || true
          rm -f "$WIN_WINFSP_PID_FILE"
        fi
      fi

      echo ""
      echo "To use overlay mode in tests, set:"
      echo "  export AGENTHARBORFS_FUSE_MOUNT_POINT=${WIN_TEST_DRIVE}\\"
    else
      echo "Warning: Failed to build agentharborfs-winfsp-host"
    fi
  fi
else
  echo "WinFsp setup skipped on $(uname -s) (Windows only)."
fi

echo ""
echo "Test filesystems setup complete!"
echo "You can now run tests that use ZFS, Btrfs, FUSE, APFS, FSKit/AgentHarborFS, and WinFsp/AgentHarborFS providers."
echo ""
echo "To clean up later, run:"
echo "  just cleanup-test-filesystems"
