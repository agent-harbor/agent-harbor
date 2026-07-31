#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/zfs-test-delegation.sh
source "$SCRIPT_DIR/lib/zfs-test-delegation.sh"

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
  echo "Usage: $0 DATASET [USER]" >&2
  exit 2
fi

dataset="$1"
user="${2:-$(id -un)}"

ah_require_zfs_test_delegation "$user" "$dataset"
