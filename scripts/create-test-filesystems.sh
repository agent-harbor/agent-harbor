#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
source "$SCRIPT_DIR/test-filesystems-config.sh"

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

# Create cache directory
mkdir -p "$CACHE_DIR"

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

    # Create parent dataset if needed.
    if ! zfs list "$ZFS_PARENT" >/dev/null 2>&1; then
      echo "Creating dataset $ZFS_PARENT..."
      sudo zfs create -o mountpoint="$ZFS_NATIVE_MOUNT" "$ZFS_PARENT"
    fi

    # Create test_dataset if needed.
    if ! zfs list "$ZFS_DATASET" >/dev/null 2>&1; then
      echo "Creating dataset $ZFS_DATASET..."
      sudo zfs create -o mountpoint="$ZFS_NATIVE_MOUNT/test_dataset" "$ZFS_DATASET"
      # Set a quota to prevent unbounded growth.
      sudo zfs set quota="$AH_TEST_FS_SIZE" "$ZFS_PARENT"
      sudo zfs allow "$USER" snapshot,create,destroy,mount,mountpoint "$ZFS_DATASET"
      sudo chown -R "$USER:$GID" "$ZFS_NATIVE_MOUNT/test_dataset"
      echo "Native ZFS dataset created at $ZFS_NATIVE_MOUNT/test_dataset (quota: $AH_TEST_FS_SIZE)."
    else
      echo "Native ZFS dataset $ZFS_DATASET already exists."
      # Fix mountpoint if it's 'none' (e.g., from a previous failed setup).
      MOUNTPOINT=$(zfs get -H -o value mountpoint "$ZFS_DATASET")
      if [ "$MOUNTPOINT" = "none" ] || [ "$MOUNTPOINT" = "-" ]; then
        echo "Fixing missing mountpoint..."
        sudo zfs set mountpoint="$ZFS_NATIVE_MOUNT/test_dataset" "$ZFS_DATASET"
        sudo zfs set mountpoint="$ZFS_NATIVE_MOUNT" "$ZFS_PARENT"
        MOUNTPOINT="$ZFS_NATIVE_MOUNT/test_dataset"
      fi
      # Ensure permissions.
      if ! zfs allow "$ZFS_DATASET" 2>/dev/null | grep -q "user $USER"; then
        sudo zfs allow "$USER" snapshot,create,destroy,mount,mountpoint "$ZFS_DATASET"
        sudo chown -R "$USER:$GID" "$MOUNTPOINT"
      fi
    fi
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
      sudo zfs allow "$USER" snapshot,create,destroy,mount,mountpoint "$ZFS_POOL"/test_dataset

      if [[ "$(uname -s)" == "Darwin" ]]; then
        MOUNTPOINT="/Volumes/$ZFS_POOL/test_dataset"
        sudo chown -R "$USER:$GID" "$MOUNTPOINT"
      else
        sudo chown -R "$USER:$GID" "/$ZFS_POOL/test_dataset"
      fi
      echo "ZFS pool created and permissions delegated to $USER."
    else
      echo "ZFS pool $ZFS_POOL already exists."

      if ! zfs list "$ZFS_POOL"/test_dataset >/dev/null 2>&1; then
        echo "Creating missing ZFS dataset..."
        sudo zfs create "$ZFS_POOL"/test_dataset
        sudo zfs allow "$USER" snapshot,create,destroy,mount,mountpoint "$ZFS_POOL"/test_dataset

        if [[ "$(uname -s)" == "Darwin" ]]; then
          MOUNTPOINT="/Volumes/$ZFS_POOL/test_dataset"
          sudo chown -R "$USER:$GID" "$MOUNTPOINT"
        else
          sudo chown -R "$USER:$GID" "/$ZFS_POOL/test_dataset"
        fi
        echo "ZFS dataset created and permissions delegated to $USER."
      elif ! zfs allow "$ZFS_POOL"/test_dataset 2>/dev/null | grep -q "user $USER mount"; then
        echo "Updating ZFS permissions..."
        sudo zfs allow "$USER" snapshot,create,destroy,mount,mountpoint "$ZFS_POOL"/test_dataset
        if [[ "$(uname -s)" == "Darwin" ]]; then
          MOUNTPOINT="/Volumes/$ZFS_POOL/test_dataset"
          sudo chown -R "$USER:$GID" "$MOUNTPOINT"
        else
          sudo chown -R "$USER:$GID" "/$ZFS_POOL/test_dataset"
        fi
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

    # Create mount point and mount with user subvolume deletion allowed
    sudo mkdir -p "$CACHE_DIR/btrfs_mount"
    sudo mount -o user_subvol_rm_allowed "$BTRFS_LOOP" "$CACHE_DIR/btrfs_mount"

    # Create subvolume if it doesn't exist
    if [ ! -d "$CACHE_DIR/btrfs_mount/test_subvol" ]; then
      sudo btrfs subvolume create "$CACHE_DIR/btrfs_mount/test_subvol"
    fi

    # Change ownership to user for delegation
    sudo chown -R "$USER:$GID" "$CACHE_DIR/btrfs_mount/test_subvol"

    echo "Btrfs filesystem created and mounted."
  fi
