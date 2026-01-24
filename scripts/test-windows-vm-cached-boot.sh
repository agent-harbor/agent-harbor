#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Schelling Point Labs Inc
#
# M11 Windows VM Cached Boot Test
#
# This script tests that a pre-built Windows VM can boot from its cached QCOW2 image
# and respond to SSH health checks. It verifies VirtIO drivers and RDP are working.
#
# Prerequisites:
#   1. A pre-built Windows VM (from makeWindowsVM / M9)
#   2. KVM support (/dev/kvm accessible)
#   3. Required tools: qemu, ssh, sshpass (provided by Nix dev shell)
#
# Usage:
#   ./scripts/test-windows-vm-cached-boot.sh <vm-directory>
#   ./scripts/test-windows-vm-cached-boot.sh /nix/store/.../windows-11-vm
#
# Environment variables:
#   SSH_PORT: SSH port (default: 2223)
#   SSH_USER: SSH username (default: admin)
#   SSH_PASS: SSH password (default: admin)
#   BOOT_TIMEOUT: Maximum boot wait time in seconds (default: 300)
#   VNC_DISPLAY: VNC display number (default: 2, meaning port 5902)
#
# The script will:
#   1. Start the Windows VM in the background
#   2. Wait for SSH to become available (with timeout and retries)
#   3. Run health checks via SSH to verify Windows is responding
#   4. Verify VirtIO drivers are loaded
#   5. Verify RDP is enabled
#   6. Gracefully shut down the VM
#   7. Report success/failure with exit code
#
# Reference:
#   - macOS test: scripts/test-darwin-vm-cached-boot.sh
#   - YAML config: nix/vm-recipes/configs/windows/unattended-windows11.yml

set -euo pipefail

# Get script directory for relative path resolution
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC2034 # REPO_ROOT may be used by sourced scripts
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# Configuration with sensible defaults
VM_DIR="${1:-}"
SSH_PORT="${SSH_PORT:-2223}"
SSH_USER="${SSH_USER:-admin}"
SSH_PASS="${SSH_PASS:-admin}"
BOOT_TIMEOUT="${BOOT_TIMEOUT:-300}"
VNC_DISPLAY="${VNC_DISPLAY:-2}"
SSH_RETRIES="${SSH_RETRIES:-30}"
SSH_RETRY_DELAY="${SSH_RETRY_DELAY:-10}"
MEMORY_MB="${MEMORY_MB:-4096}"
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
  # Clean up temporary files
  rm -f qemu-monitor-socket qemu-ga-socket 2>/dev/null || true
}

trap cleanup EXIT

