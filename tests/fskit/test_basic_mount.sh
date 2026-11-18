#!/bin/bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Basic integration test for AgentHarborFS FSKit extension
# This test verifies that the extension can mount, create files, and unmount successfully

set -e # Exit on any error

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

# Create a unique test log file
TEST_LOG="/tmp/agentharborfs_fskit_test_$(date +%s).log"
echo "Test log: $TEST_LOG" | tee "$TEST_LOG"

# Cleanup function
cleanup() {
  local exit_code=$?
  echo "=== Cleanup ===" | tee -a "$TEST_LOG"

  # Unmount if still mounted
  if mount | grep -q "$MOUNT_POINT"; then
    echo "Unmounting $MOUNT_POINT..." | tee -a "$TEST_LOG"
    umount "$MOUNT_POINT" 2>&1 | tee -a "$TEST_LOG" || true
  fi

  # Detach disk image
  if [ -n "$DISK_DEVICE" ] && diskutil info "$DISK_DEVICE" >/dev/null 2>&1; then
    echo "Detaching disk image $DISK_DEVICE..." | tee -a "$TEST_LOG"
    hdiutil detach "$DISK_DEVICE" 2>&1 | tee -a "$TEST_LOG" || true
  fi

  # Remove temporary files
  if [ -f "$DUMMY_IMAGE" ]; then
    echo "Removing dummy image $DUMMY_IMAGE..." | tee -a "$TEST_LOG"
    rm -f "$DUMMY_IMAGE"
  fi

  if [ -d "$MOUNT_POINT" ]; then
    echo "Removing mount point $MOUNT_POINT..." | tee -a "$TEST_LOG"
    rmdir "$MOUNT_POINT" 2>&1 | tee -a "$TEST_LOG" || true
  fi

  echo "" | tee -a "$TEST_LOG"
  if [ $exit_code -eq 0 ]; then
    echo "✅ Test completed successfully!" | tee -a "$TEST_LOG"
    echo "Full log available at: $TEST_LOG"
  else
    echo "❌ Test failed with exit code $exit_code" | tee -a "$TEST_LOG"
    echo "Full log available at: $TEST_LOG" >&2
    echo "Log size: $(wc -l <"$TEST_LOG") lines"
  fi

  exit $exit_code
}

trap cleanup EXIT

echo "=== AgentHarborFS FSKit Extension Basic Integration Test ===" | tee -a "$TEST_LOG"
echo "Date: $(date)" | tee -a "$TEST_LOG"
echo "" | tee -a "$TEST_LOG"

# Configuration
DUMMY_IMAGE="/tmp/agentharborfs_test_$(date +%s).dmg"
MOUNT_POINT="/tmp/AgentHarborFS_Test_$(date +%s)"
IMAGE_SIZE="50m"        # 50MB test image
FS_TYPE="AgentHarborFS" # Must match the FSShortName in Info.plist

echo "Configuration:" | tee -a "$TEST_LOG"
echo "  Dummy image: $DUMMY_IMAGE" | tee -a "$TEST_LOG"
echo "  Mount point: $MOUNT_POINT" | tee -a "$TEST_LOG"
echo "  Image size: $IMAGE_SIZE" | tee -a "$TEST_LOG"
echo "  FS type: $FS_TYPE" | tee -a "$TEST_LOG"
echo "" | tee -a "$TEST_LOG"

# Step 1: Verify extension is activated
echo "=== Step 1: Verify Extension Activation ===" | tee -a "$TEST_LOG"
if ! pluginkit -m -p com.apple.fskit.fsmodule 2>&1 | tee -a "$TEST_LOG" | grep -q "com.agentharbor.AgentHarbor.AgentHarborFS"; then
  echo "❌ ERROR: AgentHarborFS FSKit extension is not activated" | tee -a "$TEST_LOG"
  echo "Please activate it in System Settings → General → Login Items & Extensions → File System Extensions" | tee -a "$TEST_LOG"
  exit 1
fi
echo "✅ Extension is activated" | tee -a "$TEST_LOG"
echo "" | tee -a "$TEST_LOG"

# Step 2: Create dummy disk image
echo "=== Step 2: Create Dummy Disk Image ===" | tee -a "$TEST_LOG"
echo "Creating $IMAGE_SIZE dummy image..." | tee -a "$TEST_LOG"
mkfile -n "$IMAGE_SIZE" "$DUMMY_IMAGE" 2>&1 | tee -a "$TEST_LOG"
echo "✅ Dummy image created" | tee -a "$TEST_LOG"
echo "" | tee -a "$TEST_LOG"

