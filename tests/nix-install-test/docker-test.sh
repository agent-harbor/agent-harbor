#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Docker-based Nix package installation testing across multiple Linux distributions
# v5 with command-based CLI, per-mode Dockerfile directories, and watch mode
#
# Supports three test modes, each with its own Dockerfile directory:
#   - docker-root:    Standard root user test (dockerfiles/docker-root/)
#   - docker-nonroot: Non-root user test with sudo (dockerfiles/docker-nonroot/)
#   - podman-systemd: Systemd init test with Podman (dockerfiles/podman-systemd/)
#
# Distros are discovered from Dockerfiles in the mode-specific subdirectory.
# Each Dockerfile contains the FROM directive and pre-installs native dependencies.
#
# Usage:
#   ./docker-test.sh run [distros...]              # Sequential batch mode (docker-root)
#   ./docker-test.sh watch [distros...]            # Watch mode with live updates
#   ./docker-test.sh ci --mode=MODE <distro>       # CI mode with specific mode
#   ./docker-test.sh matrix [--max=N] [distros...] # Output JSON matrix for GHA
#   ./docker-test.sh build [distros...]            # Build images only
#   ./docker-test.sh list                          # List available distros
#   ./docker-test.sh clean [--all|--images]        # Clean containers/images
#
# Examples:
#   GITHUB_TOKEN=$(gh auth token) ./docker-test.sh run
#   ./docker-test.sh watch ubuntu-24.04 debian-12
#   ./docker-test.sh ci --mode=docker-nonroot ubuntu-24.04

set -euo pipefail

# ============================================================================
# Configuration
# ============================================================================

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
PROJECT_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
DOCKERFILES_DIR="$SCRIPT_DIR/dockerfiles"

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
CYAN='\033[0;36m'
GRAY='\033[0;90m'
NC='\033[0m' # No Color

# Container/image prefix for easy identification
CONTAINER_PREFIX="ah-test-"
IMAGE_PREFIX="ah-test-base-"

# ============================================================================
# Mode and distro discovery from Dockerfiles
# ============================================================================

# All supported test modes. Each has a corresponding subdirectory in DOCKERFILES_DIR.
ALL_MODES=("docker-root" "docker-nonroot" "podman-systemd")