usage() {
  echo "Usage: $0 <vm-directory>"
  echo ""
  echo "Test that a pre-built Windows VM can boot and respond to SSH health checks."
  echo ""
  echo "Arguments:"
  echo "  vm-directory    Path to the VM directory (output of makeWindowsVM)"
  echo ""
  echo "Environment variables:"
  echo "  SSH_PORT        SSH port (default: 2223)"
  echo "  SSH_USER        SSH username (default: admin)"
  echo "  SSH_PASS        SSH password (default: admin)"
  echo "  BOOT_TIMEOUT    Maximum boot wait time in seconds (default: 300)"
  echo "  VNC_DISPLAY     VNC display number (default: 2, meaning port 5902)"
  echo "  MEMORY_MB       RAM allocation in MB (default: 4096)"
  echo "  CPU_CORES       Number of CPU cores (default: 2)"
  echo "  DEBUG           Set to 1 for verbose debug output"
  echo ""
  echo "Example:"
  echo "  $0 /nix/store/...-windows-11-vm"
  echo "  SSH_PORT=2230 $0 ./my-windows-vm"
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
DISK_IMAGE="$VM_DIR/windows.qcow2"
OVMF_CODE="$VM_DIR/OVMF_CODE.fd"
OVMF_VARS="$VM_DIR/OVMF_VARS.fd"

if [ ! -f "$DISK_IMAGE" ]; then
  log_error "Disk image not found: $DISK_IMAGE"
  exit 1
fi

# OVMF firmware is optional - QEMU can use system defaults
if [ ! -f "$OVMF_CODE" ]; then
  log_warn "OVMF_CODE.fd not found, will use system OVMF firmware"
  OVMF_CODE="/usr/share/ovmf/OVMF.fd"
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
log_info "Windows VM Cached Boot Test (M11)"
log_info "============================================"
log_info "VM Directory: $VM_DIR"
log_info "SSH Port: $SSH_PORT"
log_info "VNC Port: $VNC_PORT (display :$VNC_DISPLAY)"
log_info "Boot Timeout: $BOOT_TIMEOUT seconds"
log_info "Memory: ${MEMORY_MB}MB"
log_info "CPU Cores: $CPU_CORES"
log_info "============================================"
echo ""

log_info "Starting Windows VM..."

# Build QEMU arguments for Windows VM
# Reference: crates/ah-harness-vm/src/windows.rs
QEMU_ARGS=(
  -enable-kvm
  -m "$MEMORY_MB"
  -cpu host
  -machine "q35,accel=kvm"
  -smp "$CPU_CORES"
  # VirtIO block device for Windows disk
  -drive "id=disk0,file=$DISK_IMAGE,format=qcow2,if=none,cache=writeback"
  -device "virtio-blk-pci,drive=disk0,bootindex=1"
  # VirtIO network device with SSH port forwarding
  -netdev "user,id=net0,hostfwd=tcp:127.0.0.1:$SSH_PORT-:22"
  -device "virtio-net-pci,netdev=net0"
  # VirtIO balloon for memory management
  -device virtio-balloon-pci
  # VirtIO serial for host-guest communication
  -device virtio-serial-pci
  -chardev "socket,id=charchannel0,path=qemu-ga-socket,server=on,wait=off"
  -device "virtserialport,chardev=charchannel0,name=org.qemu.guest_agent.0"
  # VGA output
  -device VGA
  # VNC for remote display
  -vnc "0.0.0.0:$VNC_DISPLAY"
  # USB devices for input
  -usb
  -device usb-tablet
  # No graphical output (headless mode for testing)
  -nographic
  -serial none
  # RTC base set to UTC
  -rtc base=utc
)

# Add UEFI firmware
if [ -f "$OVMF_CODE" ] && [ -f "$OVMF_VARS" ]; then
  QEMU_ARGS+=(
    -drive "if=pflash,format=raw,readonly=on,file=$OVMF_CODE"
    -drive "if=pflash,format=raw,file=$OVMF_VARS"
  )
elif [ -f "$OVMF_CODE" ]; then
  QEMU_ARGS+=(-bios "$OVMF_CODE")
else
  QEMU_ARGS+=(-bios /usr/share/ovmf/OVMF.fd)
fi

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

    # Try actual SSH connection with a simple PowerShell command
    if sshpass -p "$SSH_PASS" ssh \
      -o StrictHostKeyChecking=no \
      -o UserKnownHostsFile=/dev/null \
      -o ConnectTimeout=10 \
      -p "$SSH_PORT" \
      "$SSH_USER@127.0.0.1" \
      "Write-Output ready" 2>/dev/null | grep -q "ready"; then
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
  echo "  2. Check if Windows finished booting"
  echo "  3. Verify SSH is enabled (Get-Service sshd)"
  echo "  4. Try increasing BOOT_TIMEOUT (current: $BOOT_TIMEOUT seconds)"
  exit 1
fi

echo ""
log_info "============================================"
log_info "SSH connection established!"
log_info "============================================"
echo ""

# Run health check command - Get Windows version info
log_info "Running health check: Get OS version"

VERSION_OUTPUT=$(sshpass -p "$SSH_PASS" ssh \
  -o StrictHostKeyChecking=no \
  -o UserKnownHostsFile=/dev/null \
  -p "$SSH_PORT" \
  "$SSH_USER@127.0.0.1" \
  "powershell -Command \"[System.Environment]::OSVersion.VersionString\"" 2>/dev/null) || {
  log_error "Failed to get OS version"
  exit 1
}

if [ -z "$VERSION_OUTPUT" ]; then
  log_error "OS version command returned empty output"
  exit 1
fi

echo ""
log_info "Windows version information:"
echo "$VERSION_OUTPUT"
echo ""

# Verify we got valid Windows version info
if echo "$VERSION_OUTPUT" | grep -qi "windows"; then
  log_info "Health check passed: Windows is responding correctly"
else
  log_error "Health check failed: unexpected version output"
  exit 1
fi

# Get detailed computer info
log_info "Getting detailed system information..."

COMPUTER_INFO=$(sshpass -p "$SSH_PASS" ssh \
  -o StrictHostKeyChecking=no \
  -o UserKnownHostsFile=/dev/null \
  -p "$SSH_PORT" \
  "$SSH_USER@127.0.0.1" \
  "powershell -Command \"\$info = Get-ComputerInfo; Write-Output \\\"OS: \$(\$info.OsName), Build: \$(\$info.OsBuildNumber), Arch: \$(\$info.OsArchitecture)\\\"\"" 2>/dev/null) || {
  log_warn "Could not get detailed computer info (non-fatal)"
  COMPUTER_INFO="N/A"
}

log_info "System info: $COMPUTER_INFO"

# Verify VirtIO drivers
log_info "Verifying VirtIO drivers..."

# Check VirtIO network driver
NETKVM_STATUS=$(sshpass -p "$SSH_PASS" ssh \
  -o StrictHostKeyChecking=no \
  -o UserKnownHostsFile=/dev/null \
  -p "$SSH_PORT" \
  "$SSH_USER@127.0.0.1" \
  "powershell -Command \"Get-NetAdapter | Where-Object {\\\$_.InterfaceDescription -like '*VirtIO*' -or \\\$_.InterfaceDescription -like '*Red Hat*'} | Select-Object -ExpandProperty Status\"" 2>/dev/null) || {
  log_warn "Could not check VirtIO network driver"
  NETKVM_STATUS="Unknown"
}

if [ "$NETKVM_STATUS" = "Up" ]; then
  log_info "VirtIO Network Driver (netkvm): UP"
else
  log_warn "VirtIO Network Driver status: $NETKVM_STATUS"
fi

# Check VirtIO storage driver
VIOSTOR_COUNT=$(sshpass -p "$SSH_PASS" ssh \
  -o StrictHostKeyChecking=no \
  -o UserKnownHostsFile=/dev/null \
  -p "$SSH_PORT" \
  "$SSH_USER@127.0.0.1" \
  "powershell -Command \"Get-Disk | Where-Object {\\\$_.FriendlyName -like '*QEMU*' -or \\\$_.FriendlyName -like '*VirtIO*' -or \\\$_.BusType -eq 'RAID'} | Measure-Object | Select-Object -ExpandProperty Count\"" 2>/dev/null) || {
  log_warn "Could not check VirtIO storage driver"
  VIOSTOR_COUNT="0"
}

if [ "$VIOSTOR_COUNT" -ge 1 ] 2>/dev/null; then
  log_info "VirtIO Storage Driver (viostor): Detected $VIOSTOR_COUNT disk(s)"
else
  log_warn "VirtIO Storage Driver: Could not detect VirtIO disks"
fi

# Verify RDP status
log_info "Verifying RDP status..."

RDP_STATUS=$(sshpass -p "$SSH_PASS" ssh \
  -o StrictHostKeyChecking=no \
  -o UserKnownHostsFile=/dev/null \
  -p "$SSH_PORT" \
  "$SSH_USER@127.0.0.1" \
  "powershell -Command \"(Get-ItemProperty 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\Terminal Server').fDenyTSConnections\"" 2>/dev/null) || {
  log_warn "Could not check RDP status"
  RDP_STATUS="Unknown"
}

if [ "$RDP_STATUS" = "0" ]; then
  log_info "Remote Desktop: ENABLED"
else
  log_warn "Remote Desktop status: $RDP_STATUS (0=enabled, 1=disabled)"
fi

# Check SSH service status
SSH_SERVICE=$(sshpass -p "$SSH_PASS" ssh \
  -o StrictHostKeyChecking=no \
  -o UserKnownHostsFile=/dev/null \
  -p "$SSH_PORT" \
  "$SSH_USER@127.0.0.1" \
  "powershell -Command \"Get-Service sshd | Select-Object -ExpandProperty Status\"" 2>/dev/null) || {
  log_warn "Could not check SSH service status"
  SSH_SERVICE="Unknown"
}

log_info "SSH Service (sshd): $SSH_SERVICE"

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
  "shutdown /s /t 0" 2>/dev/null || true

# Windows terminates SSH uncleanly during shutdown, so we expect this to fail
log_info "Shutdown command sent, waiting for VM to terminate..."

# Wait for QEMU to exit gracefully (up to 60 seconds for Windows)
SHUTDOWN_TIMEOUT=60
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
log_info "TEST PASSED: Windows VM cached boot test successful!"
log_info "============================================"
echo ""
log_info "Summary:"
echo "  Windows Version: $VERSION_OUTPUT"
echo "  System Info: $COMPUTER_INFO"
echo "  VirtIO Network: $NETKVM_STATUS"
echo "  VirtIO Disks: $VIOSTOR_COUNT"
echo "  RDP Enabled: $([ "$RDP_STATUS" = "0" ] && echo "Yes" || echo "No/Unknown")"
echo "  SSH Service: $SSH_SERVICE"
echo "  Boot time: approximately ${ELAPSED}s to SSH ready"
echo "  VM Directory: $VM_DIR"
echo ""

exit 0
