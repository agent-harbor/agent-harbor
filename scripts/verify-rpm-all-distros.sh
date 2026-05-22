#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [[ $# -lt 1 ]]; then
  echo "Usage: $0 <path-to-rpm>" >&2
  exit 64
fi
path="$1"

distros=("fedora:40" "fedora:41" "rockylinux:9" "almalinux:9")
for distro in "${distros[@]}"; do
  echo "=== Testing on $distro ==="
  ./scripts/verify-rpm-install.sh --distro "$distro" "$path"
done
echo "=== All distros passed ==="
