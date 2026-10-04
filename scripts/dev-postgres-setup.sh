#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Setup script for PostgreSQL development environment.
#
# This script configures environment variables for worktree-isolated PostgreSQL
# instances, ensuring each git worktree has its own database to prevent schema
# migration conflicts.
#
# Usage:
#   source scripts/dev-postgres-setup.sh  # Set up environment
#   just dev-services-start               # Start PostgreSQL

set -euo pipefail

# Generate a short hash from a path (mirrors the Rust implementation)
path_hash() {
  local path="$1"
  # Use xxhash if available, otherwise fallback to md5sum
  if command -v xxhsum &>/dev/null; then
    echo -n "$path" | xxhsum | cut -c1-8
  else
    echo -n "$path" | md5sum | cut -c1-8
  fi
}

# Detect git worktree root
detect_worktree_root() {
  git rev-parse --show-toplevel 2>/dev/null || echo ""
}

# Get the base directory for development data
get_dev_base_dir() {
  if [ -n "${AH_DEV_HOME:-}" ]; then
    echo "$AH_DEV_HOME"
    return
  fi

  local base_dir
  if [ "$(uname)" = "Darwin" ]; then
    base_dir="$HOME/Library/Application Support/agent-harbor-dev"
  elif [ -n "${XDG_STATE_HOME:-}" ]; then
    base_dir="$XDG_STATE_HOME/agent-harbor-dev"
  else
    base_dir="$HOME/.local/state/agent-harbor-dev"
  fi

  # Add worktree isolation if in a git worktree
  local worktree_root
  worktree_root=$(detect_worktree_root)
  if [ -n "$worktree_root" ]; then
    local hash
    hash=$(path_hash "$worktree_root")
    base_dir="$base_dir/worktree-$hash"
  fi

  echo "$base_dir"
}

# Compute a port offset based on worktree hash to avoid port conflicts
# between worktrees. Base port is 5432, offset is 0-999 from hash.
get_worktree_port_offset() {
  local worktree_root
  worktree_root=$(detect_worktree_root)
  if [ -n "$worktree_root" ]; then
    local hash
    hash=$(path_hash "$worktree_root")
    # Convert first 4 hex chars to decimal and mod 1000
    printf "%d" "0x${hash:0:4}" | awk '{print $1 % 1000}'
  else
    echo "0"
  fi
}

main() {
  local base_dir
  base_dir=$(get_dev_base_dir)

  local port_offset
  port_offset=$(get_worktree_port_offset)
  local port=$((5432 + port_offset))

  # Export environment variables for process-compose
  export AH_DEV_PGDATA="$base_dir/postgres/data"
  export AH_DEV_PGPORT="$port"
  export AH_DEV_PGHOST="127.0.0.1"
  export AH_DEV_DATABASE_URL="postgres://$AH_DEV_PGHOST:$AH_DEV_PGPORT/agent_harbor"

  # process-compose's own API endpoint. A TCP port would need a fourth
  # hand-tuned band next to PostgreSQL's, Vault's and SPIRE's, and would
  # still collide with anything else on a shared machine — the default
  # 8080 reliably does. A unix socket under this worktree's state
  # directory is isolated by construction.
  export PC_SOCKET_PATH="$base_dir/process-compose.sock"

  # Create data directory
  mkdir -p "$AH_DEV_PGDATA"

  echo "PostgreSQL Development Environment:"
  echo "  Data directory: $AH_DEV_PGDATA"
  echo "  Port: $AH_DEV_PGPORT"
  echo "  Database URL: $AH_DEV_DATABASE_URL"

  local worktree_root
  worktree_root=$(detect_worktree_root)
  if [ -n "$worktree_root" ]; then
    echo "  Worktree: $worktree_root"
  fi
}

# Run main if script is executed (not sourced)
if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  main
else
  # When sourced, just export the variables
  main
fi