# List all available distros for a given mode by scanning Dockerfile names.
# Usage: list_distros_for_mode "docker-root"
# Returns distro keys (e.g., "ubuntu-24.04", "fedora-41").
list_distros_for_mode() {
  local mode="$1"
  local mode_dir="$DOCKERFILES_DIR/$mode"
  if [ ! -d "$mode_dir" ]; then
    return 0
  fi
  for dockerfile in "$mode_dir"/*.dockerfile; do
    [ -f "$dockerfile" ] || continue
    basename "$dockerfile" .dockerfile
  done
}

# List all available distros (from docker-root, the default mode).
# Returns distro keys (e.g., "ubuntu-24.04", "fedora-41").
list_available_distros() {
  list_distros_for_mode "docker-root"
}

# List modes supported by a given distro.
# Usage: list_modes_for_distro "ubuntu-24.04"
# Returns mode names (e.g., "docker-root", "docker-nonroot", "podman-systemd").
list_modes_for_distro() {
  local distro="$1"
  for mode in "${ALL_MODES[@]}"; do
    if [ -f "$DOCKERFILES_DIR/$mode/$distro.dockerfile" ]; then
      echo "$mode"
    fi
  done
}

# Get the Dockerfile path for a given mode and distro.
# Usage: dockerfile_for_mode_distro "docker-root" "ubuntu-24.04"
dockerfile_for_mode_distro() {
  local mode="$1"
  local distro="$2"
  local path="$DOCKERFILES_DIR/$mode/$distro.dockerfile"
  if [ -f "$path" ]; then
    echo "$path"
  else
    return 1
  fi
}

# Get the image tag for a mode and distro.
# Usage: get_image_tag "docker-root" "ubuntu-24.04" -> "ah-test-docker-root-ubuntu-24.04"
get_image_tag() {
  local mode="$1"
  local distro="$2"
  echo "${IMAGE_PREFIX}${mode}-${distro}"
}

# Build the Docker image for a mode and distro from its Dockerfile.
# Usage: build_distro_image "docker-root" "ubuntu-24.04" [--no-cache] [--pull]
build_distro_image() {
  local mode="$1"
  local distro="$2"
  shift 2
  local extra_args=("$@")

  local dockerfile
  if ! dockerfile=$(dockerfile_for_mode_distro "$mode" "$distro"); then
    error "Dockerfile not found for mode=$mode distro=$distro"
    return 1
  fi

  local tag
  tag=$(get_image_tag "$mode" "$distro")

  info "Building image $tag from $dockerfile..."
  docker build \
    "${extra_args[@]}" \
    -f "$dockerfile" \
    -t "$tag" \
    "$DOCKERFILES_DIR/$mode"
}

# Check if an image exists for the given mode and distro.
# Usage: has_image "docker-root" "ubuntu-24.04"
has_image() {
  local mode="$1"
  local distro="$2"
  local tag
  tag=$(get_image_tag "$mode" "$distro")
  docker image inspect "$tag" >/dev/null 2>&1
}

# ============================================================================
# Cleanup functions
# ============================================================================

cleanup_all_containers() {
  local containers
  containers=$(docker ps -q --filter "name=${CONTAINER_PREFIX}" 2>/dev/null || true)
  if [ -n "$containers" ]; then
    # shellcheck disable=SC2086
    docker rm -f $containers >/dev/null 2>&1 || true
  fi
}

cleanup_cached_images() {
  info "Cleaning up cached Docker images..."
  local images
  images=$(docker images -q --filter "reference=${IMAGE_PREFIX}*" 2>/dev/null || true)
  if [ -n "$images" ]; then
    # shellcheck disable=SC2086
    docker rmi -f $images >/dev/null 2>&1 || true
    info "Cached images removed"
  else
    info "No cached images found"
  fi
}

INTERRUPT_COUNT=0

cleanup_on_exit() {
  local exit_code=$?
  jobs -p | xargs -r kill >/dev/null 2>&1 || true
  cleanup_all_containers
  exit $exit_code
}

handle_interrupt() {
  INTERRUPT_COUNT=$((INTERRUPT_COUNT + 1))

  if [ "$INTERRUPT_COUNT" -eq 1 ]; then
    echo ""
    warn "Caught interrupt signal, cleaning up..."
    warn "Press Ctrl-C again within 2 seconds to force exit"
    sleep 2
    cleanup_on_exit
  else
    error "Force exiting without cleanup!"
    exit 130
  fi
}

trap handle_interrupt INT
trap cleanup_on_exit EXIT TERM

# ============================================================================
# Logging utilities
# ============================================================================

info() {
  if [ -t 2 ]; then
    echo -e "${BLUE}[INFO]${NC} $*" >&2
  else
    echo "[INFO] $*" >&2
  fi
}
warn() {
  if [ -t 2 ]; then
    echo -e "${YELLOW}[WARN]${NC} $*" >&2
  else
    echo "[WARN] $*" >&2
  fi
}
error() {
  if [ -t 2 ]; then
    echo -e "${RED}[ERROR]${NC} $*" >&2
  else
    echo "[ERROR] $*" >&2
  fi
}
success() {
  if [ -t 2 ]; then
    echo -e "${GREEN}[PASS]${NC} $*" >&2
  else
    echo "[PASS] $*" >&2
  fi
}
fail() {
  if [ -t 2 ]; then
    echo -e "${RED}[FAIL]${NC} $*" >&2
  else
    echo "[FAIL] $*" >&2
  fi
}
die() {
  error "$*"
  exit 1
}

# GitHub Actions workflow commands (only output when running in GHA)
gha_group() {
  [ -n "${GITHUB_ACTIONS:-}" ] && echo "::group::$*" || true
}
gha_endgroup() {
  [ -n "${GITHUB_ACTIONS:-}" ] && echo "::endgroup::" || true
}
gha_notice() {
  [ -n "${GITHUB_ACTIONS:-}" ] && echo "::notice::$*" || true
}
gha_error() {
  [ -n "${GITHUB_ACTIONS:-}" ] && echo "::error::$*" || true
}

# Add a colored prefix to each line of stdin.
# Usage: some_command | add_log_prefix "distro" "mode"
add_log_prefix() {
  local distro="$1"
  local mode="$2"
  local prefix
  if [ -t 1 ]; then
    # stdout is a TTY, use colors
    prefix="${GRAY}[${CYAN}${distro}${GRAY} ${BLUE}${mode}${GRAY}]${NC}"
  else
    prefix="[$distro $mode]"
  fi
  while IFS= read -r line; do
    printf '%b %s\n' "$prefix" "$line"
  done
}

# ============================================================================
# Helper functions
# ============================================================================

copy_install_scripts() {
  local tmpdir="$1"
  mkdir -p "$tmpdir/install/lib"
  cp "$PROJECT_ROOT/install/install-nix.sh" "$tmpdir/install/"
  cp "$PROJECT_ROOT/install/lib/common.sh" "$tmpdir/install/lib/"
}

# Returns an array of --env arguments for docker/podman run commands.
# Centralizes handling of GITHUB_TOKEN and store path environment variables.
# Usage: docker run $(get_env_args) ...
get_env_args() {
  local args=()
  args+=("--env" "GITHUB_TOKEN=${GITHUB_TOKEN:-}")
  args+=("--env" "STORE_PATH_x86_64_linux=${STORE_PATH_x86_64_linux:-}")
  args+=("--env" "STORE_PATH_aarch64_darwin=${STORE_PATH_aarch64_darwin:-}")
  printf '%s\n' "${args[@]}"
}

# Log environment variable status (GitHub token, store paths).
# Call this once at the start of a test run.
log_env_status() {
  if [ -n "${GITHUB_TOKEN:-}" ]; then
    info "GitHub token: provided"
  else
    info "GitHub token: not provided"
  fi
}

# ============================================================================
# CI mode helpers
# ============================================================================

# Check if a distro supports a given mode by checking Dockerfile presence.
# Usage: distro_supports_mode "podman-systemd" "ubuntu-24.04"
# Returns 0 if supported, 1 if not.
distro_supports_mode() {
  local mode="$1"
  local distro="$2"
  [ -f "$DOCKERFILES_DIR/$mode/$distro.dockerfile" ]
}

# Generate CI matrix JSON with distro and mode dimensions.
# The matrix includes all distros that support each mode, discovered from
# the per-mode Dockerfile directories.
#
# Usage: output_ci_matrix [--max=N] [--modes=mode1,mode2,...] distro1 distro2 ...
# Options:
#   --max=N         Limit total matrix entries (prioritizes coverage variety)
#   --modes=LIST    Comma-separated list of modes to include (default: all)
output_ci_matrix() {
  local max_entries=""
  local modes_filter=""
  local -a distros=()

  # Parse options
  while [ "$#" -gt 0 ]; do
    case "$1" in
    --max=*)
      max_entries="${1#--max=}"
      shift
      ;;
    --modes=*)
      modes_filter="${1#--modes=}"
      shift
      ;;
    *)
      distros+=("$1")
      shift
      ;;
    esac
  done

  # Determine which modes to include
  local -a modes_to_include=()
  if [ -n "$modes_filter" ]; then
    IFS=',' read -ra modes_to_include <<<"$modes_filter"
  else
    modes_to_include=("${ALL_MODES[@]}")
  fi

  # Build matrix entries - include all distros that have a Dockerfile for each mode
  local -a entries=()

  for mode in "${modes_to_include[@]}"; do
    # Check if mode directory exists
    if [ ! -d "$DOCKERFILES_DIR/$mode" ]; then
      warn "Unknown mode in --modes filter: $mode (no directory)"
      continue
    fi

    for distro in "${distros[@]}"; do
      if distro_supports_mode "$mode" "$distro"; then
        entries+=("{\"distro\":\"$distro\",\"mode\":\"$mode\"}")
      fi
    done
  done

  # Apply max limit if specified, distributing evenly across modes
  if [ -n "$max_entries" ] && [ "${#entries[@]}" -gt "$max_entries" ]; then
    # Group entries by mode
    local -A mode_entries=()
    local entry_mode
    for entry in "${entries[@]}"; do
      entry_mode=$(echo "$entry" | sed 's/.*"mode":"\([^"]*\)".*/\1/')
      mode_entries[$entry_mode]+="$entry"$'\n'
    done

    # Calculate entries per mode (round up to ensure we fill the limit)
    local num_modes=${#mode_entries[@]}
    local per_mode=$(((max_entries + num_modes - 1) / num_modes))

    # Rebuild entries with limit per mode
    local -a limited_entries=()
    local count
    local line
    for mode in "${!mode_entries[@]}"; do
      count=0
      while IFS= read -r line; do
        [ -z "$line" ] && continue
        if [ "$count" -lt "$per_mode" ]; then
          limited_entries+=("$line")
          count=$((count + 1))
        fi
      done <<<"${mode_entries[$mode]}"
    done

    # Final truncation if we exceeded due to rounding
    if [ "${#limited_entries[@]}" -gt "$max_entries" ]; then
      limited_entries=("${limited_entries[@]:0:$max_entries}")
    fi
    entries=("${limited_entries[@]}")
  fi

  # Output JSON
  echo "{\"include\":["
  local first=1
  for entry in "${entries[@]}"; do
    if [ "$first" -eq 1 ]; then
      first=0
    else
      echo ","
    fi
    echo -n "  $entry"
  done
  echo ""
  echo "]}"
}

# CI mode: run single mode+distro test with plain output
# Usage: run_ci_test MODE DISTRO [USE_CACHE]
run_ci_test() {
  local mode="$1"
  local distro="$2"
  local use_cache="${3:-}"

  # Validate mode+distro combination
  if ! distro_supports_mode "$mode" "$distro"; then
    die "Distro '$distro' does not support mode '$mode' (no Dockerfile at $DOCKERFILES_DIR/$mode/$distro.dockerfile)"
  fi

  local tmpdir
  tmpdir=$(mktemp -d)

  # Determine which image to use
  local image_to_use
  image_to_use=$(get_image_tag "$mode" "$distro")

  local gh_token_status="not provided"
  [ -n "${GITHUB_TOKEN:-}" ] && gh_token_status="provided"

  local image_status="building"
  if [ -n "$use_cache" ] && has_image "$mode" "$distro"; then
    image_status="cached"
  fi

  gha_group "Test Setup"
  info "┌───────────────────────────────────────────────────────────────"
  info "│ mode:         $mode"
  info "│ distro:       $distro"
  info "│ image:        $image_to_use ($image_status)"
  info "│ tmpdir:       $tmpdir"
  info "│ use_cache:    ${use_cache:-false}"
  info "│ github_token: $gh_token_status"
  info "└───────────────────────────────────────────────────────────────"
  gha_endgroup

  # Build image if not cached
  if [ "$image_status" != "cached" ]; then
    gha_group "Build Image"
    if ! build_distro_image "$mode" "$distro"; then
      error "Failed to build image for $mode/$distro"
      rm -rf "$tmpdir"
      return 1
    fi
    gha_endgroup
  fi

  copy_install_scripts "$tmpdir"

  # Use mode-specific test script if available
  case "$mode" in
  docker-nonroot)
    cp "$SCRIPT_DIR/nonroot-test-inner.sh" "$tmpdir/test.sh"
    chmod +x "$tmpdir/test.sh"
    ;;
  podman-systemd)
    cp "$SCRIPT_DIR/podman-systemd-test-inner.sh" "$tmpdir/test.sh"
    chmod +x "$tmpdir/test.sh"
    ;;
  *)
    cp "$SCRIPT_DIR/docker-test.sh" "$tmpdir/docker-test.sh"
    chmod +x "$tmpdir/docker-test.sh"
    ;;
  esac
  touch "$tmpdir/test.log"
  chmod -R a+rX "$tmpdir"
  chmod a+rw "$tmpdir/test.log"

  local start_time end_time duration
  start_time=$(date +%s)

  local container_name
  container_name="${CONTAINER_PREFIX}ci-$mode-$(date +%s)"
  local exit_code=0

  local env_args
  mapfile -t env_args < <(get_env_args)

  # Mode-specific container execution
  case "$mode" in
  podman-systemd)
    gha_group "Podman Run (systemd)"
    info "Starting container with systemd init..."

    if ! podman run -d \
      --name "$container_name" \
      --systemd=always \
      --privileged \
      "${env_args[@]}" \
      -v "$tmpdir:/test:rw" \
      "$image_to_use" 2>&1; then
      error "Failed to start container"
      exit_code=1
    fi

    if [ "$exit_code" -eq 0 ]; then
      info "Waiting for systemd to initialize..."
      local wait_count=0
      while [ "$wait_count" -lt 30 ]; do
        if podman exec "$container_name" systemctl is-system-running --wait 2>/dev/null; then
          info "Systemd is ready"
          break
        fi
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

      info "Running test script..."
      podman exec "$container_name" /test/test.sh /test/test.log 2>&1 |
        add_log_prefix "$distro" "$mode"
      if [ "${PIPESTATUS[0]}" -ne 0 ]; then
        exit_code=1
      fi
    fi

    gha_endgroup
    ;;
  *)
    gha_group "Docker Run ($mode)"
    info "Starting container..."

    docker run --rm \
      --name "$container_name" \
      "${env_args[@]}" \
      -v "$tmpdir:/test:rw" \
      "$image_to_use" \
      /test/docker-test.sh perform-test /test/test.log 2>&1 |
      add_log_prefix "$distro" "$mode"
    if [ "${PIPESTATUS[0]}" -ne 0 ]; then
      exit_code=1
    fi

    gha_endgroup
    ;;
  esac

  end_time=$(date +%s)
  duration=$((end_time - start_time))

  # Cleanup
  if [ "$mode" = "podman-systemd" ]; then
    podman stop "$container_name" 2>/dev/null || true
    podman rm -f "$container_name" 2>/dev/null || true
  fi
  rm -rf "$tmpdir"

  if [ "$exit_code" -eq 0 ]; then
    gha_notice "✓ $mode/$distro passed (${duration}s)"
    success "$mode/$distro - ${duration}s"
    return 0
  else
    gha_error "✗ $mode/$distro failed (${duration}s)"
    fail "$mode/$distro - ${duration}s"
    return 1
  fi
}