else
  echo "Btrfs not available, skipping Btrfs setup."
fi

# Set up persistent FUSE/AgentFS mount
echo "Setting up FUSE/AgentFS test filesystem..."

# Build agentfs-fuse-host binary (always rebuild to avoid stale binaries)
WORKSPACE_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
echo "Building agentfs-fuse-host..."
cargo build -p agentfs-fuse-host --features fuse --manifest-path "$WORKSPACE_ROOT/Cargo.toml"
FUSE_HOST=""
for profile in debug release; do
  candidate="$WORKSPACE_ROOT/target/$profile/agentfs-fuse-host"
  if [ -x "$candidate" ]; then
    FUSE_HOST="$candidate"
    break
  fi
done

if [ -z "$FUSE_HOST" ]; then
  echo "❌ Failed to build agentfs-fuse-host"
  echo "   Skipping FUSE setup."
else
  echo "Found agentfs-fuse-host: $FUSE_HOST"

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

  # Start agentfs-fuse-host as a background process
  echo "Starting agentfs-fuse-host..."
  "$FUSE_HOST" "$FUSE_MOUNT_POINT" --auto-unmount --config "$FUSE_CONFIG_FILE" &
  FUSE_PID=$!
  echo "$FUSE_PID" >"$FUSE_PID_FILE"
  echo "FUSE host started (PID $FUSE_PID)"

  # Wait for the mount to become ready (control file appears)
  FUSE_READY=false
  for i in $(seq 1 30); do
    if [ -f "$FUSE_MOUNT_POINT/.agentfs/control" ]; then
      FUSE_READY=true
      break
    fi
    sleep 0.5
  done

  if $FUSE_READY; then
    echo "✅ FUSE/AgentFS test filesystem mounted at $FUSE_MOUNT_POINT (PID $FUSE_PID)"
  else
    echo "❌ Error: FUSE mount did not become ready within 15 seconds"
    kill "$FUSE_PID" 2>/dev/null || true
    rm -f "$FUSE_PID_FILE"
  fi
fi

# Set up APFS test filesystem (macOS only)
if [[ "$(uname -s)" == "Darwin" ]]; then
  echo "Setting up APFS test filesystem..."

  # Create sparse APFS image if it doesn't exist
  if [ ! -f "$APFS_FILE" ]; then
    echo "Creating ${AH_TEST_FS_SIZE} APFS sparse image..."
    hdiutil create -size "${AH_TEST_FS_SIZE,,}" -type SPARSE -fs APFS -volname "$APFS_VOLNAME" "$APFS_FILE"
  else
    echo "APFS sparse image already exists."
  fi

  # Attach the image if not already attached
  if ! hdiutil info | grep -q "$APFS_VOLNAME"; then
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

