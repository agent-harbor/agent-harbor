#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Docker-based Nix package installation testing across multiple Linux distributions
# v2 with watch mode, background containers, and health checks
#
# Usage:
#   ./docker-test.sh [distro1 distro2 ...]     # Sequential batch mode
#   ./docker-test.sh all                       # Test all default distros
#   ./docker-test.sh --watch [distros...]     # Watch mode with live updates
#
# Examples:
#   GITHUB_TOKEN=$(gh auth token) ./docker-test.sh all
#   ./docker-test.sh --watch ubuntu:24.04 debian:12

set -euo pipefail

# ============================================================================
# Configuration
# ============================================================================

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
PROJECT_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
INSTALL_SCRIPT="$PROJECT_ROOT/install/install-agent-harbor.sh"

# Default distros to test when "all" is specified (14 distros)
DEFAULT_TEST_DISTROS=(
  # Debian-based
  "ubuntu:25.10"
  "ubuntu:24.04"
  "ubuntu:22.04"
  "debian:12"
  "debian:11"
  # RHEL-based
  "fedora:41"
  "fedora:40"
  "almalinux:9"
  "rockylinux:9"
  "quay.io/centos/centos:stream9"
  # Rolling/Other
  "archlinux:latest"
  "alpine:3.20"
  "opensuse/leap:15.6"
  "gentoo/stage3:latest"
)

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m' # No Color

# Container prefix for easy identification
CONTAINER_PREFIX="ah-test-"

# ============================================================================
# Cleanup functions
# ============================================================================

cleanup_all_containers() {
  # Stop all containers from previous runs
  local containers
  containers=$(docker ps -q --filter "name=${CONTAINER_PREFIX}" 2>/dev/null || true)
  if [ -n "$containers" ]; then
    docker rm -f $containers >/dev/null 2>&1 || true
  fi
}

cleanup_cached_images() {
  # Remove cached base images to force fresh package installs
  info "Cleaning up cached Docker images..."
  local images
  images=$(docker images -q --filter "reference=${CONTAINER_PREFIX}base-*" 2>/dev/null || true)
  if [ -n "$images" ]; then
    docker rmi -f $images >/dev/null 2>&1 || true
    info "Cached images removed"
  else
    info "No cached images found"
  fi
}

# Global variable to track interrupt count
INTERRUPT_COUNT=0

cleanup_on_exit() {
  local exit_code=$?
  # Kill all background jobs
  jobs -p | xargs -r kill >/dev/null 2>&1 || true
  # Stop all our containers
  cleanup_all_containers
  exit $exit_code
}

handle_interrupt() {
  INTERRUPT_COUNT=$((INTERRUPT_COUNT + 1))

  if [ "$INTERRUPT_COUNT" -eq 1 ]; then
    echo ""
    warn "Caught interrupt signal, cleaning up..."
    warn "Press Ctrl-C again within 2 seconds to force exit"

    # Give user 2 seconds to press Ctrl-C again
    sleep 2

    # If we got here, no second interrupt - do graceful cleanup
    cleanup_on_exit
  else
    # Second interrupt - force exit immediately
    error "Force exiting without cleanup!"
    exit 130
  fi
}

# Set trap for interrupt (Ctrl-C) - two-stage like Docker
trap handle_interrupt INT
# Keep EXIT trap for normal cleanup
trap cleanup_on_exit EXIT TERM

# ============================================================================
# Logging utilities
# ============================================================================

# CI mode detection
ci_mode=""

# All logging functions output to stderr so they don't pollute function return values
info() {
  if [ -n "$ci_mode" ]; then
    echo "[INFO] $*" >&2
  else
    echo -e "${BLUE}[INFO]${NC} $*" >&2
  fi
}
warn() {
  if [ -n "$ci_mode" ]; then
    echo "[WARN] $*" >&2
  else
    echo -e "${YELLOW}[WARN]${NC} $*" >&2
  fi
}
error() {
  if [ -n "$ci_mode" ]; then
    echo "[ERROR] $*" >&2
  else
    echo -e "${RED}[ERROR]${NC} $*" >&2
  fi
}
success() {
  if [ -n "$ci_mode" ]; then
    echo "[PASS] $*" >&2
  else
    echo -e "${GREEN}[PASS]${NC} $*" >&2
  fi
}
fail() {
  if [ -n "$ci_mode" ]; then
    echo "[FAIL] $*" >&2
  else
    echo -e "${RED}[FAIL]${NC} $*" >&2
  fi
}
die() {
  error "$*"
  exit 1
}

# ============================================================================
# Helper functions
# ============================================================================

# Copy install scripts to a temp directory for mounting in containers
# Usage: copy_install_scripts <tmpdir>
copy_install_scripts() {
  local tmpdir="$1"
  mkdir -p "$tmpdir/install/lib"
  cp "$PROJECT_ROOT/install/install-nix.sh" "$tmpdir/install/"
  cp "$PROJECT_ROOT/install/lib/common.sh" "$tmpdir/install/lib/"
}

# ============================================================================
# CI mode helpers
# ============================================================================

# Output distros as JSON for CI matrix generation
output_ci_matrix() {
  local -a distros=("$@")
  echo "{\"include\":["
  local first=1
  for distro in "${distros[@]}"; do
    # Sanitize distro name for use in artifact names (replace : and / with -)
    local safe_name=$(echo "$distro" | tr ':/' '-')
    if [ "$first" -eq 1 ]; then
      first=0
    else
      echo ","
    fi
    echo -n "  {\"distro\":\"$distro\",\"safe_name\":\"$safe_name\"}"
  done
  echo ""
  echo "]}"
}

# Get the short distro name (without registry prefix or tag) for caching
get_distro_cache_key() {
  local distro="$1"
  # Extract just the distro name and tag for the cache key
  # e.g., "ubuntu:24.04" -> "ubuntu-24.04"
  # e.g., "quay.io/centos/centos:stream9" -> "centos-stream9"
  local basename=$(basename "$distro")
  echo "$basename" | tr ':' '-'
}

# CI mode: run single distro test with plain output
# Outputs logs to stdout for GitHub Actions capture
run_ci_test() {
  local distro="$1"
  local cache_packages="${2:-}"

  info "Starting CI test for $distro"
  echo "::group::Test Setup"
  echo "distro=$distro"
  echo "cache_packages=$cache_packages"
  echo "::endgroup::"

  local tmpdir
  tmpdir=$(mktemp -d)
  info "Using temp dir: $tmpdir"

  # Determine which image to use
  local image_to_use="$distro"
  if [ -n "$cache_packages" ]; then
    local cached_img
    cached_img=$(get_cached_base_image "$distro")
    if [ -n "$cached_img" ]; then
      image_to_use="$cached_img"
      info "Using cached base image: $cached_img"
      # Verify the image actually exists
      if ! docker image inspect "$cached_img" >/dev/null 2>&1; then
        error "Cached image $cached_img does not exist in Docker!"
        echo "Available images:"
        docker images | grep ah-test-base || true
        info "Falling back to original image: $distro"
        image_to_use="$distro"
      fi
    else
      info "No cached image found, using original: $distro"
    fi
  fi

  # Copy install scripts to tmpdir so they're mounted in container
  info "Copying install scripts..."
  copy_install_scripts "$tmpdir"

  # Generate test script
  generate_test_script "/test/test.log" >"$tmpdir/test.sh"
  chmod +x "$tmpdir/test.sh"
  touch "$tmpdir/test.log"

  local start_time end_time duration
  start_time=$(date +%s)

  echo "::group::Docker Run"
  info "Starting container..."

  local container_name="${CONTAINER_PREFIX}ci-$(date +%s)"
  local exit_code=0

  # Run container and capture logs in real-time for CI
  if ! docker run --rm \
    --name "$container_name" \
    --env "GITHUB_TOKEN=${GITHUB_TOKEN:-}" \
    --env "STORE_PATH_x86_64_linux=${STORE_PATH_x86_64_linux:-}" \
    --env "STORE_PATH_aarch64_darwin=${STORE_PATH_aarch64_darwin:-}" \
    -v "$tmpdir:/test:rw" \
    "$image_to_use" \
    /test/test.sh 2>&1; then
    exit_code=1
  fi

  end_time=$(date +%s)
  duration=$((end_time - start_time))

  echo "::endgroup::"

  # Output logs
  echo "::group::Test Logs"
  if [ -f "$tmpdir/test.log" ]; then
    cat "$tmpdir/test.log"
  fi
  echo "::endgroup::"

  # Cleanup
  rm -rf "$tmpdir"

  # Output result in GitHub Actions format
  if [ "$exit_code" -eq 0 ]; then
    echo "::notice::✓ $distro passed (${duration}s)"
    success "$distro - ${duration}s"
    return 0
  else
    echo "::error::✗ $distro failed (${duration}s)"
    fail "$distro - ${duration}s"
    return 1
  fi
}