# Perform the actual Nix + Agent Harbor installation test.
# Called when running inside a container with the `perform-test` command.
# Usage: docker-test.sh perform-test /path/to/log/file
perform_test() {
  local log_file="${1:-/tmp/test.log}"

  # Stream output to both stdout and log file for real-time visibility
  exec > >(tee "$log_file") 2>&1

  echo "=== Starting Nix + Agent Harbor Installation Test ==="
  echo "Container: $(cat /etc/os-release | grep -E '^(NAME|VERSION|ID)=' | head -3)"
  echo "Architecture: $(uname -m)"
  echo "Date: $(date -Iseconds)"
  echo ""

  echo "[1/2] Installing Agent Harbor via Nix (using install-nix.sh)..."
  echo "  -> Running install-nix.sh with NO_CONFIRM=true..."

  NO_CONFIRM=true GITHUB_TOKEN="${GITHUB_TOKEN:-}" /test/install/install-nix.sh 2>&1 || {
    echo "ERROR: install-nix.sh failed"
    exit 1
  }

  echo "  -> Agent Harbor installation complete"

  echo ""
  echo "[2/2] Running health check..."
  echo "  -> Ensuring Nix profile is in PATH..."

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
    echo "  -> PATH is: $PATH"
    exit 1
  fi
  echo "  -> 'ah' found at: $(command -v ah)"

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
  echo "Completed at: $(date -Iseconds)"
}

