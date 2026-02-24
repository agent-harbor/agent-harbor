#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Docker image cache management for CI pipelines
#
# Provides load and save operations for Docker images, designed for use with
# GitHub Actions cache or similar CI caching systems.
#
# Usage:
#   ./scripts/ci-docker-cache.sh <command> [options]
#
# Commands:
#   load    Load a cached Docker image from a tar file
#   save    Save a Docker image to a tar file for caching
#   list    List cached images matching a pattern
#
# Options:
#   -i, --image NAME       Docker image name (required for save)
#   -d, --cache-dir DIR    Cache directory (default: /tmp/.docker-cache)
#   -n, --name NAME        Cache file name without extension (required)
#   -v, --verbose          Enable verbose output with CI grouping
#   -h, --help             Show this help message
#
# Examples:
#   ./scripts/ci-docker-cache.sh load -n ubuntu-24.04 -d /tmp/.docker-cache
#   ./scripts/ci-docker-cache.sh save -i ah-test-base-ubuntu-24.04 -n ubuntu-24.04
#   ./scripts/ci-docker-cache.sh list -d /tmp/.docker-cache

set -euo pipefail

# Default configuration
CACHE_DIR="/tmp/.docker-cache"
IMAGE_NAME=""
CACHE_NAME=""
VERBOSE=false
COMMAND=""

# Colors (disabled if NO_COLOR is set)
if [[ -z "${NO_COLOR:-}" ]]; then
  GREEN='\033[0;32m'
  YELLOW='\033[0;33m'
  RED='\033[0;31m'
  BLUE='\033[0;34m'
  NC='\033[0m'
else
  GREEN=''
  YELLOW=''
  RED=''
  BLUE=''
  NC=''
fi

info() { printf "${BLUE}[INFO]${NC} %s\n" "$*"; }
warn() { printf "${YELLOW}[WARN]${NC} %s\n" "$*"; }
error() { printf "${RED}[ERROR]${NC} %s\n" "$*" >&2; }
success() { printf "${GREEN}[OK]${NC} %s\n" "$*"; }

# CI group helpers (GitHub Actions compatible)
group_start() {
  if [[ "$VERBOSE" == "true" ]]; then
    echo "::group::$1"
  fi
}

group_end() {
  if [[ "$VERBOSE" == "true" ]]; then
    echo "::endgroup::"
  fi
}

show_docker_images() {
  local pattern="${1:-ah-test-base}"
  group_start "Docker images matching '$pattern'"
  docker images | grep "$pattern" || echo "No images found matching '$pattern'"
  group_end
}

usage() {
  cat <<EOF
Docker image cache management for CI pipelines

Usage: $0 <command> [options]

Commands:
  load    Load a cached Docker image from a tar file
  save    Save a Docker image to a tar file for caching
  list    List cached images matching a pattern

Options:
  -i, --image NAME       Docker image name (required for save)
  -d, --cache-dir DIR    Cache directory (default: /tmp/.docker-cache)
  -n, --name NAME        Cache file name without extension (required for load/save)
  -v, --verbose          Enable verbose output with CI grouping
  -h, --help             Show this help message

Environment Variables:
  NO_COLOR               Disable colored output

Examples:
  $0 load -n ubuntu-24.04 -d /tmp/.docker-cache
  $0 save -i ah-test-base-ubuntu-24.04 -n ubuntu-24.04
  $0 list -d /tmp/.docker-cache
EOF
}

# Parse command
if [[ $# -gt 0 && ! "$1" =~ ^- ]]; then
  COMMAND="$1"
  shift
fi

# Parse arguments
while [[ $# -gt 0 ]]; do
  case "$1" in
  -i | --image)
    IMAGE_NAME="$2"
    shift 2
    ;;
  -d | --cache-dir)
    CACHE_DIR="$2"
    shift 2
    ;;
  -n | --name)
    CACHE_NAME="$2"
    shift 2
    ;;
  -v | --verbose)
    VERBOSE=true
    shift
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  -*)
    error "Unknown option: $1"
    exit 1
    ;;
  *)
    if [[ -z "$COMMAND" ]]; then
      COMMAND="$1"
    else
      error "Unexpected argument: $1"
      exit 1
    fi
    shift
    ;;
  esac
done

# Command implementations
cmd_load() {
  if [[ -z "$CACHE_NAME" ]]; then
    error "Cache name is required for load command"
    echo "Usage: $0 load -n <name> [-d <cache-dir>]" >&2
    exit 1
  fi

  local cache_file="${CACHE_DIR}/${CACHE_NAME}.tar"

  if [[ "$VERBOSE" == "true" ]]; then
    show_docker_images
  fi

  if [[ -f "$cache_file" ]]; then
    info "Loading cached image from $cache_file"
    docker load <"$cache_file"
    success "Image loaded from cache"

    if [[ "$VERBOSE" == "true" ]]; then
      show_docker_images
    fi
    return 0
  else
    warn "No cached tar file found at $cache_file"
    return 1
  fi
}

cmd_save() {
  if [[ -z "$CACHE_NAME" ]]; then
    error "Cache name is required for save command"
    echo "Usage: $0 save -n <name> -i <image> [-d <cache-dir>]" >&2
    exit 1
  fi

  if [[ -z "$IMAGE_NAME" ]]; then
    error "Image name is required for save command"
    echo "Usage: $0 save -n <name> -i <image> [-d <cache-dir>]" >&2
    exit 1
  fi

  mkdir -p "$CACHE_DIR"

  local cache_file="${CACHE_DIR}/${CACHE_NAME}.tar"

  if [[ "$VERBOSE" == "true" ]]; then
    show_docker_images
  fi

  info "Looking for image: $IMAGE_NAME"
  local image_id
  image_id=$(docker images -q "$IMAGE_NAME" 2>/dev/null || true)

  if [[ -n "$image_id" ]]; then
    info "Found image ID: $image_id"
    docker save "$IMAGE_NAME" >"$cache_file"
    success "Image saved to $cache_file"
    ls -lh "$cache_file"
    return 0
  else
    error "Image $IMAGE_NAME not found!"
    echo "Available images:" >&2
    docker images >&2
    return 1
  fi
}

cmd_list() {
  info "Listing cached images in $CACHE_DIR"

  if [[ -d "$CACHE_DIR" ]]; then
    ls -lh "$CACHE_DIR"/*.tar 2>/dev/null || echo "No cached images found"
  else
    warn "Cache directory does not exist: $CACHE_DIR"
  fi
}

# Execute command
case "$COMMAND" in
load)
  cmd_load
  ;;
save)
  cmd_save
  ;;
list)
  cmd_list
  ;;
"")
  error "No command specified"
  usage
  exit 1
  ;;
*)
  error "Unknown command: $COMMAND"
  usage
  exit 1
  ;;
esac