# Step 3: Attach disk image as raw disk
echo "=== Step 3: Attach Disk Image ===" | tee -a "$TEST_LOG"
echo "Attaching disk image as raw device..." | tee -a "$TEST_LOG"
DISK_DEVICE=$(hdiutil attach -imagekey diskimage-class=CRawDiskImage -nomount "$DUMMY_IMAGE" 2>&1 | tee -a "$TEST_LOG" | awk '/\/dev\/disk[0-9]+/ {print $1}')

if [ -z "$DISK_DEVICE" ]; then
  echo "❌ ERROR: Failed to attach disk image" | tee -a "$TEST_LOG"
  exit 1
fi

echo "✅ Disk attached as: $DISK_DEVICE" | tee -a "$TEST_LOG"
echo "" | tee -a "$TEST_LOG"

# Step 4: Create mount point
echo "=== Step 4: Create Mount Point ===" | tee -a "$TEST_LOG"
mkdir -p "$MOUNT_POINT" 2>&1 | tee -a "$TEST_LOG"
echo "✅ Mount point created: $MOUNT_POINT" | tee -a "$TEST_LOG"
echo "" | tee -a "$TEST_LOG"

# Step 5: Mount with FSKit
echo "=== Step 5: Mount Filesystem ===" | tee -a "$TEST_LOG"
echo "Mounting $DISK_DEVICE at $MOUNT_POINT with FSKit..." | tee -a "$TEST_LOG"
echo "Command: mount -F -t $FS_TYPE $DISK_DEVICE $MOUNT_POINT" | tee -a "$TEST_LOG"

# Note: This may require sudo depending on system configuration
if mount -F -t "$FS_TYPE" "$DISK_DEVICE" "$MOUNT_POINT" 2>&1 | tee -a "$TEST_LOG"; then
  echo "✅ Filesystem mounted successfully" | tee -a "$TEST_LOG"
else
  echo "❌ ERROR: Failed to mount filesystem" | tee -a "$TEST_LOG"
  echo "Checking mount status..." | tee -a "$TEST_LOG"
  mount | grep "$MOUNT_POINT" | tee -a "$TEST_LOG" || echo "Not mounted" | tee -a "$TEST_LOG"

  echo "" | tee -a "$TEST_LOG"
  echo "Checking system logs for errors:" | tee -a "$TEST_LOG"
  log show --predicate 'subsystem == "com.agentharbor.AgentHarborFS"' --last 1m 2>&1 | tee -a "$TEST_LOG" || true

  exit 1
fi
echo "" | tee -a "$TEST_LOG"

# Step 6: Verify mount
echo "=== Step 6: Verify Mount ===" | tee -a "$TEST_LOG"
if mount | grep "$MOUNT_POINT" | tee -a "$TEST_LOG"; then
  echo "✅ Mount verified" | tee -a "$TEST_LOG"
else
  echo "❌ ERROR: Mount point not found in mount table" | tee -a "$TEST_LOG"
  exit 1
fi
echo "" | tee -a "$TEST_LOG"

# Step 7: Test basic filesystem operations
echo "=== Step 7: Test Basic Filesystem Operations ===" | tee -a "$TEST_LOG"

# Test 1: Create a directory
echo "Test 7.1: Creating directory..." | tee -a "$TEST_LOG"
TEST_DIR="$MOUNT_POINT/test_dir"
if mkdir "$TEST_DIR" 2>&1 | tee -a "$TEST_LOG"; then
  echo "✅ Directory created: $TEST_DIR" | tee -a "$TEST_LOG"
else
  echo "❌ ERROR: Failed to create directory" | tee -a "$TEST_LOG"
  exit 1
fi

# Test 2: Create a file
echo "Test 7.2: Creating file..." | tee -a "$TEST_LOG"
TEST_FILE="$TEST_DIR/test_file.txt"
TEST_CONTENT="Hello from AgentHarborFS FSKit extension! $(date)"
if echo "$TEST_CONTENT" >"$TEST_FILE" 2>&1 | tee -a "$TEST_LOG"; then
  echo "✅ File created: $TEST_FILE" | tee -a "$TEST_LOG"
else
  echo "❌ ERROR: Failed to create file" | tee -a "$TEST_LOG"
  exit 1
fi

# Test 3: Read the file
echo "Test 7.3: Reading file..." | tee -a "$TEST_LOG"
READ_CONTENT=$(cat "$TEST_FILE" 2>&1 | tee -a "$TEST_LOG")
if [ "$READ_CONTENT" = "$TEST_CONTENT" ]; then
  echo "✅ File content verified" | tee -a "$TEST_LOG"
else
  echo "❌ ERROR: File content mismatch" | tee -a "$TEST_LOG"
  echo "Expected: $TEST_CONTENT" | tee -a "$TEST_LOG"
  echo "Got: $READ_CONTENT" | tee -a "$TEST_LOG"
  exit 1