# ============================================================================
# Image building helpers
# ============================================================================

# Build images for specified mode and distros (for CI pre-build step)
# Usage: build_images_only MODE distro1 distro2 ...
build_images_only() {
  local mode="$1"
  shift
  local distros=("$@")
  local built=0 failed=0

  info "Building $mode images for ${#distros[@]} distribution(s)..."

  for distro in "${distros[@]}"; do
    if ! distro_supports_mode "$mode" "$distro"; then
      warn "Skipping $distro - no Dockerfile for $mode mode"
      continue
    fi
    info "Building image for $mode/$distro..."
    if build_distro_image "$mode" "$distro"; then
      success "Image ready: $(get_image_tag "$mode" "$distro")"
      ((built++)) || true
    else
      fail "Failed to build image for $mode/$distro"
      ((failed++)) || true
    fi
  done

  info "Image build complete: $built succeeded, $failed failed"
  [ "$failed" -eq 0 ] || return 1
}

# ============================================================================
# Watch mode
# ============================================================================

watch_mode() {
  local distros=("$@")
  local mode="docker-root" # Watch mode uses docker-root
  local -A container_names
  local -A tmpdirs
  local -A statuses
  local -A tail_pids
  local -A log_paths
  local -A images

  cleanup_all_containers

  # Build images first if needed
  info "Ensuring images are built for $mode mode..."
  for distro in "${distros[@]}"; do
    if ! has_image "$mode" "$distro"; then
      info "Building image for $mode/$distro..."
      if ! build_distro_image "$mode" "$distro"; then
        error "Failed to build image for $mode/$distro"
        return 1
      fi
    fi
    images[$distro]=$(get_image_tag "$mode" "$distro")
  done

  for distro in "${distros[@]}"; do
    statuses[$distro]="starting"
  done

  print_status "${distros[@]}" "first"

  local delay=0
  local timestamp
  timestamp=$(date +%s)
  for distro in "${distros[@]}"; do
    local tmpdir
    tmpdir=$(mktemp -d)
    tmpdirs[$distro]=$tmpdir
    log_paths[$distro]="$tmpdir/test.log"

    copy_install_scripts "$tmpdir"
    cp "$SCRIPT_DIR/docker-test.sh" "$tmpdir/docker-test.sh"
    chmod +x "$tmpdir/docker-test.sh"

    local container_name
    container_name="${CONTAINER_PREFIX}$(echo "$distro" | tr ':/' '-')-${timestamp}-${delay}"
    container_names[$distro]="$container_name"

    if [ "$delay" -gt 0 ]; then
      sleep 0.5
    fi
    delay=$((delay + 1))

    touch "$tmpdir/test.log"
    tail -f "$tmpdir/test.log" >"$tmpdir/tail.out" 2>&1 &
    tail_pids[$distro]=$!

    local image_to_use="${images[$distro]}"
    local env_args
    mapfile -t env_args < <(get_env_args)
    if ! docker run -d \
      --name "$container_name" \
      "${env_args[@]}" \
      -v "$tmpdir:/test:rw" \
      "$image_to_use" \
      /test/docker-test.sh perform-test /test/test.log >"$tmpdir/docker-run.log" 2>&1; then
      statuses[$distro]="failed (start)"
      echo "Container failed to start - see $tmpdir/docker-run.log" >>"$tmpdir/test.log"
      cat "$tmpdir/docker-run.log" >>"$tmpdir/test.log" 2>/dev/null || true
      kill "${tail_pids[$distro]}" 2>/dev/null || true
    fi
  done

  local all_done=0
  while [ "$all_done" -eq 0 ]; do
    sleep 1
    all_done=1
    local status_changed=0

    for distro in "${distros[@]}"; do
      local container_name="${container_names[$distro]}"
      local tmpdir="${tmpdirs[$distro]}"
      local current_status="${statuses[$distro]}"

      if [ "$current_status" = "passed" ] || [ "$current_status" = "failed" ] || [ "$current_status" = "failed (start)" ]; then
        continue
      fi

      local state
      state=$(docker inspect -f '{{.State.Status}}' "$container_name" 2>/dev/null || echo "unknown")
      local exit_code
      exit_code=$(docker inspect -f '{{.State.ExitCode}}' "$container_name" 2>/dev/null || echo "-1")

      case "$state" in
      running)
        all_done=0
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
        all_done=0
        statuses[$distro]="starting"
        ;;
      esac

      if [ "${statuses[$distro]}" != "$current_status" ]; then
        status_changed=1
      fi
    done

    if [ "$status_changed" -eq 1 ]; then
      print_status "${distros[@]}"
    fi
  done

  print_status "${distros[@]}"

  local failed=0
  for distro in "${distros[@]}"; do
    if [ "${statuses[$distro]}" = "failed" ] || [ "${statuses[$distro]}" = "failed (start)" ]; then
      failed=$((failed + 1))
    fi
  done

  info "Results: $((${#distros[@]} - failed)) passed, $failed failed"

  for distro in "${distros[@]}"; do
    local container_name="${container_names[$distro]}"

    if [ -n "${tail_pids[$distro]:-}" ]; then
      kill "${tail_pids[$distro]}" 2>/dev/null || true
      wait "${tail_pids[$distro]}" 2>/dev/null || true
    fi

    docker rm -f "$container_name" >/dev/null 2>&1 || true
  done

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
    return 1
  fi

  for distro in "${distros[@]}"; do
    info "Logs for $distro: ${tmpdirs[$distro]}/test.log"
  done

  if [ -z "${KEEP_LOGS:-}" ]; then
    for distro in "${distros[@]}"; do
      rm -rf "${tmpdirs[$distro]}"
    done
  fi
}