# Set up FSKit/AgentFS test filesystem (macOS only)
if [[ "$(uname -s)" == "Darwin" ]]; then
  echo "Setting up FSKit/AgentFS test filesystem..."

  # Check if AgentFS FSKit extension is activated
  if ! pluginkit -m -p com.apple.fskit.fsmodule 2>/dev/null | grep -q "com.agentharbor.AgentHarbor.AgentHarborFS"; then
    echo "⚠️  Warning: AgentFS FSKit extension is not activated"
    echo "   Please activate it in System Settings → General → Login Items & Extensions"
    echo "   Skipping FSKit setup."
  else
    echo "✅ AgentFS FSKit extension is activated"

    # Create backing disk image if it doesn't exist
    if [ ! -f "$FSKIT_FILE" ]; then
      echo "Creating 100MB FSKit backing image..."
      mkfile -n 100m "$FSKIT_FILE"
    else
      echo "FSKit backing image already exists."
    fi

    # Check if already mounted
    if mount | grep -q "$FSKIT_MOUNT_POINT"; then
      echo "FSKit filesystem already mounted at $FSKIT_MOUNT_POINT"
    else
      echo "Attaching disk image and mounting FSKit filesystem..."

      # Attach the disk image as raw disk
      DISK_DEVICE=$(hdiutil attach -imagekey diskimage-class=CRawDiskImage -nomount "$FSKIT_FILE" 2>/dev/null | awk '/\/dev\/disk[0-9]+/ {print $1}')

      if [ -z "$DISK_DEVICE" ]; then
        echo "❌ Error: Failed to attach disk image"
      else
        echo "✅ Disk attached as: $DISK_DEVICE"

        # Save the disk device path for cleanup
        echo "$DISK_DEVICE" >"$FSKIT_DEVICE_FILE"

        # Create mount point
        mkdir -p "$FSKIT_MOUNT_POINT"

        # Mount with FSKit (use timeout since mount -F hangs on failure)
        FSKIT_MOUNTED=false
        if timeout 15 mount -F -t "$FSKIT_FS_TYPE" "$DISK_DEVICE" "$FSKIT_MOUNT_POINT" 2>/dev/null; then
          FSKIT_MOUNTED=true
        else
          # After a fresh deploy, fskit_agent may have a stale extension cache.
          # Sending SIGHUP forces it to re-discover the extension.
          echo "⚠️  First mount attempt failed, refreshing fskit_agent..."
          FSKIT_AGENT_PID=$(pgrep fskit_agent 2>/dev/null || true)
          if [ -n "$FSKIT_AGENT_PID" ]; then
            kill -HUP "$FSKIT_AGENT_PID"
            sleep 2
            if timeout 15 mount -F -t "$FSKIT_FS_TYPE" "$DISK_DEVICE" "$FSKIT_MOUNT_POINT" 2>/dev/null; then
              FSKIT_MOUNTED=true
            fi
          fi
        fi

        if $FSKIT_MOUNTED; then
          echo "✅ FSKit filesystem mounted at $FSKIT_MOUNT_POINT"

          # Set ownership on mount point only (not recursive — AgentFS is a
          # virtual filesystem with synthetic inodes that confuse chown -R).
          sudo chown "$USER:$GID" "$FSKIT_MOUNT_POINT"
          echo "✅ FSKit test filesystem created and mounted"
        else
          echo "❌ Error: Failed to mount FSKit filesystem"
          echo "   Check system logs: log show --predicate 'subsystem == \"com.agentharbor.AgentHarborFS\"' --last 1m"
          # Clean up disk device
          hdiutil detach "$DISK_DEVICE" 2>/dev/null || true
          rm -f "$FSKIT_DEVICE_FILE"
        fi
      fi
    fi

    # --- FSKit BumpAllocator mount (kernel-assisted I/O) ---
    echo ""
    echo "Setting up FSKit/AgentFS BumpAllocator test filesystem..."

    # Create bump allocator backing image if it doesn't exist
    if [ ! -f "$FSKIT_BUMP_FILE" ]; then
      echo "Creating 20GB FSKit BumpAllocator backing image (sparse)..."
      mkfile -n 20g "$FSKIT_BUMP_FILE"
    else
      echo "FSKit BumpAllocator backing image already exists."
    fi

    # Check if already mounted
    if mount | grep -q "$FSKIT_BUMP_MOUNT_POINT"; then
      echo "FSKit BumpAllocator filesystem already mounted at $FSKIT_BUMP_MOUNT_POINT"
    else
      echo "Attaching BumpAllocator disk image and mounting FSKit filesystem..."

      # Attach the disk image as raw disk
      BUMP_DISK_DEVICE=$(hdiutil attach -imagekey diskimage-class=CRawDiskImage -nomount "$FSKIT_BUMP_FILE" 2>/dev/null | awk '/\/dev\/disk[0-9]+/ {print $1}')

      if [ -z "$BUMP_DISK_DEVICE" ]; then
        echo "❌ Error: Failed to attach BumpAllocator disk image"
      else
        echo "✅ BumpAllocator disk attached as: $BUMP_DISK_DEVICE"

        # Save the disk device path for cleanup
        echo "$BUMP_DISK_DEVICE" >"$FSKIT_BUMP_DEVICE_FILE"

        # Create mount point
        mkdir -p "$FSKIT_BUMP_MOUNT_POINT"

        # Mount with FSKit
        FSKIT_BUMP_MOUNTED=false
        if timeout 15 mount -F -t "$FSKIT_FS_TYPE" "$BUMP_DISK_DEVICE" "$FSKIT_BUMP_MOUNT_POINT" 2>/dev/null; then
          FSKIT_BUMP_MOUNTED=true
        else
          echo "⚠️  First mount attempt failed, retrying..."
          sleep 2
          if timeout 15 mount -F -t "$FSKIT_FS_TYPE" "$BUMP_DISK_DEVICE" "$FSKIT_BUMP_MOUNT_POINT" 2>/dev/null; then
            FSKIT_BUMP_MOUNTED=true
          fi
        fi

        if $FSKIT_BUMP_MOUNTED; then
          echo "✅ FSKit BumpAllocator filesystem mounted at $FSKIT_BUMP_MOUNT_POINT"

          # Set ownership on mount point
          sudo chown "$USER:$GID" "$FSKIT_BUMP_MOUNT_POINT"

          # Configure BumpAllocator backstore via xattr.
          # Uses "capacity" mode: Rust creates a temp-file-backed bump allocator
          # internally (sandbox-safe — the extension can't open raw devices by path).
          # 20GB = 21474836480 bytes (sparse file, actual disk usage is much less)
          BUMP_CAPACITY=21474836480

          # Wait a moment for the filesystem to be fully ready
          echo "Waiting for filesystem to stabilize before configuring backstore..."
          sleep 2

          XATTR_JSON="{\"capacity\":$BUMP_CAPACITY,\"block_size\":4096}"
          echo "Setting backstore xattr: $XATTR_JSON on $FSKIT_BUMP_MOUNT_POINT"
          XATTR_OUTPUT=$(xattr -w user.afs.backstore "$XATTR_JSON" "$FSKIT_BUMP_MOUNT_POINT" 2>&1)
          XATTR_RC=$?
          echo "xattr exit code: $XATTR_RC"
          if [ -n "$XATTR_OUTPUT" ]; then
            echo "xattr output: $XATTR_OUTPUT"
          fi

          if [ $XATTR_RC -eq 0 ]; then
            echo "✅ BumpAllocator backstore configured (${BUMP_CAPACITY} bytes)"
          else
            echo "⚠️  Warning: Failed to configure BumpAllocator backstore via xattr (rc=$XATTR_RC)"
            echo "   The mount is active but using InMemory backstore as fallback"
            echo ""
            echo "   Checking recent FSKit extension logs:"
            log show --predicate 'subsystem == "com.agentharbor.AgentHarborFS"' --last 30s --style compact 2>/dev/null | tail -20 || true
          fi

          echo "✅ FSKit BumpAllocator test filesystem created and mounted"
        else
          echo "❌ Error: Failed to mount FSKit BumpAllocator filesystem"
          echo "   Check system logs: log show --predicate 'subsystem == \"com.agentharbor.AgentHarborFS\"' --last 1m"
          # Clean up disk device
          hdiutil detach "$BUMP_DISK_DEVICE" 2>/dev/null || true
          rm -f "$FSKIT_BUMP_DEVICE_FILE"
        fi
      fi
    fi
  fi