fi

# Test 4: List directory
echo "Test 7.4: Listing directory..." | tee -a "$TEST_LOG"
if ls -la "$TEST_DIR" 2>&1 | tee -a "$TEST_LOG"; then
  echo "✅ Directory listing successful" | tee -a "$TEST_LOG"
else
  echo "❌ ERROR: Failed to list directory" | tee -a "$TEST_LOG"
  exit 1
fi

# Test 5: Get file stats
echo "Test 7.5: Getting file stats..." | tee -a "$TEST_LOG"
if stat "$TEST_FILE" 2>&1 | tee -a "$TEST_LOG"; then
  echo "✅ File stats retrieved" | tee -a "$TEST_LOG"
else
  echo "❌ ERROR: Failed to get file stats" | tee -a "$TEST_LOG"
  exit 1
fi

# Test 6: Delete file
echo "Test 7.6: Deleting file..." | tee -a "$TEST_LOG"
if rm "$TEST_FILE" 2>&1 | tee -a "$TEST_LOG"; then
  echo "✅ File deleted" | tee -a "$TEST_LOG"
else
  echo "❌ ERROR: Failed to delete file" | tee -a "$TEST_LOG"
  exit 1
fi

# Test 7: Delete directory
echo "Test 7.7: Deleting directory..." | tee -a "$TEST_LOG"
if rmdir "$TEST_DIR" 2>&1 | tee -a "$TEST_LOG"; then
  echo "✅ Directory deleted" | tee -a "$TEST_LOG"
else
  echo "❌ ERROR: Failed to delete directory" | tee -a "$TEST_LOG"
  exit 1
fi

echo "" | tee -a "$TEST_LOG"
echo "✅ All filesystem operations completed successfully" | tee -a "$TEST_LOG"
echo "" | tee -a "$TEST_LOG"

# Step 8: Check filesystem mount status
echo "=== Step 8: Check Filesystem Mount Status ===" | tee -a "$TEST_LOG"
# Use 'mount' to verify the mount is registered (df may show root filesystem for FSKit mounts)
if mount | grep "$MOUNT_POINT" 2>&1 | tee -a "$TEST_LOG"; then
  echo "✅ Mount point registered in mount table" | tee -a "$TEST_LOG"
else
  echo "⚠️  Warning: Mount point not found in mount table (may be a known FSKit limitation)" | tee -a "$TEST_LOG"
fi
# Also show df output for informational purposes
echo "df output (informational):" | tee -a "$TEST_LOG"
df -h "$MOUNT_POINT" 2>&1 | tee -a "$TEST_LOG" || true
echo "" | tee -a "$TEST_LOG"

# Step 9: Unmount
echo "=== Step 9: Unmount Filesystem ===" | tee -a "$TEST_LOG"
if umount "$MOUNT_POINT" 2>&1 | tee -a "$TEST_LOG"; then
  echo "✅ Filesystem unmounted" | tee -a "$TEST_LOG"
else
  echo "❌ ERROR: Failed to unmount filesystem" | tee -a "$TEST_LOG"
  exit 1
fi
echo "" | tee -a "$TEST_LOG"

# Step 10: Verify unmount
echo "=== Step 10: Verify Unmount ===" | tee -a "$TEST_LOG"
if mount | grep -q "$MOUNT_POINT"; then
  echo "❌ ERROR: Mount point still appears in mount table" | tee -a "$TEST_LOG"
  exit 1
else
  echo "✅ Unmount verified" | tee -a "$TEST_LOG"
fi
echo "" | tee -a "$TEST_LOG"

# Success! The cleanup function will handle the rest
echo "=== Test Summary ===" | tee -a "$TEST_LOG"
echo "✅ Extension activation: PASS" | tee -a "$TEST_LOG"
echo "✅ Disk image creation: PASS" | tee -a "$TEST_LOG"
echo "✅ Disk attachment: PASS" | tee -a "$TEST_LOG"
echo "✅ Filesystem mount: PASS" | tee -a "$TEST_LOG"
echo "✅ Directory creation: PASS" | tee -a "$TEST_LOG"
echo "✅ File creation: PASS" | tee -a "$TEST_LOG"
echo "✅ File read: PASS" | tee -a "$TEST_LOG"
echo "✅ Directory listing: PASS" | tee -a "$TEST_LOG"
echo "✅ File stats: PASS" | tee -a "$TEST_LOG"
echo "✅ File deletion: PASS" | tee -a "$TEST_LOG"
echo "✅ Directory deletion: PASS" | tee -a "$TEST_LOG"
echo "✅ Filesystem unmount: PASS" | tee -a "$TEST_LOG"
echo "" | tee -a "$TEST_LOG"

exit 0