generate_test_script() {
  local log_file="${1:-/tmp/test.log}"
  cat <<SH
#!/bin/sh
set -e

# Redirect all output to log file for debugging
exec > "$log_file" 2>&1

echo "=== Starting Nix + Agent Harbor Installation Test ==="
echo "Container: \$(cat /etc/os-release | grep -E '^(NAME|VERSION|ID)=' | head -3)"
echo "Architecture: \$(uname -m)"
echo "Date: \$(date -Iseconds)"
echo ""

# Detect package manager and install dependencies
echo "[0/3] Installing native dependencies..."
if command -v apt-get >/dev/null 2>&1; then
  echo "  -> Using apt-get (Debian/Ubuntu)"
  export DEBIAN_FRONTEND=noninteractive
  apt-get update
  apt-get install -y --no-install-recommends curl git xz-utils ca-certificates
elif command -v dnf >/dev/null 2>&1; then
  echo "  -> Using dnf (Fedora/RHEL)"
  if ! command -v curl >/dev/null 2>&1; then
    echo "  -> Installing curl..."
    dnf install -y --allowerasing curl || true
  fi
  if ! command -v git >/dev/null 2>&1; then
    echo "  -> Installing git..."
    dnf install -y --allowerasing git
  fi
  if ! command -v xz >/dev/null 2>&1; then
    echo "  -> Installing xz..."
    dnf install -y --allowerasing xz
  fi
  dnf install -y --allowerasing ca-certificates || true
  echo "  -> Dependencies installed"
elif command -v yum >/dev/null 2>&1; then
  echo "  -> Using yum (RHEL/CentOS legacy)"
  yum install -y curl git xz ca-certificates
elif command -v pacman >/dev/null 2>&1; then
  echo "  -> Using pacman (Arch)"
  # Use -Syu for full system upgrade to avoid partial upgrade conflicts
  # (e.g., libgcc/libstdc++ conflicting with existing gcc-libs)
  pacman -Syu --noconfirm curl git xz ca-certificates-utils
elif command -v apk >/dev/null 2>&1; then
  echo "  -> Using apk (Alpine)"
  apk add --no-cache curl git xz ca-certificates bash
elif command -v zypper >/dev/null 2>&1; then
  echo "  -> Using zypper (openSUSE)"
  zypper install -y curl git xz ca-certificates
elif command -v emerge >/dev/null 2>&1; then
  echo "  -> Using emerge (Gentoo)"
  # Disable sandbox features for Docker container compatibility
  export FEATURES="-ipc-sandbox -network-sandbox -pid-sandbox"
  echo "  -> Disabled Portage sandbox features (Docker compatibility)"
  # Check if all required binaries are already installed (cached environment)
  if command -v bash >/dev/null 2>&1 && command -v curl >/dev/null 2>&1 && \
     command -v git >/dev/null 2>&1 && command -v xz >/dev/null 2>&1; then
    echo "  -> All dependencies already installed (cached), skipping sync"
  else
    # Need to sync and install
    if [ -f /etc/portage/make.conf ]; then
      echo "  -> Syncing portage repository..."
      emerge-webrsync -q 2>/dev/null || true
      emerge --sync -q 2>/dev/null || true
    fi
    emerge -v --quiet-build y app-shells/bash net-misc/curl dev-vcs/git app-arch/xz-utils || {
      emerge -v app-shells/bash net-misc/curl dev-vcs/git app-arch/xz-utils
    }
  fi
else
  echo "ERROR: Unknown package manager"
  exit 1
fi
echo "  -> Native dependencies installed"

echo ""
echo "[1/3] Installing Agent Harbor via Nix (using install-nix.sh)..."
echo "  -> Running install-nix.sh with NO_CONFIRM=true..."

# Use our new modular install script
NO_CONFIRM=true GITHUB_TOKEN="\${GITHUB_TOKEN:-}" /test/install/install-nix.sh 2>&1 || {
  echo "ERROR: install-nix.sh failed"
  exit 1
}

echo "  -> Agent Harbor installation complete"

echo ""
echo "[2/3] Verifying snapshot daemon systemd unit..."
DAEMON_BIN=""
if [ -x "\$HOME/.nix-profile/bin/ah-fs-snapshots-daemon" ]; then
  DAEMON_BIN="\$HOME/.nix-profile/bin/ah-fs-snapshots-daemon"
elif [ -x "/nix/var/nix/profiles/default/bin/ah-fs-snapshots-daemon" ]; then
  DAEMON_BIN="/nix/var/nix/profiles/default/bin/ah-fs-snapshots-daemon"
fi

if [ -z "\$DAEMON_BIN" ]; then
  echo "  -> SKIPPED: ah-fs-snapshots-daemon binary not present in this build"
else
  UNIT_FILE="/etc/systemd/system/ah-fs-snapshots-daemon.service"
  if [ ! -f "\$UNIT_FILE" ]; then
    echo "ERROR: Snapshot daemon unit not found: \$UNIT_FILE"
    exit 1
  fi

  EXEC_START=\$(sed -n 's/^ExecStart=//p' "\$UNIT_FILE" | head -1)
  if [ -z "\$EXEC_START" ]; then
    echo "ERROR: ExecStart entry missing from \$UNIT_FILE"
    exit 1
  fi

  if [ ! -x "\$EXEC_START" ]; then
    echo "ERROR: ExecStart target is not executable: \$EXEC_START"
    exit 1
  fi
  echo "  -> Unit found with executable ExecStart: \$EXEC_START"
fi

echo ""
echo "[3/3] Running health check..."
echo "  -> Ensuring Nix profile is in PATH..."

# Add Nix profile directories to PATH (needed because install-nix.sh runs in subshell)
if [ -d "$HOME/.nix-profile/bin" ]; then
  export PATH="$HOME/.nix-profile/bin:$PATH"
  echo "  -> Added \$HOME/.nix-profile/bin to PATH"
fi
if [ -d "/nix/var/nix/profiles/default/bin" ]; then
  export PATH="/nix/var/nix/profiles/default/bin:$PATH"
  echo "  -> Added /nix/var/nix/profiles/default/bin to PATH"
fi

echo "  -> Checking 'ah' command availability..."

if ! command -v ah >/dev/null 2>&1; then
  echo "ERROR: 'ah' command not found in PATH"
  echo "  -> PATH is: \$PATH"
  exit 1
fi
echo "  -> 'ah' found at: \$(command -v ah)"

echo "  -> Running 'ah --version'..."
ah --version 2>&1 || echo "  -> 'ah --version' failed (non-fatal)"

echo "  -> Running 'ah health --json'..."
if ! ah health --json 2>&1; then
  echo "ERROR: Health check failed"
  exit 1
fi
echo "  -> Health check passed"

echo ""
echo "=== All tests passed! ==="
echo "Completed at: \$(date -Iseconds)"
SH
}

# ============================================================================
# Non-root user test
# Builds a Docker image with a non-root user (passwordless sudo) and runs the
# install script to verify --extra-conf trusted-users setup, $USER resolution
# in containers, and non-root Nix installation with sudo.
# ============================================================================

NONROOT_IMAGE_NAME="${CONTAINER_PREFIX}nonroot"

