#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Schelling Point Labs Inc
#
# M15 macOS VM Cached Boot Test
#
# This script tests that a pre-built macOS VM can boot from its cached QCOW2 image
# and respond to SSH health checks.
#
# Prerequisites:
#   1. A pre-built macOS VM (from makeDarwinVM / M14)
#   2. KVM support (/dev/kvm accessible)
#   3. Required tools: qemu, ssh, sshpass (provided by Nix dev shell)
#
# Usage:
#   ./scripts/test-darwin-vm-cached-boot.sh <vm-directory>
#   ./scripts/test-darwin-vm-cached-boot.sh /nix/store/.../macos-ventura-vm
#
# Environment variables:
#   SSH_PORT: SSH port (default: 2225)
#   SSH_USER: SSH username (default: admin)
#   SSH_PASS: SSH password (default: admin)
#   BOOT_TIMEOUT: Maximum boot wait time in seconds (default: 180)
#   VNC_DISPLAY: VNC display number (default: 1, meaning port 5901)
#
# The script will:
#   1. Start the macOS VM in the background
#   2. Wait for SSH to become available (with timeout and retries)
#   3. Run sw_vers via SSH to verify macOS is responding
#   4. Gracefully shut down the VM
#   5. Report success/failure with exit code
#
# Reference: NixThePlanet vm-test.nix pattern

set -euo pipefail

# Get script directory for relative path resolution
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC2034 # REPO_ROOT may be used by sourced scripts
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# Configuration with sensible defaults
VM_DIR="${1:-}"
SSH_PORT="${SSH_PORT:-2225}"
SSH_USER="${SSH_USER:-admin}"
SSH_PASS="${SSH_PASS:-admin}"
BOOT_TIMEOUT="${BOOT_TIMEOUT:-180}"
VNC_DISPLAY="${VNC_DISPLAY:-1}"
SSH_RETRIES="${SSH_RETRIES:-30}"
SSH_RETRY_DELAY="${SSH_RETRY_DELAY:-6}"
MEMORY_MB="${MEMORY_MB:-6144}"
CPU_CORES="${CPU_CORES:-2}"

# Calculate VNC port from display number
VNC_PORT=$((5900 + VNC_DISPLAY))

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m' # No Color

log_info() {
  echo -e "${GREEN}[INFO]${NC} $1"
}

log_warn() {
  echo -e "${YELLOW}[WARN]${NC} $1"
}

log_error() {
  echo -e "${RED}[ERROR]${NC} $1"
}

log_debug() {
  if [ "${DEBUG:-}" = "1" ]; then
    echo -e "${BLUE}[DEBUG]${NC} $1"
  fi
}

# Apple SMC key - required for macOS to boot in QEMU
# This is a well-known string used by all macOS virtualization projects
APPLE_SMC_KEY="ourhardworkbythesewordsguardedpleasedontsteal(c)AppleComputerInc"

# CPU options for macOS compatibility
CPU_OPTIONS="+ssse3,+sse4.2,+popcnt,+avx,+aes,+xsave,+xsaveopt,check"

# Global variable for QEMU PID
QEMU_PID=""

# Cleanup function called by trap on EXIT
# shellcheck disable=SC2317 # Function is called indirectly via trap
cleanup() {
  log_info "Cleaning up..."
  if [ -n "$QEMU_PID" ] && kill -0 "$QEMU_PID" 2>/dev/null; then
    log_info "Sending SIGTERM to QEMU (PID: $QEMU_PID)"
    kill "$QEMU_PID" 2>/dev/null || true
    # Wait briefly for graceful shutdown
    sleep 5
    # Force kill if still running
    if kill -0 "$QEMU_PID" 2>/dev/null; then
      log_warn "QEMU still running, sending SIGKILL"
      kill -9 "$QEMU_PID" 2>/dev/null || true
    fi
  fi
  # Clean up monitor socket
  rm -f qemu-monitor-socket 2>/dev/null || true
}

trap cleanup EXIT

usage() {
  echo "Usage: $0 <vm-directory>"
  echo ""
  echo "Test that a pre-built macOS VM can boot and respond to SSH health checks."
  echo ""
  echo "Arguments:"
  echo "  vm-directory    Path to the VM directory (output of makeDarwinVM)"
  echo ""
  echo "Environment variables:"
  echo "  SSH_PORT        SSH port (default: 2225)"
  echo "  SSH_USER        SSH username (default: admin)"
  echo "  SSH_PASS        SSH password (default: admin)"
  echo "  BOOT_TIMEOUT    Maximum boot wait time in seconds (default: 180)"
  echo "  VNC_DISPLAY     VNC display number (default: 1, meaning port 5901)"
  echo "  MEMORY_MB       RAM allocation in MB (default: 6144)"
  echo "  CPU_CORES       Number of CPU cores (default: 2)"
  echo "  DEBUG           Set to 1 for verbose debug output"
  echo ""
  echo "Example:"
  echo "  $0 /nix/store/...-macos-ventura-vm"
  echo "  SSH_PORT=2226 $0 ./my-macos-vm"
}

