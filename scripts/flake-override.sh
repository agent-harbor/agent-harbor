#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Manage NIX_FLAKE_OVERRIDE_INPUTS in .env for local flake input overrides.
#
# Usage:
#   ./scripts/flake-override.sh <input> <ref> [<input2> <ref2> ...]
#   ./scripts/flake-override.sh --clear
#   ./scripts/flake-override.sh --show
#
# Examples:
#   ./scripts/flake-override.sh goose 'git+file:./vendor/goose'
#   ./scripts/flake-override.sh goose 'git+file:./vendor/goose' opencode 'git+file:./vendor/opencode'
#   ./scripts/flake-override.sh --clear
#   ./scripts/flake-override.sh --show

set -euo pipefail

ENV_FILE=".env"

show_overrides() {
  if [[ -f "$ENV_FILE" ]]; then
    if grep -q "^NIX_FLAKE_OVERRIDE_INPUTS=" "$ENV_FILE"; then
      echo "Current flake input overrides:"
      grep "^NIX_FLAKE_OVERRIDE_INPUTS=" "$ENV_FILE" | sed 's/NIX_FLAKE_OVERRIDE_INPUTS=//' | tr '|' '\n' | sed "s/^/  /"
    else
      echo "No flake input overrides configured in $ENV_FILE"
    fi
  else
    echo "No $ENV_FILE file exists (using upstream flake inputs)"
  fi
}

clear_overrides() {
  if [[ -f "$ENV_FILE" ]]; then
    # Remove the NIX_FLAKE_OVERRIDE_INPUTS line
    if grep -q "^NIX_FLAKE_OVERRIDE_INPUTS=" "$ENV_FILE"; then
      sed -i '/^NIX_FLAKE_OVERRIDE_INPUTS=/d' "$ENV_FILE"
      echo "Cleared flake input overrides from $ENV_FILE"
      # Remove file if empty
      if [[ ! -s "$ENV_FILE" ]]; then
        rm "$ENV_FILE"
        echo "Removed empty $ENV_FILE"
      fi
    else
      echo "No flake input overrides to clear"
    fi
  else
    echo "No $ENV_FILE file exists"
  fi
  echo ""
  echo "Run 'direnv reload' to apply changes"
}

set_overrides() {
  local overrides=""

  while [[ $# -gt 0 ]]; do
    local input="$1"
    local ref="$2"
    shift 2

    if [[ -n "$overrides" ]]; then
      overrides="${overrides}|${input}=${ref}"
    else
      overrides="${input}=${ref}"
    fi
  done

  # Create .env if it doesn't exist
  touch "$ENV_FILE"

  # Update or add NIX_FLAKE_OVERRIDE_INPUTS
  if grep -q "^NIX_FLAKE_OVERRIDE_INPUTS=" "$ENV_FILE"; then
    sed -i "s|^NIX_FLAKE_OVERRIDE_INPUTS=.*|NIX_FLAKE_OVERRIDE_INPUTS='${overrides}'|" "$ENV_FILE"
  else
    echo "NIX_FLAKE_OVERRIDE_INPUTS='${overrides}'" >>"$ENV_FILE"
  fi

  echo "Updated $ENV_FILE with flake input overrides:"
  echo "$overrides" | tr '|' '\n' | sed "s/^/  /"
  echo ""
  echo "Run 'direnv reload' to apply changes"
}

# Parse arguments
if [[ $# -eq 0 ]]; then
  echo "Usage: $0 <input> <ref> [<input2> <ref2> ...]"
  echo "       $0 --clear"
  echo "       $0 --show"
  exit 1
fi

case "$1" in
--show)
  show_overrides
  ;;
--clear)
  clear_overrides
  ;;
*)
  if [[ $(($# % 2)) -ne 0 ]]; then
    echo "Error: Arguments must be in pairs (input ref input ref ...)"
    exit 1
  fi
  set_overrides "$@"
  ;;
esac