# Build the Docker image for non-root testing.
# Uses ubuntu:24.04 with a non-root "testuser" that has passwordless sudo,
# mirroring a typical developer workstation setup.
build_nonroot_image() {
  info "Building non-root test image: $NONROOT_IMAGE_NAME"
  docker build -t "$NONROOT_IMAGE_NAME" - <<'DOCKERFILE'
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends \
    curl git xz-utils ca-certificates sudo \
    && rm -rf /var/lib/apt/lists/*
RUN useradd -m -s /bin/bash testuser \
    && echo "testuser ALL=(ALL) NOPASSWD:ALL" >> /etc/sudoers
USER testuser
WORKDIR /home/testuser
DOCKERFILE
}

# CI mode: run non-root user install test.
# Follows the same structure as run_ci_test() — tmpdir, copy scripts,
# docker run, report results.
run_ci_nonroot_test() {
  info "Starting CI non-root user test"

  build_nonroot_image

  local tmpdir
  tmpdir=$(mktemp -d)
  # Make tmpdir world-readable so the non-root container user can access it
  chmod 755 "$tmpdir"
  info "Using temp dir: $tmpdir"

  # Copy install scripts and the inner test script into tmpdir for mounting
  copy_install_scripts "$tmpdir"
  cp "$SCRIPT_DIR/nonroot-test-inner.sh" "$tmpdir/test.sh"
  chmod +x "$tmpdir/test.sh"
  touch "$tmpdir/test.log"
  # Ensure all files and subdirs are readable by the non-root container user
  chmod -R a+rX "$tmpdir"
  chmod a+rw "$tmpdir/test.log"

  local start_time end_time duration
  start_time=$(date +%s)

  echo "::group::Docker Run (non-root)"
  info "Starting container as non-root user..."

  local container_name="${CONTAINER_PREFIX}ci-nonroot-$(date +%s)"
  local exit_code=0

  if ! docker run --rm \
    --name "$container_name" \
    --env "GITHUB_TOKEN=${GITHUB_TOKEN:-}" \
    --env "STORE_PATH_x86_64_linux=${STORE_PATH_x86_64_linux:-}" \
    --env "STORE_PATH_aarch64_darwin=${STORE_PATH_aarch64_darwin:-}" \
    -v "$tmpdir:/test:rw" \
    "$NONROOT_IMAGE_NAME" \
    /test/test.sh /test/test.log 2>&1; then
    exit_code=1
  fi

  end_time=$(date +%s)
  duration=$((end_time - start_time))

  echo "::endgroup::"

  # Output logs
  echo "::group::Test Logs (non-root)"
  if [ -f "$tmpdir/test.log" ]; then
    cat "$tmpdir/test.log"
  fi
  echo "::endgroup::"

  # Cleanup
  rm -rf "$tmpdir"
  docker rmi "$NONROOT_IMAGE_NAME" 2>/dev/null || true

  if [ "$exit_code" -eq 0 ]; then
    echo "::notice::✓ non-root user test passed (${duration}s)"
    success "non-root user test - ${duration}s"
    return 0
  else
    echo "::error::✗ non-root user test failed (${duration}s)"
    fail "non-root user test - ${duration}s"
    return 1
  fi
}

# ============================================================================
# Podman with systemd init test
# Tests the Nix installation in a container environment using Podman with
# systemd as the init system (PID 1). This verifies compatibility with
# systemd-based container setups commonly used in production environments.
# ============================================================================

PODMAN_SYSTEMD_IMAGE_NAME="${CONTAINER_PREFIX}podman-systemd"

# Build the Podman image for systemd testing.
# Uses fedora:41 as it has good systemd support out of the box.
# The container runs systemd as PID 1 and includes required dependencies.
build_podman_systemd_image() {
  info "Building Podman systemd test image: $PODMAN_SYSTEMD_IMAGE_NAME"
  podman build -t "$PODMAN_SYSTEMD_IMAGE_NAME" - <<'DOCKERFILE'
FROM fedora:41

# Install systemd and required dependencies for Nix installation
RUN dnf install -y --allowerasing \
    systemd \
    systemd-resolved \
    curl \
    git \
    xz \
    ca-certificates \
    sudo \
    procps-ng \
    && dnf clean all \
    && rm -rf /var/cache/dnf

# Mask unnecessary systemd units that cause issues in containers
RUN systemctl mask \
    systemd-remount-fs.service \
    dev-hugepages.mount \
    sys-fs-fuse-connections.mount \
    systemd-logind.service \
    getty.target \
    console-getty.service

# Create test directory
RUN mkdir -p /test

# Set systemd as the entrypoint
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/sbin/init"]
DOCKERFILE
}

# CI mode: run Podman with systemd init test.
# Follows the same structure as run_ci_nonroot_test() — tmpdir, copy scripts,
# podman run with systemd, report results.
run_ci_podman_systemd_test() {
  info "Starting CI Podman systemd test"

  build_podman_systemd_image

  local tmpdir
  tmpdir=$(mktemp -d)
  chmod 755 "$tmpdir"
  info "Using temp dir: $tmpdir"

  # Copy install scripts and the inner test script into tmpdir for mounting
  copy_install_scripts "$tmpdir"
  cp "$SCRIPT_DIR/podman-systemd-test-inner.sh" "$tmpdir/test.sh"
  chmod +x "$tmpdir/test.sh"
  touch "$tmpdir/test.log"
  chmod -R a+rX "$tmpdir"
  chmod a+rw "$tmpdir/test.log"

  local start_time end_time duration
  start_time=$(date +%s)

  echo "::group::Podman Run (systemd)"
  info "Starting container with systemd init..."

  local container_name="${CONTAINER_PREFIX}ci-podman-systemd-$(date +%s)"
  local exit_code=0

  # Start the container with systemd as init (detached)
  # --systemd=always ensures systemd mounts and settings are applied
  # --privileged is required for systemd to function properly in container
  if ! podman run -d \
    --name "$container_name" \
    --systemd=always \
    --privileged \
    --env "GITHUB_TOKEN=${GITHUB_TOKEN:-}" \
    --env "STORE_PATH_x86_64_linux=${STORE_PATH_x86_64_linux:-}" \
    --env "STORE_PATH_aarch64_darwin=${STORE_PATH_aarch64_darwin:-}" \
    -v "$tmpdir:/test:rw" \
    "$PODMAN_SYSTEMD_IMAGE_NAME" 2>&1; then
    error "Failed to start container"
    exit_code=1
  fi

  if [ "$exit_code" -eq 0 ]; then
    # Wait for systemd to be ready (check for systemctl availability)
    info "Waiting for systemd to initialize..."
    local wait_count=0
    while [ "$wait_count" -lt 30 ]; do
      if podman exec "$container_name" systemctl is-system-running --wait 2>/dev/null; then
        info "Systemd is ready"
        break
      fi
      # Also accept "degraded" as ready (some units may fail in container)
      local status
      status=$(podman exec "$container_name" systemctl is-system-running 2>/dev/null || true)
      if [ "$status" = "running" ] || [ "$status" = "degraded" ]; then
        info "Systemd is ready (status: $status)"
        break
      fi
      sleep 1
      wait_count=$((wait_count + 1))
    done

    if [ "$wait_count" -ge 30 ]; then
      warn "Timeout waiting for systemd, proceeding anyway..."
    fi

    # Execute the test script inside the container
    info "Running test script..."
    if ! podman exec "$container_name" /test/test.sh /test/test.log 2>&1; then
      exit_code=1
    fi
  fi

  end_time=$(date +%s)
  duration=$((end_time - start_time))

  echo "::endgroup::"

  # Output logs
  echo "::group::Test Logs (podman-systemd)"
  if [ -f "$tmpdir/test.log" ]; then
    cat "$tmpdir/test.log"
  fi
  echo "::endgroup::"

  # Cleanup - stop and remove container
  podman stop "$container_name" 2>/dev/null || true
  podman rm -f "$container_name" 2>/dev/null || true
  rm -rf "$tmpdir"
  podman rmi "$PODMAN_SYSTEMD_IMAGE_NAME" 2>/dev/null || true

  if [ "$exit_code" -eq 0 ]; then
    echo "::notice::✓ podman systemd test passed (${duration}s)"
    success "podman systemd test - ${duration}s"
    return 0
  else
    echo "::error::✗ podman systemd test failed (${duration}s)"
    fail "podman systemd test - ${duration}s"
    return 1
  fi
}

# ============================================================================
# Package caching - build base images with packages pre-installed
# ============================================================================

generate_pkg_install_script() {
  cat <<'BASH'
  #!/bin/sh

  echo "[cache] Installing native dependencies..."
  if command -v apt-get >/dev/null 2>&1; then
    echo "[cache] -> Using apt-get (Debian/Ubuntu)"
    export DEBIAN_FRONTEND=noninteractive
    apt-get update
    apt-get install -y --no-install-recommends curl git xz-utils ca-certificates
  elif command -v dnf >/dev/null 2>&1; then
    echo "[cache] -> Using dnf (Fedora/RHEL)"
    # Install each missing package individually
    if ! command -v curl >/dev/null 2>&1; then
      echo "[cache] -> Installing curl..."
      dnf install -y --allowerasing curl || true
    fi
    if ! command -v git >/dev/null 2>&1; then
      echo "[cache] -> Installing git..."
      dnf install -y --allowerasing git
    fi
    if ! command -v xz >/dev/null 2>&1; then
      echo "[cache] -> Installing xz..."
      dnf install -y --allowerasing xz
    fi
    dnf install -y --allowerasing ca-certificates || true
    echo "[cache] -> Dependencies installed"
  elif command -v yum >/dev/null 2>&1; then
    echo "[cache] -> Using yum (RHEL/CentOS legacy)"
    yum install -y curl git xz ca-certificates
  elif command -v pacman >/dev/null 2>&1; then
      echo "[cache] -> Using pacman (Arch)"
      # Use -Syu for full system upgrade to avoid partial upgrade conflicts
      # (e.g., libgcc/libstdc++ conflicting with existing gcc-libs)
      pacman -Syu --noconfirm curl git xz ca-certificates-utils
  elif command -v apk >/dev/null 2>&1; then
    echo "[cache] -> Using apk (Alpine)"
    apk add --no-cache curl git xz ca-certificates bash
  elif command -v zypper >/dev/null 2>&1; then
    echo "[cache] -> Using zypper (openSUSE)"
    zypper install -y curl git xz ca-certificates
  elif command -v emerge >/dev/null 2>&1; then
    echo "[cache] -> Using emerge (Gentoo)"
    # Initialize portage tree and profile for stage3
    echo "[cache] -> Initializing portage..."
    emerge-webrsync -q 2>/dev/null || true
    # Set default profile if not set (required for emerge to work)
    if [ ! -L /etc/portage/make.profile ] || [ ! -e /etc/portage/make.profile ]; then
      echo "[cache] -> Setting up portage profile..."
      # Find an amd64 profile dynamically
      local profile_path=""
      # Try to find a default/linux/amd64 profile (most common)
      if [ -d /var/db/repos/gentoo/profiles/default/linux/amd64 ]; then
        # List all subdirectories and pick first one (e.g., 23.0, 17.1, etc.)
        local subdir
        subdir=$(ls /var/db/repos/gentoo/profiles/default/linux/amd64/ 2>/dev/null | head -1)
        if [ -n "$subdir" ] && [ -d "/var/db/repos/gentoo/profiles/default/linux/amd64/$subdir" ]; then
          # Check for desktop or just use the first variant
          if [ -d "/var/db/repos/gentoo/profiles/default/linux/amd64/$subdir/desktop" ]; then
            profile_path="/var/db/repos/gentoo/profiles/default/linux/amd64/$subdir/desktop"
          else
            profile_path="/var/db/repos/gentoo/profiles/default/linux/amd64/$subdir"
          fi
        fi
      fi
      # Fallback: find any amd64 profile
      if [ -z "$profile_path" ]; then
        profile_path=$(find /var/db/repos/gentoo/profiles -path "*amd64*" -type d 2>/dev/null | grep -v "parent" | head -1)
      fi
      if [ -n "$profile_path" ]; then
        rm -f /etc/portage/make.profile 2>/dev/null || true
        ln -s "$profile_path" /etc/portage/make.profile
        echo "[cache] -> Linked profile: $profile_path"
      else
        echo "[cache] WARNING: Could not find a suitable profile"
      fi
    fi
    # Sync to get latest ebuilds
    emerge --sync -q 2>/dev/null || true
    echo "[cache] -> Installing packages..."
    emerge -v --quiet-build y app-shells/bash net-misc/curl dev-vcs/git app-arch/xz-utils || {
      emerge -v app-shells/bash net-misc/curl dev-vcs/git app-arch/xz-utils
    }
  else
    echo "[cache] ERROR: Unknown package manager"
    exit 1
  fi
  echo "[cache] Native dependencies installed"
BASH
}

# Get cache tag for a distro (without building)
get_cache_tag() {
  local distro="$1"
  echo "${CONTAINER_PREFIX}base-$(echo "$distro" | tr ':/' '-')"
}

# Required binaries for each package manager (space-separated list)
declare -A REQUIRED_BINS=(
  ["apt-get"]="bash curl git xz"
  ["dnf"]="bash curl git xz"
  ["yum"]="bash curl git xz"
  ["pacman"]="bash curl git xz"
  ["apk"]="bash curl git xz"
  ["zypper"]="bash curl git xz"
  ["emerge"]="bash curl git xz"
)

# Native package names for required packages per package manager
declare -A NATIVE_PKGS=(
  ["apt-get,curl"]="curl"
  ["apt-get,git"]="git"
  ["apt-get,xz"]="xz-utils"
  ["dnf,curl"]="curl"
  ["dnf,git"]="git"
  ["dnf,xz"]="xz"
  ["yum,curl"]="curl"
  ["yum,git"]="git"
  ["yum,xz"]="xz"
  ["pacman,curl"]="curl"
  ["pacman,git"]="git"
  ["pacman,xz"]="xz"
  ["apk,curl"]="curl"
  ["apk,git"]="git"
  ["apk,xz"]="xz"
  ["zypper,curl"]="curl"
  ["zypper,git"]="git"
  ["zypper,xz"]="xz"
  ["emerge,curl"]="net-misc/curl"
  ["emerge,git"]="dev-vcs/git"
  ["emerge,xz"]="app-arch/xz-utils"
)

# Check if cached image exists and is valid (has all required binaries)
# Runs silently - no output to stdout/stderr
has_cached_image() {
  local distro="$1"
  local cache_tag
  cache_tag=$(get_cache_tag "$distro")
  if ! docker image inspect "$cache_tag" >/dev/null 2>&1; then
    return 1
  fi
  # Detect package manager and verify all required binaries exist
  local check_cmd=""
  for pkg_mgr in "${!REQUIRED_BINS[@]}"; do
    local bins="${REQUIRED_BINS[$pkg_mgr]}"
    # Build check command for this package manager
    check_cmd+="if command -v $pkg_mgr >/dev/null 2>&1; then "
    for bin in $bins; do
      check_cmd+="command -v $bin >/dev/null 2>&1 && "
    done
    check_cmd+="true; fi; "
  done
  # Run verification - suppress all output
  docker run --rm "$cache_tag" /bin/sh -c "$check_cmd" >/dev/null 2>&1
}

# Build cached base image for a distro in background
# Writes result to a status file when complete, logs to provided log_file
build_cache_background() {
  local distro="$1"
  local status_file="$2"
  local log_file="$3"
  local cache_tag
  cache_tag=$(get_cache_tag "$distro")

  # Skip if already exists
  if has_cached_image "$distro"; then
    echo "ready:$cache_tag" >"$status_file"
    return 0
  fi

  # Build cached image
  local tmpdir
  tmpdir=$(mktemp -d)
  generate_pkg_install_script >"$tmpdir/setup.sh"
  chmod +x "$tmpdir/setup.sh"

  # Create container, install packages, commit as new image
  local container_name="${CONTAINER_PREFIX}cache-build-$(echo "$distro" | tr ':/' '-')-$$"

  {
    # Try to start container
    if ! docker run -d --name "$container_name" "$distro" /bin/sh -c "while true; do sleep 1; done" 2>/dev/null; then
      docker run -d --name "$container_name" "$distro" sleep 3600 2>/dev/null || true
    fi

    # Wait for container to be running (max 30 seconds)
    local wait_count=0
    while [ "$wait_count" -lt 30 ]; do
      local state
      state=$(docker inspect -f '{{.State.Status}}' "$container_name" 2>/dev/null || echo "unknown")
      if [ "$state" = "running" ]; then
        break
      fi
      sleep 1
      wait_count=$((wait_count + 1))
    done

    # Copy and run setup script, logging output to the unified log file
    docker cp "$tmpdir/setup.sh" "$container_name:/setup.sh" 2>/dev/null
    echo "=== [CACHE BUILD PHASE] $(date -Iseconds) ==="
    if docker exec "$container_name" /bin/sh /setup.sh 2>&1; then
      docker commit "$container_name" "$cache_tag" 2>/dev/null
      echo "ready:$cache_tag" >"$status_file"
    else
      echo "failed:$distro" >"$status_file"
    fi
  } >>"$log_file" 2>&1

  # Cleanup
  docker rm -f "$container_name" >/dev/null 2>&1 || true
  rm -rf "$tmpdir"
}

# Get or build cached base image for a distro (blocking version for batch mode)
# Returns the image name to use (either cached base or original distro)
get_cached_base_image() {
  local distro="$1"
  local cache_tag
  cache_tag=$(get_cache_tag "$distro")

  # Check if cached image exists and is valid (can run a basic command)
  if docker image inspect "$cache_tag" >/dev/null 2>&1; then
    # Verify the image is not corrupted by running a simple command
    if docker run --rm "$cache_tag" /bin/sh -c "echo 'valid'" >/dev/null 2>&1; then
      echo "$cache_tag"
      return 0
    else
      warn "Cached image $cache_tag exists but is corrupted, rebuilding..." >&2
      # Remove the corrupted image (redirect all output to stderr so it doesn't pollute return value)
      docker rmi "$cache_tag" >&2 || true
    fi
  fi

  # Build cached image
  info "Building package cache for $distro..."
  local tmpdir
  tmpdir=$(mktemp -d)
  generate_pkg_install_script >"$tmpdir/setup.sh"
  chmod +x "$tmpdir/setup.sh"

  # Create container, install packages, commit as new image
  local container_name="${CONTAINER_PREFIX}cache-build-$(date +%s)"
  info "Creating container $container_name from $distro..."
  # Redirect docker output to stderr so it appears in logs (not captured by caller)
  if ! docker run -d --name "$container_name" "$distro" /bin/sh -c "while true; do sleep 1; done" >&2; then
    warn "First run attempt failed, trying fallback..." >&2
    # Fallback: try with sleep
    if ! docker run -d --name "$container_name" "$distro" sleep 3600 >&2; then
      error "Failed to create container from $distro" >&2
      rm -rf "$tmpdir"
      echo "$distro"
      return 1
    fi
  fi
  info "Container created, waiting for it to start..." >&2

  # Wait for container to be running (max 30 seconds)
  local wait_count=0
  while [ "$wait_count" -lt 30 ]; do
    local state
    state=$(docker inspect -f '{{.State.Status}}' "$container_name" 2>/dev/null || echo "unknown")
    if [ "$state" = "running" ]; then
      break
    fi
    sleep 1
    wait_count=$((wait_count + 1))
  done

  # Verify container is actually running
  local final_state
  final_state=$(docker inspect -f '{{.State.Status}}' "$container_name" 2>/dev/null || echo "unknown")
  if [ "$final_state" != "running" ]; then
    error "Container $container_name is not running (state: $final_state)" >&2
    docker logs "$container_name" | tail -10 >&2 || true
    docker rm -f "$container_name" >&2 || true
    rm -rf "$tmpdir"
    echo "$distro"
    return 1
  fi

  # Copy and run setup script
  docker cp "$tmpdir/setup.sh" "$container_name:/setup.sh"
  info "Running setup script in container..." >&2
  if docker exec "$container_name" /bin/sh /setup.sh >&2; then
    docker commit "$container_name" "$cache_tag" >/dev/null
    # Verify the image was actually created (with retry)
    local image_ok=false
    for _ in 1 2 3; do
      if docker image inspect "$cache_tag" >/dev/null 2>&1; then
        info "Cached base image created: $cache_tag" >&2
        image_ok=true
        break
      fi
      sleep 1
    done
    if [ "$image_ok" = "true" ]; then
      echo "$cache_tag"
    else
      warn "docker commit succeeded but image $cache_tag not found!" >&2
      echo "$distro"
    fi
  else
    warn "Failed to build cache for $distro (exit code: $?)" >&2
    # Show the last lines of container logs for debugging
    docker logs "$container_name" | tail -20 >&2 || true
    echo "$distro"
  fi

  # Cleanup (redirect to stderr so it doesn't pollute function return value)
  docker rm -f "$container_name" >&2 || true
  rm -rf "$tmpdir"
}

# ============================================================================
# Watch mode with integrated cache building
# ============================================================================

# Watch mode that builds caches in parallel with TUI updates
# Starts testing immediately for distros with ready cache while others are still building
watch_mode_with_cache() {
  local distros=("$@")
  local -A cache_status_files
  local -A cache_pids
  local -A final_images
  local -A container_names
  local -A tmpdirs
  local -A statuses
  local -A tail_pids
  local -A log_paths
  local -A test_started
  local cache_tmpdir
  local timestamp
  timestamp=$(date +%s)
  cache_tmpdir=$(mktemp -d)

  # Cleanup any stale containers from previous runs
  cleanup_all_containers

  # Create log directories for all distros and print log paths
  info "Log files for live monitoring:"
  for distro in "${distros[@]}"; do
    local tmpdir
    tmpdir=$(mktemp -d)
    tmpdirs[$distro]=$tmpdir
    log_paths[$distro]="$tmpdir/test.log"
    touch "$tmpdir/test.log"
    # Copy install scripts for this distro's tmpdir
    copy_install_scripts "$tmpdir"
    echo "  $distro: $tmpdir/test.log"
  done
  echo ""

  # Start cache building in background for each distro that needs it
  info "Starting cache building in background..."
  for distro in "${distros[@]}"; do
    local status_file="$cache_tmpdir/$(echo "$distro" | tr ':/' '_').status"
    cache_status_files[$distro]="$status_file"
    test_started[$distro]="0"

    # Start tail -f on the log file immediately (covers both cache and test phases)
    tail -f "${log_paths[$distro]}" >"${tmpdirs[$distro]}/tail.out" 2>&1 &
    tail_pids[$distro]=$!

    if has_cached_image "$distro"; then
      # Cache already exists and is valid - mark ready immediately
      local existing_tag
      existing_tag=$(get_cache_tag "$distro")
      echo "ready:$existing_tag" >"$status_file"
      final_images[$distro]="$existing_tag"
      echo "=== [CACHE PHASE SKIPPED - Using existing cache] ===" >>"${log_paths[$distro]}"
    else
      # Check if image exists but is invalid (missing bash)
      local cache_tag
      cache_tag=$(get_cache_tag "$distro")
      if docker image inspect "$cache_tag" >/dev/null 2>&1; then
        echo "=== [CACHE PHASE - Rebuilding invalid cache (missing bash)] ===" >>"${log_paths[$distro]}"
        docker rmi -f "$cache_tag" >/dev/null 2>&1 || true
      fi
      # Start background cache build with unified logging
      echo "building:preparing native package cache" >"$status_file"
      build_cache_background "$distro" "$status_file" "${log_paths[$distro]}" &
      cache_pids[$distro]=$!
      final_images[$distro]="" # Will be set when cache is ready
    fi
  done

  # Initialize statuses - either "preparing cache" or "starting" (if cache ready)
  for distro in "${distros[@]}"; do
    if [ -n "${final_images[$distro]}" ]; then
      statuses[$distro]="starting"
    else
      statuses[$distro]="preparing native package cache"
    fi
  done

  # Print initial status
  print_status "${distros[@]}" "first"

  # Combined monitoring loop: handles both cache building and test execution
  local all_done=0
  local delay=0
  local cache_check_counter=0
  while [ "$all_done" -eq 0 ]; do
    sleep 1
    all_done=1
    local status_changed=0

    for distro in "${distros[@]}"; do
      local current_status="${statuses[$distro]}"

      # Phase 1: Cache building (if not ready yet)
      if [ -z "${final_images[$distro]}" ]; then
        local status_file="${cache_status_files[$distro]}"

        # Check if status file has been updated
        if [ -f "$status_file" ]; then
          local status_line
          status_line=$(head -1 "$status_file" 2>/dev/null || echo "")
          local state
          state=$(echo "$status_line" | cut -d: -f1)
          local value
          value=$(echo "$status_line" | cut -d: -f2-)

          case "$state" in
          ready)
            final_images[$distro]="$value"
            statuses[$distro]="starting" # Ready to start test
            ;;
          failed)
            final_images[$distro]="$distro"
            statuses[$distro]="starting" # Fallback to original
            ;;
          building)
            all_done=0
            statuses[$distro]="$value"
            ;;
          esac
        else
          all_done=0
        fi

        # Check if background process is still running (for "preparing" animation)
        if [ -n "${cache_pids[$distro]:-}" ]; then
          if ! kill -0 "${cache_pids[$distro]}" 2>/dev/null; then
            wait "${cache_pids[$distro]}" 2>/dev/null || true
            unset 'cache_pids[$distro]'
          else
            all_done=0
            # Add spinner effect every 3 seconds
            cache_check_counter=$((cache_check_counter + 1))
            if [ $((cache_check_counter % 3)) -eq 0 ]; then
              if [[ "$current_status" == *"..." ]]; then
                statuses[$distro]="preparing native package cache"
              else
                statuses[$distro]="preparing native package cache..."
              fi
            fi
          fi
        fi

        if [ "${statuses[$distro]}" != "$current_status" ]; then
          status_changed=1
        fi
        continue # Still in cache phase, move to next distro
      fi

      # Phase 2: Test execution
      # If cache is ready but test not started yet, start it now
      if [ "${test_started[$distro]}" = "0" ]; then
        all_done=0
        test_started[$distro]="1"

        # Use existing tmpdir and log file (created at startup)
        local tmpdir="${tmpdirs[$distro]}"

        # Add separator in log between cache and test phases
        echo "" >>"${log_paths[$distro]}"
        echo "=== [TEST EXECUTION PHASE] $(date -Iseconds) ===" >>"${log_paths[$distro]}"

        # Generate test script with mounted log path (/test is mounted to tmpdir)
        generate_test_script "/test/test.log" >"$tmpdir/test.sh"
        chmod +x "$tmpdir/test.sh"

        # Create unique container name
        local container_name="${CONTAINER_PREFIX}$(echo "$distro" | tr ':/' '-')-${timestamp}-${delay}"
        container_names[$distro]="$container_name"

        # Stagger starts
        if [ "$delay" -gt 0 ]; then
          sleep 0.5
        fi
        delay=$((delay + 1))

        # Note: tail -f is already running from cache phase, no need to start again

        # Start container with the cached (or original) image
        local image_to_use="${final_images[$distro]}"
        if ! docker run -d \
          --name "$container_name" \
          --env "GITHUB_TOKEN=${GITHUB_TOKEN:-}" \
          --env "STORE_PATH_x86_64_linux=${STORE_PATH_x86_64_linux:-}" \
          --env "STORE_PATH_aarch64_darwin=${STORE_PATH_aarch64_darwin:-}" \
          -v "$tmpdir:/test:rw" \
          "$image_to_use" \
          /test/test.sh >"$tmpdir/docker-run.log" 2>&1; then
          statuses[$distro]="failed (start)"
          echo "Container failed to start - see $tmpdir/docker-run.log" >>"${log_paths[$distro]}"
          cat "$tmpdir/docker-run.log" >>"${log_paths[$distro]}" 2>/dev/null || true
          status_changed=1
        fi
        continue # Just started, check status next iteration
      fi

      # Skip if already terminal
      if [ "$current_status" = "passed" ] || [ "$current_status" = "failed" ] || [ "$current_status" = "failed (start)" ]; then
        continue
      fi

      # Test is running - monitor container status
      all_done=0
      local container_name="${container_names[$distro]}"
      local tmpdir="${tmpdirs[$distro]}"

      local state
      state=$(docker inspect -f '{{.State.Status}}' "$container_name" 2>/dev/null || echo "unknown")
      local exit_code
      exit_code=$(docker inspect -f '{{.State.ExitCode}}' "$container_name" 2>/dev/null || echo "-1")

      case "$state" in
      running)
        # Try to get progress from logs
        local last_line
        last_line=$(docker logs "$container_name" 2>&1 | tail -1 | head -c50 || true)
        case "$last_line" in
        *"Installing Nix..."*)
          statuses[$distro]="installing nix"
          ;;
        *"Installing Agent Harbor..."*)
          statuses[$distro]="installing ah"
          ;;
        *"health check..."*)
          statuses[$distro]="health check"
          ;;
        *"apt-get"* | *"dnf"* | *"pacman"*)
          statuses[$distro]="installing deps"
          ;;
        *)
          statuses[$distro]="running"
          ;;
        esac
        ;;
      exited | dead)
        if [ "$exit_code" -eq 0 ]; then
          statuses[$distro]="passed"
        else
          statuses[$distro]="failed"
        fi
        ;;
      *)
        statuses[$distro]="starting"
        ;;
      esac

      if [ "${statuses[$distro]}" != "$current_status" ]; then
        status_changed=1
      fi
    done

    # Redraw if changed
    if [ "$status_changed" -eq 1 ]; then
      print_status "${distros[@]}"
    fi
  done

  # Final print
  print_status "${distros[@]}"

  # Count failures
  local failed=0
  for distro in "${distros[@]}"; do
    if [ "${statuses[$distro]}" = "failed" ] || [ "${statuses[$distro]}" = "failed (start)" ]; then
      failed=$((failed + 1))
    fi
  done

  info "Results: $((${#distros[@]} - failed)) passed, $failed failed"

  # Kill tail processes, cleanup containers
  for distro in "${distros[@]}"; do
    local container_name="${container_names[$distro]}"

    if [ -n "${tail_pids[$distro]:-}" ]; then
      kill "${tail_pids[$distro]}" 2>/dev/null || true
      wait "${tail_pids[$distro]}" 2>/dev/null || true
    fi

    docker rm -f "$container_name" >/dev/null 2>&1 || true
  done

  # Show logs for failed tests
  if [ "$failed" -gt 0 ]; then
    for distro in "${distros[@]}"; do
      if [ "${statuses[$distro]}" = "failed" ] || [ "${statuses[$distro]}" = "failed (start)" ]; then
        echo ""
        warn "=== Logs for $distro ==="
        if [ -f "${tmpdirs[$distro]}/test.log" ]; then
          cat "${tmpdirs[$distro]}/test.log"
        else
          echo "No logs available"
        fi
      fi
    done

    if [ -z "${KEEP_LOGS:-}" ]; then
      for distro in "${distros[@]}"; do
        rm -rf "${tmpdirs[$distro]}"
      done
    fi

    rm -rf "$cache_tmpdir"
    return 1
  fi

  # All passed - show log locations then cleanup
  for distro in "${distros[@]}"; do
    info "Logs for $distro: ${tmpdirs[$distro]}/test.log"
  done

  if [ -z "${KEEP_LOGS:-}" ]; then
    for distro in "${distros[@]}"; do
      rm -rf "${tmpdirs[$distro]}"
    done
  fi

  rm -rf "$cache_tmpdir"
}

# ============================================================================
# Watch mode - uses named containers for better control
# ============================================================================

watch_mode() {
  local distros=("$@")
  local -A container_names
  local -A tmpdirs
  local -A statuses
  local -A tail_pids
  local -A log_paths

  # Cleanup any stale containers from previous runs
  cleanup_all_containers

  # Initialize all statuses
  for distro in "${distros[@]}"; do
    statuses[$distro]="starting"
  done

  # Print initial status (first call doesn't use ANSI escapes)
  print_status "${distros[@]}" "first"

  # Start all containers in detached mode with staggered delay
  local delay=0
  local timestamp=$(date +%s)
  for distro in "${distros[@]}"; do
    local tmpdir
    tmpdir=$(mktemp -d)
    tmpdirs[$distro]=$tmpdir
    log_paths[$distro]="$tmpdir/test.log"

    # Copy install scripts for this distro's tmpdir
    copy_install_scripts "$tmpdir"

    # Generate test script with mounted log path (/test is mounted to tmpdir)
    generate_test_script "/test/test.log" >"$tmpdir/test.sh"
    chmod +x "$tmpdir/test.sh"

    # Create unique container name
    local container_name="${CONTAINER_PREFIX}$(echo "$distro" | tr ':/' '-')-${timestamp}-${delay}"
    container_names[$distro]="$container_name"

    # Stagger starts to avoid Docker concurrency issues
    if [ "$delay" -gt 0 ]; then
      sleep 0.5
    fi
    delay=$((delay + 1))

    # Create log file for tail -f
    touch "$tmpdir/test.log"

    # Start tail -f in background (redirect to separate files per distro to avoid interleaving)
    tail -f "$tmpdir/test.log" >"$tmpdir/tail.out" 2>&1 &
    tail_pids[$distro]=$!

    # Start container with tmpdir mounted at /test
    if ! docker run -d \
      --name "$container_name" \
      --env "GITHUB_TOKEN=${GITHUB_TOKEN:-}" \
      -v "$tmpdir:/test:rw" \
      "$distro" \
      /test/test.sh >"$tmpdir/docker-run.log" 2>&1; then
      statuses[$distro]="failed (start)"
      # Log the failure
      echo "Container failed to start - see $tmpdir/docker-run.log" >>"$tmpdir/test.log"
      cat "$tmpdir/docker-run.log" >>"$tmpdir/test.log" 2>/dev/null || true
      # Kill the tail process for this distro
      kill "${tail_pids[$distro]}" 2>/dev/null || true
    fi
  done

  # Monitor loop - check container status via docker inspect
  local all_done=0
  while [ "$all_done" -eq 0 ]; do
    sleep 1
    all_done=1
    local status_changed=0

    for distro in "${distros[@]}"; do
      local container_name="${container_names[$distro]}"
      local tmpdir="${tmpdirs[$distro]}"
      local current_status="${statuses[$distro]}"

      # Skip if already terminal
      if [ "$current_status" = "passed" ] || [ "$current_status" = "failed" ] || [ "$current_status" = "failed (start)" ]; then
        continue
      fi

      # Get container state
      local state
      state=$(docker inspect -f '{{.State.Status}}' "$container_name" 2>/dev/null || echo "unknown")
      local exit_code
      exit_code=$(docker inspect -f '{{.State.ExitCode}}' "$container_name" 2>/dev/null || echo "-1")

      case "$state" in
      running)
        all_done=0
        # Try to get progress from logs
        local last_line
        last_line=$(docker logs "$container_name" 2>&1 | tail -1 | head -c50 || true)
        case "$last_line" in
        *"Installing Nix..."*)
          statuses[$distro]="installing nix"
          ;;
        *"Installing Agent Harbor..."*)
          statuses[$distro]="installing ah"
          ;;
        *"health check..."*)
          statuses[$distro]="health check"
          ;;
        *"apt-get"* | *"dnf"* | *"pacman"*)
          statuses[$distro]="installing deps"
          ;;
        *)
          statuses[$distro]="running"
          ;;
        esac
        ;;
      exited | dead)
        if [ "$exit_code" -eq 0 ]; then
          statuses[$distro]="passed"
        else
          statuses[$distro]="failed"
        fi
        ;;
      *)
        # Still creating or other transient state
        all_done=0
        statuses[$distro]="starting"
        ;;
      esac

      if [ "${statuses[$distro]}" != "$current_status" ]; then
        status_changed=1
      fi
    done

    # Redraw if changed
    if [ "$status_changed" -eq 1 ]; then
      print_status "${distros[@]}"
    fi
  done

  # Final print (no blank line for compactness)
  print_status "${distros[@]}"

  # Count failures
  local failed=0
  for distro in "${distros[@]}"; do
    if [ "${statuses[$distro]}" = "failed" ] || [ "${statuses[$distro]}" = "failed (start)" ]; then
      failed=$((failed + 1))
    fi
  done

  info "Results: $((${#distros[@]} - failed)) passed, $failed failed"

  # Kill tail processes, cleanup containers
  for distro in "${distros[@]}"; do
    local container_name="${container_names[$distro]}"

    # Kill tail -f process for this distro
    if [ -n "${tail_pids[$distro]:-}" ]; then
      kill "${tail_pids[$distro]}" 2>/dev/null || true
      wait "${tail_pids[$distro]}" 2>/dev/null || true
    fi

    # Stop and remove container
    docker rm -f "$container_name" >/dev/null 2>&1 || true
  done

  # Show logs for failed tests
  if [ "$failed" -gt 0 ]; then
    for distro in "${distros[@]}"; do
      if [ "${statuses[$distro]}" = "failed" ] || [ "${statuses[$distro]}" = "failed (start)" ]; then
        echo ""
        warn "=== Logs for $distro ==="
        if [ -f "${tmpdirs[$distro]}/test.log" ]; then
          cat "${tmpdirs[$distro]}/test.log"
        else
          echo "No logs available"
        fi
      fi
    done

    # Cleanup temp dirs on failure (unless KEEP_LOGS is set)
    if [ -z "${KEEP_LOGS:-}" ]; then
      for distro in "${distros[@]}"; do
        rm -rf "${tmpdirs[$distro]}"
      done
    fi
    return 1
  fi

  # All passed - show log locations then cleanup
  for distro in "${distros[@]}"; do
    info "Logs for $distro: ${tmpdirs[$distro]}/test.log"
  done

  # Cleanup temp dirs on success (unless KEEP_LOGS is set)
  if [ -z "${KEEP_LOGS:-}" ]; then
    for distro in "${distros[@]}"; do
      rm -rf "${tmpdirs[$distro]}"
    done
  fi
}

print_status() {
  local -a distros
  local first_call=""

  # Check if last argument is "first"
  if [ "${!#}" = "first" ]; then
    first_call="1"
    # Get all but last argument
    if [ $# -gt 1 ]; then
      distros=("${@:1:$#-1}")
    fi
  else
    distros=("$@")
  fi

  if [ -z "$first_call" ]; then
    # Move up to redraw: header line + distro lines
    local total_lines=$((${#distros[@]} + 1))
    printf "\r\033[%sA" "$total_lines" 2>/dev/null || true
  fi

  # Redraw header with updated timestamp
  printf "\r\033[KWatch mode: ${#distros[@]} test(s) | $(date '+%H:%M:%S')\n"

  for distro in "${distros[@]}"; do
    local status="${statuses[$distro]:-starting}"
    local log_path="${log_paths[$distro]:-}"
    # Sanitize
    status=$(echo "$status" | tr -d '\n\r' | head -c30)

    printf "\r\033[K"
    if [ "$status" = "passed" ]; then
      printf "  %-35s 🟢 PASSED\n" "$distro"
    elif [ "$status" = "failed" ] || [ "$status" = "failed (start)" ]; then
      if [ -n "$log_path" ] && [ -f "$log_path" ]; then
        printf "  %-35s 🔴 FAILED  (log: %s)\n" "$distro" "$log_path"
      else
        printf "  %-35s 🔴 FAILED\n" "$distro"
      fi
    else
      printf "  %-35s 🟡 %s\n" "$distro" "$status"
    fi
  done
}

# ============================================================================
# Batch mode (sequential)
# ============================================================================

batch_mode() {
  local distros=("$@")
  local passed=0 failed=0
  local results=()

  info "Testing ${#distros[@]} distributions sequentially..."
  echo ""

  for distro in "${distros[@]}"; do
    info "Testing $distro..."

    local tmpdir
    tmpdir=$(mktemp -d)

    # Copy install scripts for this distro's tmpdir
    copy_install_scripts "$tmpdir"

    # Generate test script with mounted log path (/test is mounted to tmpdir)
    generate_test_script "/test/test.log" >"$tmpdir/test.sh"
    chmod +x "$tmpdir/test.sh"
    touch "$tmpdir/test.log"

    local start_time end_time duration
    start_time=$(date +%s)

    if docker run --rm -i \
      --env "GITHUB_TOKEN=${GITHUB_TOKEN:-}" \
      --env "STORE_PATH_x86_64_linux=${STORE_PATH_x86_64_linux:-}" \
      --env "STORE_PATH_aarch64_darwin=${STORE_PATH_aarch64_darwin:-}" \
      -v "$tmpdir:/test:rw" \
      "$distro" \
      /test/test.sh 2>&1 | tee "$tmpdir/output.log"; then

      end_time=$(date +%s)
      duration=$((end_time - start_time))
      success "$distro - ${duration}s"
      ((passed++)) || true
      results+=("✓ $distro")
    else
      end_time=$(date +%s)
      duration=$((end_time - start_time))
      fail "$distro - ${duration}s (log: $tmpdir/test.log)"
      ((failed++)) || true
      results+=("✗ $distro")
    fi

    rm -rf "$tmpdir"
    echo ""
  done

  info "======================"
  info "Test Summary"
  info "======================"
  for result in "${results[@]}"; do
    echo "  $result"
  done
  echo ""
  info "Passed: $passed, Failed: $failed"

  [ "$failed" -eq 0 ] || return 1
}

# ============================================================================
# Main
# ============================================================================

main() {
  local distros_to_test=()
  local mode="batch"
  local cache_packages=""
  local single_distro=""

  # Parse arguments
  if [ "$#" -eq 0 ] || [ "$1" = "--help" ] || [ "$1" = "-h" ]; then
    echo "Docker-based Nix package installation testing"
    echo ""
    echo "Usage: $0 [options] [distro1 distro2 ...]"
    echo ""
    echo "Options:"
    echo "  --watch           Run in watch mode with real-time status updates"
    echo "  --ci              Run in CI mode (non-interactive, plain output, single distro)"
    echo "  --ci-nonroot      Run non-root user install test in CI mode (Docker, ubuntu:24.04)"
    echo "  --ci-podman-systemd  Run Podman with systemd init test in CI mode"
    echo "  --ci-matrix       Output distros as JSON matrix for GitHub Actions"
    echo "  --cache-packages  Cache system packages in base images (speeds up subsequent runs)"
    echo "  --build-cache     Build cache images only, don't run tests (for CI)"
    echo "  --test-native-option  Test that native install option uses BUILD_PR_URL"
    echo "  --clean-all       Remove ALL cached base images (DANGER: loses Gentoo cache!)"
    echo "  --clean-tests     Remove test containers only (keeps cached base images)"
    echo "  --keep-logs       Preserve log directories after test completion"
    echo "  --help, -h        Show this help message"
    echo ""
    echo "Environment Variables:"
    echo "  GITHUB_TOKEN      GitHub token for API access (optional)"
    echo "  STORE_PATH_x86_64_linux    Override Nix store path for x86_64-linux"
    echo "  STORE_PATH_aarch64_darwin  Override Nix store path for aarch64-darwin"
    echo ""
    echo "Commands:"
    echo "  all        Test all default distros (${#DEFAULT_TEST_DISTROS[@]} total)"
    echo "  list       List available distros"
    echo ""
    echo "Examples:"
    echo "  # Interactive modes"
    echo "  GITHUB_TOKEN=\$(gh auth token) $0 all"
    echo "  $0 --watch ubuntu:24.04 debian:12"
    echo "  $0 --watch --cache-packages all      # Parallel cache build + test in watch mode"
    echo ""
    echo "  # CI/GitHub Actions modes"
    echo "  $0 --ci ubuntu:24.04                 # Single distro, non-interactive"
    echo "  $0 --ci-nonroot                      # Non-root user test (CI)"
    echo "  $0 --ci-podman-systemd               # Podman with systemd init (CI)"
    echo "  $0 --ci --cache-packages fedora:41 # CI mode with cache"
    echo "  $0 --ci-matrix all                   # Output JSON matrix for GHA"
    echo ""
    echo "  # Testing with custom store paths"
    echo "  STORE_PATH_x86_64_linux=/nix/store/... $0 --ci ubuntu:24.04"
    echo ""
    echo "  # Maintenance"
    echo "  $0 --clean-tests --watch all         # Clean test containers, keep gentoo cache"
    echo "  $0 --clean-all --watch fedora:41     # Force fresh install (removes ALL caches)"
    echo "  $0 --keep-logs --watch alpine:3.20   # Keep logs for debugging"
    echo "  $0 ubuntu:24.04 fedora:41"
    exit 0
  fi

  # Parse flags
  while [ "$#" -gt 0 ]; do
    case "$1" in
    --watch)
      mode="watch"
      shift
      ;;
    --ci)
      ci_mode="1"
      mode="ci"
      shift
      ;;
    --ci-nonroot)
      ci_mode="1"
      mode="ci-nonroot"
      shift
      ;;
    --ci-podman-systemd)
      ci_mode="1"
      mode="ci-podman-systemd"
      shift
      ;;
    --ci-matrix)
      mode="ci-matrix"
      shift
      ;;
    --cache-packages)
      cache_packages="1"
      shift
      ;;
    --build-cache)
      mode="build-cache"
      shift
      ;;
    --test-native-option)
      mode="test-native-option"
      shift
      ;;
    --clean-all)
      cleanup_cached_images
      shift
      ;;
    --clean-tests)
      cleanup_all_containers
      shift
      ;;
    --keep-logs)
      export KEEP_LOGS=1
      shift
      ;;
    all)
      distros_to_test=("${DEFAULT_TEST_DISTROS[@]}")
      shift
      break
      ;;
    list)
      echo "Default distributions (${#DEFAULT_TEST_DISTROS[@]} total):"
      for d in "${DEFAULT_TEST_DISTROS[@]}"; do
        echo "  - $d"
      done
      exit 0
      ;;
    -*)
      error "Unknown option: $1"
      exit 1
      ;;
    *)
      # Collect remaining args as distros
      distros_to_test+=("$1")
      shift
      ;;
    esac
  done

  # Handle ci-nonroot mode (self-contained, no distro args needed)
  if [ "$mode" = "ci-nonroot" ]; then
    if ! command -v docker >/dev/null 2>&1; then
      die "Docker is required but not installed"
    fi
    info "Mode: ci-nonroot"
    if [ -n "${GITHUB_TOKEN:-}" ]; then info "GitHub token: provided"; else info "GitHub token: not provided"; fi
    echo ""
    run_ci_nonroot_test
    exit $?
  fi

  # Handle ci-podman-systemd mode (self-contained, no distro args needed)
  if [ "$mode" = "ci-podman-systemd" ]; then
    if ! command -v podman >/dev/null 2>&1; then
      die "Podman is required but not installed"
    fi
    info "Mode: ci-podman-systemd"
    if [ -n "${GITHUB_TOKEN:-}" ]; then info "GitHub token: provided"; else info "GitHub token: not provided"; fi
    echo ""
    run_ci_podman_systemd_test
    exit $?
  fi

  # Handle CI matrix mode (output JSON and exit)
  if [ "$mode" = "ci-matrix" ]; then
    # Default to all if no distros specified
    if [ ${#distros_to_test[@]} -eq 0 ]; then
      distros_to_test=("${DEFAULT_TEST_DISTROS[@]}")
    fi
    output_ci_matrix "${distros_to_test[@]}"
    exit 0
  fi

  # Handle native option test mode (no Docker needed)
  if [ "$mode" = "test-native-option" ]; then
    test_native_option_availability
    exit $?
  fi

  # CI mode requires exactly one distro
  if [ "$mode" = "ci" ]; then
    if [ ${#distros_to_test[@]} -ne 1 ]; then
      die "CI mode requires exactly one distro (got ${#distros_to_test[@]}: ${distros_to_test[*]})"
    fi
    single_distro="${distros_to_test[0]}"
  fi

  # Default to all if no distros specified (for batch and watch modes)
  if [ ${#distros_to_test[@]} -eq 0 ] && [ "$mode" != "ci" ]; then
    distros_to_test=("${DEFAULT_TEST_DISTROS[@]}")
  fi

  # Check prerequisites
  if ! command -v docker >/dev/null 2>&1; then
    die "Docker is required but not installed"
  fi

  info "Mode: $mode"
  if [ "$mode" = "ci" ]; then
    info "Distro: $single_distro"
  else
    info "Testing: ${distros_to_test[*]}"
  fi
  if [ -n "${cache_packages:-}" ]; then info "Package caching enabled"; fi
  if [ -n "${GITHUB_TOKEN:-}" ]; then info "GitHub token: provided"; else info "GitHub token: not provided"; fi
  echo ""

  # Run in appropriate mode
  case "$mode" in
  ci)
    run_ci_test "$single_distro" "$cache_packages"
    ;;
  watch)
    if [ -n "$cache_packages" ]; then
      watch_mode_with_cache "${distros_to_test[@]}"
    else
      watch_mode "${distros_to_test[@]}"
    fi
    ;;
  batch)
    # Batch mode - build cache sequentially if requested
    local -a effective_distros=()
    if [ -n "$cache_packages" ]; then
      for distro in "${distros_to_test[@]}"; do
        local cached_img
        cached_img=$(get_cached_base_image "$distro")
        effective_distros+=("$cached_img")
      done
    else
      effective_distros=("${distros_to_test[@]}")
    fi
    batch_mode "${effective_distros[@]}"
    ;;
  build-cache)
    # Build cache images only (no test execution)
    build_cache_only "${distros_to_test[@]}"
    ;;
  esac
}

# ============================================================================
# Native option availability E2E test
# ============================================================================

# Test that the bundled install script uses BUILD_PR_URL for PR detection.
# This verifies that main/release builds (with commit SHA but no PR URL)
# still allow native installation, while PR builds show the warning.
#
# The test generates real install scripts using bundle-install-script.sh
# and verifies the embedded logic is correct.
test_native_option_availability() {
  local bundle_script="${PROJECT_ROOT}/scripts/bundle-install-script.sh"
  local test_output_dir
  test_output_dir=$(mktemp -d "${TMPDIR:-/tmp}/ah-native-option-test.XXXXXX")
  local tests_passed=0
  local tests_failed=0

  info "Testing native install option availability..."
  info "Test output dir: ${test_output_dir}"

  if [[ ! -f "${bundle_script}" ]]; then
    error "Missing bundle script: ${bundle_script}"
    rm -rf "${test_output_dir}"
    return 1
  fi

  # Helper: Generate a bundled install script with specific environment
  _generate_install_script() {
    local output_dir="$1"
    local git_pr_url="$2"
    local git_commit_sha="$3"

    mkdir -p "${output_dir}"
    GIT_PR_URL="${git_pr_url}" \
    GIT_COMMIT_SHA="${git_commit_sha}" \
      "${bundle_script}" "${output_dir}" >/dev/null 2>&1
  }

  # Test 1: PR detection uses BUILD_PR_URL variable
  local test_name="PR detection uses BUILD_PR_URL variable"
  local output_dir="${test_output_dir}/test1"
  _generate_install_script "${output_dir}" "" "abc123"
  local install_script="${output_dir}/install.sh"

  if [[ -f "${install_script}" ]] && \
     grep -q 'if \[\[ -n "\${BUILD_PR_URL:-}" \]\]; then' "${install_script}"; then
    success "${test_name}"
    tests_passed=$((tests_passed + 1))
  else
    fail "${test_name}: PR detection should use BUILD_PR_URL"
    if [[ -f "${install_script}" ]]; then
      echo "  Found in script:" >&2
      grep -n "is_pr_build" "${install_script}" 2>/dev/null | head -5 >&2 || true
    fi
    tests_failed=$((tests_failed + 1))
  fi

  # Test 2: BUILD_PR_URL is correctly embedded for PR builds
  test_name="PR URL is embedded in PR builds"
  local pr_url="https://github.com/org/repo/pull/123"
  output_dir="${test_output_dir}/test2"
  _generate_install_script "${output_dir}" "${pr_url}" "abc123"
  install_script="${output_dir}/install.sh"

  if [[ -f "${install_script}" ]] && \
     grep -q "BUILD_PR_URL=\"${pr_url}\"" "${install_script}"; then
    success "${test_name}"
    tests_passed=$((tests_passed + 1))
  else
    fail "${test_name}: BUILD_PR_URL not correctly embedded"
    tests_failed=$((tests_failed + 1))
  fi

  # Test 3: BUILD_PR_URL is empty for main/release builds
  test_name="PR URL is empty in main/release builds"
  output_dir="${test_output_dir}/test3"
  _generate_install_script "${output_dir}" "" "abc123"
  install_script="${output_dir}/install.sh"

  if [[ -f "${install_script}" ]] && \
     grep -q 'BUILD_PR_URL=""' "${install_script}"; then
    success "${test_name}"
    tests_passed=$((tests_passed + 1))
  else
    fail "${test_name}: BUILD_PR_URL should be empty for main builds"
    tests_failed=$((tests_failed + 1))
  fi

  # Test 4: Commit SHA presence does not trigger PR mode
  test_name="Commit SHA presence does not trigger PR mode"
  output_dir="${test_output_dir}/test4"
  _generate_install_script "${output_dir}" "" "deadbeef1234"
  install_script="${output_dir}/install.sh"

  if [[ -f "${install_script}" ]] && \
     grep -q 'BUILD_COMMIT_SHA="deadbeef1234"' "${install_script}" && \
     ! grep -q 'if \[\[ -n "\${BUILD_COMMIT_SHA:-}" \]\].*is_pr_build' "${install_script}"; then
    success "${test_name}"
    tests_passed=$((tests_passed + 1))
  else
    fail "${test_name}: Commit SHA should not trigger PR mode"
    tests_failed=$((tests_failed + 1))
  fi

  # Cleanup
  rm -rf "${test_output_dir}"

  # Summary
  echo ""
  info "Native option test summary: ${tests_passed} passed, ${tests_failed} failed"

  if [[ ${tests_failed} -gt 0 ]]; then
    return 1
  fi
  return 0
}

# Build cache images only (for CI pre-build step)
# Usage: build_cache_only <distro1> [distro2 ...]
build_cache_only() {
  local distros=("$@")
  local built=0 failed=0

  info "Building package cache for ${#distros[@]} distribution(s)..."

  for distro in "${distros[@]}"; do
    info "Building cache for $distro..."
    local cache_tag
    cache_tag=$(get_cached_base_image "$distro")

    if [ -n "$cache_tag" ]; then
      # Retry inspect a few times in case of race condition
      local inspect_ok=false
      for _ in 1 2 3; do
        if docker image inspect "$cache_tag" >/dev/null 2>&1; then
          inspect_ok=true
          break
        fi
        sleep 1
      done
      if [ "$inspect_ok" = "true" ]; then
        success "Cache ready for $distro: $cache_tag"
        ((built++)) || true
      else
        fail "Failed to verify cache for $distro (tag: $cache_tag)"
        docker images | grep ah-test-base >&2 || true
        ((failed++)) || true
      fi
    else
      fail "Failed to get cache tag for $distro (empty result)"
      ((failed++)) || true
    fi
  done

  info "Cache build complete: $built succeeded, $failed failed"
  [ "$failed" -eq 0 ] || return 1
}

# Run main if executed directly
if [ "${BASH_SOURCE[0]}" = "${0}" ]; then
  main "$@"
fi