# Validate arguments
if [ -z "$VM_DIR" ]; then
  log_error "VM directory not specified"
  echo ""
  usage
  exit 1
fi

if [ ! -d "$VM_DIR" ]; then
  log_error "VM directory not found: $VM_DIR"
  exit 1
fi

# Verify required files
DISK_IMAGE="$VM_DIR/mac_hdd_ng.qcow2"
OPENCORE_DIR="$VM_DIR/OpenCore"
OVMF_CODE="$VM_DIR/OVMF_CODE.fd"
OVMF_VARS="$VM_DIR/OVMF_VARS-1920x1080.fd"

if [ ! -f "$DISK_IMAGE" ]; then
  log_error "Disk image not found: $DISK_IMAGE"
  exit 1
fi

if [ ! -d "$OPENCORE_DIR" ]; then
  log_error "OpenCore directory not found: $OPENCORE_DIR"
  exit 1
fi

if [ ! -f "$OVMF_CODE" ]; then
  log_error "OVMF_CODE.fd not found: $OVMF_CODE"
  exit 1
fi

if [ ! -f "$OVMF_VARS" ]; then
  log_error "OVMF_VARS not found: $OVMF_VARS"
  exit 1
fi

# Check for KVM support
if [ ! -r /dev/kvm ]; then
  log_error "KVM not available. Please ensure:"
  echo "  1. KVM kernel module is loaded (modprobe kvm_intel or kvm_amd)"
  echo "  2. You have permission to access /dev/kvm"
  exit 1
fi

# Check for required tools
for cmd in qemu-system-x86_64 ssh-keyscan sshpass; do
  if ! command -v "$cmd" &>/dev/null; then
    log_error "Required command not found: $cmd"
    echo "  Please run this script from within the Nix dev shell"
    exit 1
  fi
done

echo ""
log_info "============================================"
log_info "macOS VM Cached Boot Test (M15)"
log_info "============================================"
log_info "VM Directory: $VM_DIR"
log_info "SSH Port: $SSH_PORT"
log_info "VNC Port: $VNC_PORT (display :$VNC_DISPLAY)"
log_info "Boot Timeout: $BOOT_TIMEOUT seconds"
log_info "Memory: ${MEMORY_MB}MB"
log_info "CPU Cores: $CPU_CORES"
log_info "============================================"
echo ""

log_info "Starting macOS VM..."

# Calculate SMP value (threads = cores * 2 for hyper-threading simulation)
SMP_THREADS=$((CPU_CORES * 2))

# Build QEMU arguments
# Reference: nix/vm-recipes/builders/darwin/default.nix makeDarwinRunScript
# shellcheck disable=SC2054 # Commas are part of QEMU option values, not array separators
QEMU_ARGS=(
  -enable-kvm
  -m "$MEMORY_MB"
  -cpu "Penryn,kvm=on,vendor=GenuineIntel,+invtsc,vmware-cpuid-freq=on,$CPU_OPTIONS"
  -machine q35
  -smp "$SMP_THREADS,cores=$CPU_CORES,sockets=1"
  -usb -device usb-kbd -device usb-tablet
  -device usb-ehci,id=ehci
  -device nec-usb-xhci,id=xhci
  -global nec-usb-xhci.msi=off
  -device "isa-applesmc,osk=$APPLE_SMC_KEY"
  -drive "if=pflash,format=raw,readonly=on,file=$OVMF_CODE"
  -drive "if=pflash,format=raw,readonly=on,file=$OVMF_VARS"
  -smbios type=2
  -device ich9-intel-hda -device hda-duplex
  -drive "id=OpenCoreBoot,if=virtio,snapshot=on,format=qcow2,file=$OPENCORE_DIR/OpenCore.qcow2"
  -drive "id=MacHDD,if=virtio,file=$DISK_IMAGE,format=qcow2"
  -netdev "user,id=net0,hostfwd=tcp:127.0.0.1:$SSH_PORT-:22"
  -device "virtio-net-pci,netdev=net0,id=net0,mac=52:54:00:c9:18:27"
  -device virtio-vga
  -monitor unix:qemu-monitor-socket,server,nowait
  -vnc "0.0.0.0:$VNC_DISPLAY"
  -nographic
  -serial none
)

log_debug "QEMU command: qemu-system-x86_64 ${QEMU_ARGS[*]}"

# Start QEMU in the background
qemu-system-x86_64 "${QEMU_ARGS[@]}" &
QEMU_PID=$!

log_info "QEMU started with PID: $QEMU_PID"
log_info "VNC available at: localhost:$VNC_PORT"
echo ""

# Wait for SSH to become available
log_info "Waiting for SSH to become available (up to $BOOT_TIMEOUT seconds)..."

SSH_READY=false
START_TIME=$(date +%s)

