#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [[ $# -lt 1 ]]; then
  echo "Usage: $0 <path-to-deb>" >&2
  exit 64
fi
path="$1"

distros=("ubuntu:24.04" "ubuntu:22.04" "debian:12" "debian:11")
for distro in "${distros[@]}"; do
  echo "=== Testing on $distro ==="
  ./scripts/verify-deb-install.sh --distro "$distro" "$path"
done
echo "=== All distros passed ==="
