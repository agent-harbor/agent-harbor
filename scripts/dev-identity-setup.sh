#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Setup script for identity services development environment.
#
# This script configures environment variables for worktree-isolated identity
# services (Vault PKI, SPIRE), ensuring each git worktree has its own data
# directories and ports to prevent conflicts.
#
# Usage:
#   source scripts/dev-identity-setup.sh  # Set up environment
#   just identity-services-start          # Start Vault and SPIRE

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
# between worktrees. Returns 0-999 from hash.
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

  # Identity services data directory
  export AH_IDENTITY_DATA="$base_dir/identity"

  # Vault configuration
  # Base port 8200, offset to avoid conflicts
  export AH_VAULT_PORT=$((8200 + port_offset))
  export AH_VAULT_ADDR="http://127.0.0.1:$AH_VAULT_PORT"
  export AH_VAULT_DEV_ROOT_TOKEN="ah-dev-root-token-${port_offset}"

  # SPIRE configuration
  # Base port 8081, offset to avoid conflicts
  export AH_SPIRE_SERVER_PORT=$((8081 + port_offset))
  export AH_SPIRE_SOCKET="$AH_IDENTITY_DATA/spire-agent.sock"
  export AH_SPIRE_TRUST_DOMAIN="agent-harbor.local"

  # For test integration: set AH_VAULT_TESTS=1 to enable Vault integration tests
  # The tests will read credentials from $AH_IDENTITY_DATA/vault-role-id and vault-secret-id
  export AH_VAULT_ROLE_ID_FILE="$AH_IDENTITY_DATA/vault-role-id"
  export AH_VAULT_SECRET_ID_FILE="$AH_IDENTITY_DATA/vault-secret-id"

  # For SPIFFE tests: the agent socket path
  export SPIFFE_ENDPOINT_SOCKET="unix://$AH_SPIRE_SOCKET"

  # process-compose's own API endpoint — see the note in
  # dev-postgres-setup.sh. A unix socket needs no port band.
  export PC_SOCKET_PATH="$AH_IDENTITY_DATA/process-compose.sock"

  # Create data directory
  mkdir -p "$AH_IDENTITY_DATA"

  echo "Identity Services Development Environment:"
  echo ""
  echo "  Data directory: $AH_IDENTITY_DATA"
  echo ""
  echo "  Vault:"
  echo "    Address: $AH_VAULT_ADDR"
  echo "    Port: $AH_VAULT_PORT"
  echo "    Root token: $AH_VAULT_DEV_ROOT_TOKEN"
  echo ""
  echo "  SPIRE:"
  echo "    Server port: $AH_SPIRE_SERVER_PORT"
  echo "    Agent socket: $AH_SPIRE_SOCKET"
  echo "    Trust domain: $AH_SPIRE_TRUST_DOMAIN"

  local worktree_root
  worktree_root=$(detect_worktree_root)
  if [ -n "$worktree_root" ]; then
    echo ""
    echo "  Worktree: $worktree_root"
  fi

  echo ""
  echo "To enable Vault integration tests:"
  echo "  export AH_VAULT_TESTS=1"
  echo "  just test-rust-single test_vault_provider_issues_cert"
}

# Run main if script is executed (not sourced)
if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  main
else
  # When sourced, just export the variables
  main
fi