for i in $(seq 1 "$SSH_RETRIES"); do
  CURRENT_TIME=$(date +%s)
  ELAPSED=$((CURRENT_TIME - START_TIME))

  if [ "$ELAPSED" -ge "$BOOT_TIMEOUT" ]; then
    log_error "Boot timeout exceeded ($BOOT_TIMEOUT seconds)"
    break
  fi

  log_info "SSH probe attempt $i/$SSH_RETRIES (elapsed: ${ELAPSED}s)..."

  # Try ssh-keyscan first to check if SSH is listening
  if ssh-keyscan -p "$SSH_PORT" 127.0.0.1 2>/dev/null | grep -q "ssh-"; then
    log_info "SSH is listening, attempting connection..."

    # Try actual SSH connection with sw_vers to verify macOS is ready
    if sshpass -p "$SSH_PASS" ssh \
      -o StrictHostKeyChecking=no \
      -o UserKnownHostsFile=/dev/null \
      -o ConnectTimeout=10 \
      -p "$SSH_PORT" \
      "$SSH_USER@127.0.0.1" \
      "echo 'SSH connection successful'" 2>/dev/null; then
      SSH_READY=true
      break
    fi
  fi

  # Check if QEMU is still running
  if ! kill -0 "$QEMU_PID" 2>/dev/null; then
    log_error "QEMU process died unexpectedly"
    exit 1
  fi

  sleep "$SSH_RETRY_DELAY"
done

if [ "$SSH_READY" != "true" ]; then
  log_error "Failed to establish SSH connection within timeout"
  echo ""
  log_warn "Troubleshooting tips:"
  echo "  1. Connect to VNC at localhost:$VNC_PORT to see the VM screen"
  echo "  2. Check if macOS finished booting"
  echo "  3. Verify SSH is enabled (System Preferences > Sharing > Remote Login)"
  echo "  4. Try increasing BOOT_TIMEOUT (current: $BOOT_TIMEOUT seconds)"
  exit 1
fi

echo ""
log_info "============================================"
log_info "SSH connection established!"
log_info "============================================"
echo ""

# Run health check command (sw_vers to get macOS version info)
log_info "Running health check: sw_vers"

SW_VERS_OUTPUT=$(sshpass -p "$SSH_PASS" ssh \
  -o StrictHostKeyChecking=no \
  -o UserKnownHostsFile=/dev/null \
  -p "$SSH_PORT" \
  "$SSH_USER@127.0.0.1" \
  "sw_vers" 2>/dev/null) || {
  log_error "Failed to run sw_vers command"
  exit 1
}

if [ -z "$SW_VERS_OUTPUT" ]; then
  log_error "sw_vers command returned empty output"
  exit 1
fi

echo ""
log_info "macOS version information:"
echo "$SW_VERS_OUTPUT"
echo ""

# Verify we got valid macOS version info
if echo "$SW_VERS_OUTPUT" | grep -q "ProductName"; then
  log_info "Health check passed: macOS is responding correctly"
else
  log_error "Health check failed: unexpected sw_vers output"
  exit 1
fi

# Extract version for summary
PRODUCT_NAME=$(echo "$SW_VERS_OUTPUT" | grep "ProductName" | awk -F':\t' '{print $2}' || echo "Unknown")
PRODUCT_VERSION=$(echo "$SW_VERS_OUTPUT" | grep "ProductVersion" | awk -F':\t' '{print $2}' || echo "Unknown")
BUILD_VERSION=$(echo "$SW_VERS_OUTPUT" | grep "BuildVersion" | awk -F':\t' '{print $2}' || echo "Unknown")

# Graceful shutdown via SSH
echo ""
log_info "============================================"
log_info "Initiating graceful shutdown..."
log_info "============================================"
echo ""

sshpass -p "$SSH_PASS" ssh \
  -o StrictHostKeyChecking=no \
  -o UserKnownHostsFile=/dev/null \
  -p "$SSH_PORT" \
  "$SSH_USER@127.0.0.1" \
  "echo '$SSH_PASS' | sudo -S shutdown -h now" 2>/dev/null || true

# macOS terminates SSH uncleanly during shutdown, so we expect this to fail
log_info "Shutdown command sent, waiting for VM to terminate..."

# Wait for QEMU to exit gracefully (up to 30 seconds)
SHUTDOWN_TIMEOUT=30
for i in $(seq 1 "$SHUTDOWN_TIMEOUT"); do
  if ! kill -0 "$QEMU_PID" 2>/dev/null; then
    log_info "VM shut down gracefully after $i seconds"
    QEMU_PID="" # Clear so cleanup doesn't try to kill again
    break
  fi
  sleep 1
done

# If still running, the cleanup trap will handle it
if [ -n "$QEMU_PID" ] && kill -0 "$QEMU_PID" 2>/dev/null; then
  log_warn "VM did not shut down gracefully within $SHUTDOWN_TIMEOUT seconds"
  log_warn "Will be killed by cleanup handler"
fi

echo ""
log_info "============================================"
log_info "TEST PASSED: macOS VM cached boot test successful!"
log_info "============================================"
echo ""
log_info "Summary:"
echo "  Product: $PRODUCT_NAME $PRODUCT_VERSION ($BUILD_VERSION)"
echo "  Boot time: approximately ${ELAPSED}s to SSH ready"
echo "  VM Directory: $VM_DIR"
echo ""

exit 0