print_status() {
  local -a distros
  local first_call=""

  if [ "${!#}" = "first" ]; then
    first_call="1"
    if [ $# -gt 1 ]; then
      distros=("${@:1:$#-1}")
    fi
  else
    distros=("$@")
  fi

  if [ -z "$first_call" ]; then
    local total_lines=$((${#distros[@]} + 1))
    printf "\r\033[%sA" "$total_lines" 2>/dev/null || true
  fi

  printf "\r\033[KWatch mode: %s test(s) | %s\n" "${#distros[@]}" "$(date '+%H:%M:%S')"

  for distro in "${distros[@]}"; do
    local status="${statuses[$distro]:-starting}"
    local log_path="${log_paths[$distro]:-}"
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
  local mode="docker-root" # Batch mode uses docker-root
  local passed=0 failed=0
  local results=()

  info "Testing ${#distros[@]} distributions sequentially (mode: $mode)..."
  echo ""

  for distro in "${distros[@]}"; do
    local image_to_use
    image_to_use=$(get_image_tag "$mode" "$distro")

    local image_status="building"
    if has_image "$mode" "$distro"; then
      image_status="cached"
    fi

    local gh_token_status="not provided"
    [ -n "${GITHUB_TOKEN:-}" ] && gh_token_status="provided"

    local tmpdir
    tmpdir=$(mktemp -d)

    info "┌───────────────────────────────────────────────────────────────"
    info "│ mode:         $mode"
    info "│ distro:       $distro"
    info "│ image:        $image_to_use ($image_status)"
    info "│ tmpdir:       $tmpdir"
    info "│ github_token: $gh_token_status"
    info "└───────────────────────────────────────────────────────────────"

    # Build image if needed
    if [ "$image_status" != "cached" ]; then
      if ! build_distro_image "$mode" "$distro"; then
        fail "$mode/$distro - failed to build image"
        ((failed++)) || true
        results+=("✗ $distro (build failed)")
        rm -rf "$tmpdir"
        continue
      fi
    fi

    copy_install_scripts "$tmpdir"
    cp "$SCRIPT_DIR/docker-test.sh" "$tmpdir/docker-test.sh"
    chmod +x "$tmpdir/docker-test.sh"
    touch "$tmpdir/test.log"

    local start_time end_time duration
    start_time=$(date +%s)

    local env_args
    mapfile -t env_args < <(get_env_args)

    docker run --rm -i \
      "${env_args[@]}" \
      -v "$tmpdir:/test:rw" \
      "$image_to_use" \
      /test/docker-test.sh perform-test /test/test.log 2>&1 |
      add_log_prefix "$distro" "$mode"
    local container_exit=${PIPESTATUS[0]}

    end_time=$(date +%s)
    duration=$((end_time - start_time))

    if [ "$container_exit" -eq 0 ]; then
      success "$mode/$distro - ${duration}s"
      ((passed++)) || true
      results+=("✓ $distro")
    else
      fail "$mode/$distro - ${duration}s (log: $tmpdir/test.log)"
      ((failed++)) || true
      results+=("✗ $distro")
      rm -rf "$tmpdir"
      return 1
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
}

# ============================================================================
# Main
# ============================================================================

# Print usage/help information.
# Usage: print_help
print_help() {
  local available_distros
  available_distros=$(list_available_distros | wc -l)
  cat <<EOF
Docker-based Nix package installation testing

Usage: $0 <command> [options] [distros...]

Commands:
  run [distros...]      Run tests sequentially (default: all distros)
  watch [distros...]    Run tests with real-time status updates
  ci <distro>           Run single test for CI (non-interactive output)
  matrix [distros...]   Output JSON matrix for GitHub Actions
  build [distros...]    Build images only, don't run tests
  list                  List available distros and supported modes
  clean                 Remove containers and/or images (see options)
  perform-test <file>   Run installation test (used inside containers)

Options:
  --mode=MODE       Container test mode (default: docker-root)
                      docker-root:     Run as root in Docker
                      docker-nonroot:  Run as non-root user with sudo
                      podman-systemd:  Run with Podman + systemd init
  --cache           Use cached images if available
  --keep-logs       Preserve log directories after completion

Options for 'matrix' command:
  --max=N           Limit matrix entries (distributes across modes)
  --modes=LIST      Filter modes (comma-separated)

Options for 'clean' command:
  --containers      Remove test containers only (default)
  --images          Remove cached base images only
  --all             Remove both containers and images

Distros are discovered from Dockerfiles in $DOCKERFILES_DIR
Use distro names without .dockerfile extension (e.g., 'ubuntu-24.04')

Environment Variables:
  GITHUB_TOKEN                   GitHub token for API access (optional)
  STORE_PATH_x86_64_linux        Override Nix store path for x86_64-linux
  STORE_PATH_aarch64_darwin      Override Nix store path for aarch64-darwin

Examples:
  # Interactive modes
  GITHUB_TOKEN=\$(gh auth token) $0 run
  $0 watch ubuntu-24.04 debian-12
  $0 watch --cache

  # CI/GitHub Actions
  $0 ci ubuntu-24.04                          # docker-root mode
  $0 ci --mode=docker-nonroot ubuntu-24.04    # Non-root user test
  $0 ci --mode=podman-systemd fedora-41       # Podman with systemd
  $0 ci --cache fedora-41                     # CI mode with cache
  $0 matrix                                   # JSON matrix for GHA
  $0 matrix --max=5                           # Limit to 5 entries
  $0 matrix --modes=docker-root               # Only docker-root mode

  # Maintenance
  $0 clean --containers       # Remove test containers only
  $0 clean --images           # Remove cached images only
  $0 clean --all              # Remove everything
  $0 build ubuntu-24.04       # Pre-build image for caching

  # Testing with custom store paths
  STORE_PATH_x86_64_linux=/nix/store/... $0 ci ubuntu-24.04
EOF
}

# Parse common options shared across commands.
# Sets: container_mode, cache_packages, KEEP_LOGS
# Returns remaining args via stdout (one per line).
# Usage: mapfile -t remaining < <(parse_common_options "$@")
parse_common_options() {
  local args=()
  while [ "$#" -gt 0 ]; do
    case "$1" in
    --mode=*)
      container_mode="${1#--mode=}"
      case "$container_mode" in
      docker-root | docker-nonroot | podman-systemd) ;;
      *)
        die "Invalid --mode value: $container_mode (expected: docker-root, docker-nonroot, podman-systemd)"
        ;;
      esac
      shift
      ;;
    --cache)
      cache_packages="1"
      shift
      ;;
    --keep-logs)
      export KEEP_LOGS=1
      shift
      ;;
    *)
      args+=("$1")
      shift
      ;;
    esac
  done
  printf '%s\n' "${args[@]}"
}