else
  echo "FSKit setup skipped on $(uname -s) (macOS only)."
fi

# Set up WinFsp/AgentFS test filesystem (Windows/MSYS only)
#
# On Windows, the WinFsp host runs as a child of the current shell. When the
# shell exits the host dies and the drive letter disappears. With one dev shell
# per worktree, reusing the same drive letter (default T:) is safe.
#
# The backing store is a directory inside the current git worktree so data
# persists across test runs but stays isolated per worktree.
if [[ "$(uname -s)" == MSYS_NT* ]] || [[ "$(uname -s)" == MINGW* ]]; then
  echo "Setting up WinFsp/AgentFS test filesystem..."

  # Check if WinFsp is installed
  if [ ! -d "/c/Program Files (x86)/WinFsp" ] && [ ! -d "/c/Program Files/WinFsp" ]; then
    echo "WinFsp not installed. Run the DIY toolchain sync to install it:"
    echo "  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\\windows-devenv\\windows-diy-sync.ps1"
    echo "Or download manually from https://winfsp.dev"
    echo "Skipping WinFsp setup."
  else
    WINFSP_HOST="$REPO_ROOT/target/debug/agentfs-winfsp-host.exe"

    # Stop any running AgentFS host first — the running process locks the
    # exe so cargo cannot overwrite it during a rebuild.
    if [ -d "${WIN_TEST_DRIVE}/" ] && [ -f "${WIN_TEST_DRIVE}/.agentfs/control" ]; then
      echo "Stopping previous AgentFS WinFsp host at ${WIN_TEST_DRIVE}..."
      if [ -f "$WIN_WINFSP_PID_FILE" ]; then
        OLD_PID=$(cat "$WIN_WINFSP_PID_FILE")
        taskkill //f //t //pid "$OLD_PID" >/dev/null 2>&1 || true
        rm -f "$WIN_WINFSP_PID_FILE"
      fi
      # Wait for the drive to disappear
      for i in $(seq 1 10); do
        if [ ! -f "${WIN_TEST_DRIVE}/.agentfs/control" ]; then
          break
        fi
        sleep 1
      done
    fi

    # Always rebuild to pick up latest code changes
    echo "Building agentfs-winfsp-host..."
    cargo build -p agentfs-winfsp-host

    if [ -f "$WINFSP_HOST" ]; then
      # Worktree-local backing directory for AgentFS hostfs backstore
      BACKING_DIR="$REPO_ROOT/tmp/agentfs-hostfs"
      mkdir -p "$BACKING_DIR"

      # Copy the freshly-built binary so the running host never locks the
      # cargo output and future rebuilds always succeed.
      WINFSP_HOST_COPY="$BACKING_DIR/agentfs-winfsp-host.exe"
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

      # Bail out if the drive letter is occupied by something other than AgentFS
      if [ -d "${WIN_TEST_DRIVE}/" ] && [ ! -f "${WIN_TEST_DRIVE}/.agentfs/control" ]; then
        echo "Warning: ${WIN_TEST_DRIVE} is already in use by something else."
        echo "Set AH_WIN_TEST_DRIVE to use a different drive letter."
      else
        # Launch from the copied binary via PowerShell's Start-Process.
        # MSYS bash cannot background native Windows binaries — the MSYS
        # runtime fails to resolve api-ms-win-* API-set DLLs during
        # fork+exec.  PowerShell creates the process through Windows APIs
        # which handle API sets correctly.
        echo "Launching AgentFS WinFsp host at ${WIN_TEST_DRIVE}..."
        echo "  Backing dir: $BACKING_DIR"
        echo "  Config: $WIN_CONFIG_FILE"
        WINFSP_HOST_COPY_WIN="$(cygpath -w "$WINFSP_HOST_COPY")"
        WIN_CONFIG_FILE_WIN="$(cygpath -w "$WIN_CONFIG_FILE")"
        WINFSP_PID=$(powershell.exe -NoProfile -Command "\$p = Start-Process -FilePath '$WINFSP_HOST_COPY_WIN' -ArgumentList '${WIN_TEST_DRIVE}','--config','$WIN_CONFIG_FILE_WIN' -PassThru -WindowStyle Hidden; Write-Output \$p.Id")
        echo "$WINFSP_PID" >"$WIN_WINFSP_PID_FILE"

        # Wait for mount to appear
        for i in $(seq 1 30); do
          if [ -f "${WIN_TEST_DRIVE}/.agentfs/control" ]; then
            echo "AgentFS WinFsp host mounted at ${WIN_TEST_DRIVE} (PID $WINFSP_PID)"
            break
          fi
          sleep 1
        done

        if [ ! -f "${WIN_TEST_DRIVE}/.agentfs/control" ]; then
          echo "Error: WinFsp host failed to mount within 30s"
          taskkill //f //t //pid "$WINFSP_PID" >/dev/null 2>&1 || true
          rm -f "$WIN_WINFSP_PID_FILE"
        fi
      fi

      echo ""
      echo "To use overlay mode in tests, set:"
      echo "  export AGENTFS_FUSE_MOUNT_POINT=${WIN_TEST_DRIVE}\\"
    else
      echo "Warning: Failed to build agentfs-winfsp-host"
    fi
  fi
else
  echo "WinFsp setup skipped on $(uname -s) (Windows only)."
fi

echo ""
echo "Test filesystems setup complete!"
echo "You can now run tests that use ZFS, Btrfs, FUSE, APFS, FSKit/AgentFS, and WinFsp/AgentFS providers."
echo ""
echo "To clean up later, run:"
echo "  just cleanup-test-filesystems"