# Parse distro arguments, expanding 'all' to full list.
# Usage: mapfile -t distros < <(parse_distros "$@")
parse_distros() {
  local distros=()
  for arg in "$@"; do
    if [ "$arg" = "all" ]; then
      list_available_distros
    else
      echo "$arg"
    fi
  done
}

main() {
  # Handle perform-test command (runs inside container)
  if [ "${1:-}" = "perform-test" ]; then
    shift
    perform_test "${1:-/tmp/test.log}"
    exit $?
  fi

  # Show help if no arguments
  if [ "$#" -eq 0 ] || [ "$1" = "--help" ] || [ "$1" = "-h" ] || [ "$1" = "help" ]; then
    print_help
    exit 0
  fi

  # Extract command
  local command="$1"
  shift

  # Common state variables
  local container_mode="docker-root"
  local cache_packages=""
  local distros_to_test=()

  case "$command" in
  # -------------------------------------------------------------------------
  # run: Sequential batch mode (default)
  # -------------------------------------------------------------------------
  run)
    local remaining
    mapfile -t remaining < <(parse_common_options "$@")
    mapfile -t distros_to_test < <(parse_distros "${remaining[@]}")

    if [ ${#distros_to_test[@]} -eq 0 ]; then
      mapfile -t distros_to_test < <(list_available_distros)
    fi

    if ! command -v docker >/dev/null 2>&1; then
      die "Docker is required but not installed"
    fi

    for distro in "${distros_to_test[@]}"; do
      if ! distro_supports_mode "docker-root" "$distro"; then
        die "No Dockerfile found for distro: $distro (expected: $DOCKERFILES_DIR/docker-root/$distro.dockerfile)"
      fi
    done

    info "Mode: batch | Distros: ${distros_to_test[*]}"
    [ -n "$cache_packages" ] && info "Image caching enabled"
    echo ""

    batch_mode "${distros_to_test[@]}"
    ;;

  # -------------------------------------------------------------------------
  # watch: Real-time status updates
  # -------------------------------------------------------------------------
  watch)
    local remaining
    mapfile -t remaining < <(parse_common_options "$@")
    mapfile -t distros_to_test < <(parse_distros "${remaining[@]}")

    if [ ${#distros_to_test[@]} -eq 0 ]; then
      mapfile -t distros_to_test < <(list_available_distros)
    fi

    if ! command -v docker >/dev/null 2>&1; then
      die "Docker is required but not installed"
    fi

    for distro in "${distros_to_test[@]}"; do
      if ! distro_supports_mode "docker-root" "$distro"; then
        die "No Dockerfile found for distro: $distro (expected: $DOCKERFILES_DIR/docker-root/$distro.dockerfile)"
      fi
    done

    info "Mode: watch | Distros: ${distros_to_test[*]}"
    [ -n "$cache_packages" ] && info "Image caching enabled"
    log_env_status
    echo ""

    watch_mode "${distros_to_test[@]}"
    ;;

  # -------------------------------------------------------------------------
  # ci: Single distro test for CI (non-interactive)
  # -------------------------------------------------------------------------
  ci)
    local remaining
    mapfile -t remaining < <(parse_common_options "$@")
    mapfile -t distros_to_test < <(parse_distros "${remaining[@]}")

    if [ ${#distros_to_test[@]} -ne 1 ]; then
      die "ci command requires exactly one distro (got ${#distros_to_test[@]}: ${distros_to_test[*]})"
    fi
    local single_distro="${distros_to_test[0]}"

    # Check for required runtime
    if [ "$container_mode" = "podman-systemd" ]; then
      if ! command -v podman >/dev/null 2>&1; then
        die "Podman is required for podman-systemd mode but not installed"
      fi
    else
      if ! command -v docker >/dev/null 2>&1; then
        die "Docker is required but not installed"
      fi
    fi

    run_ci_test "$container_mode" "$single_distro" "$cache_packages"
    exit $?
    ;;

  # -------------------------------------------------------------------------
  # matrix: Output JSON matrix for GitHub Actions
  # -------------------------------------------------------------------------
  matrix)
    local max_matrix=""
    local modes_filter=""
    local args=()

    while [ "$#" -gt 0 ]; do
      case "$1" in
      --max=*)
        max_matrix="${1#--max=}"
        shift
        ;;
      --modes=*)
        modes_filter="${1#--modes=}"
        shift
        ;;
      *)
        args+=("$1")
        shift
        ;;
      esac
    done

    mapfile -t distros_to_test < <(parse_distros "${args[@]}")
    if [ ${#distros_to_test[@]} -eq 0 ]; then
      mapfile -t distros_to_test < <(list_available_distros)
    fi

    local matrix_args=()
    [ -n "$max_matrix" ] && matrix_args+=("--max=$max_matrix")
    [ -n "$modes_filter" ] && matrix_args+=("--modes=$modes_filter")
    output_ci_matrix "${matrix_args[@]}" "${distros_to_test[@]}"
    ;;

  # -------------------------------------------------------------------------
  # build: Build images only (for CI caching)
  # -------------------------------------------------------------------------
  build)
    local remaining
    mapfile -t remaining < <(parse_common_options "$@")
    mapfile -t distros_to_test < <(parse_distros "${remaining[@]}")

    if [ ${#distros_to_test[@]} -eq 0 ]; then
      mapfile -t distros_to_test < <(list_available_distros)
    fi

    build_images_only "$container_mode" "${distros_to_test[@]}"
    ;;

  # -------------------------------------------------------------------------
  # list: Show available distros and modes
  # -------------------------------------------------------------------------
  list)
    echo "Available distributions and supported modes:"
    echo ""
    list_available_distros | while read -r d; do
      local modes
      modes=$(list_modes_for_distro "$d" | tr '\n' ' ')
      printf "  %-25s  %s\n" "$d" "$modes"
    done
    echo ""
    echo "Modes: docker-root (default), docker-nonroot (non-root user), podman-systemd (systemd init)"
    ;;

  # -------------------------------------------------------------------------
  # clean: Remove containers and/or images
  # -------------------------------------------------------------------------
  clean)
    local clean_containers=""
    local clean_images=""

    if [ "$#" -eq 0 ]; then
      # Default: clean all (containers and images)
      clean_containers="1"
      clean_images="1"
    fi

    while [ "$#" -gt 0 ]; do
      case "$1" in
      --containers)
        clean_containers="1"
        shift
        ;;
      --images)
        clean_images="1"
        shift
        ;;
      --all)
        clean_containers="1"
        clean_images="1"
        shift
        ;;
      *)
        die "Unknown option for clean: $1"
        ;;
      esac
    done

    [ -n "$clean_containers" ] && cleanup_all_containers
    [ -n "$clean_images" ] && cleanup_cached_images
    exit 0
    ;;

  # -------------------------------------------------------------------------
  # Unknown command
  # -------------------------------------------------------------------------
  *)
    error "Unknown command: $command"
    echo ""
    print_help
    exit 1
    ;;
  esac
}

if [ "${BASH_SOURCE[0]}" = "${0}" ]; then
  main "$@"
fi
