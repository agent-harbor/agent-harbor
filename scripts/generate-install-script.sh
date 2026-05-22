#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [[ $# -lt 1 ]]; then
  echo "Usage: $0 <output-dir>" >&2
  exit 64
fi
OUTPUT_DIR="$1"
root_dir="$(cd "$(dirname "$0")/.." && pwd)"

echo "Generating bundled install script with embedded store paths..."
mkdir -p "${OUTPUT_DIR}"

# Evaluate store paths using nix-pkg-build.sh eval (outputs STORE_PATH_* format)
echo "Evaluating install payload store paths..."
# Linux installer payload must include both `ah` and `ah-fs-snapshots-daemon`.
eval "$("${root_dir}/scripts/nix-pkg-build.sh" eval -o env -p x86_64-linux '.#packages.{system}.agent-harbor-cli')"
# macOS installer payload remains `ah`.
eval "$("${root_dir}/scripts/nix-pkg-build.sh" eval -o env -p aarch64-darwin '.#packages.{system}.ah')"

echo "Evaluating ah-agents store paths..."
# Rename STORE_PATH_* to STORE_PATH_AGENTS_* for agents bundle
while IFS='=' read -r key val; do
  export "STORE_PATH_AGENTS_${key#STORE_PATH_}=$val"
done < <("${root_dir}/scripts/nix-pkg-build.sh" eval -o env '.#packages.{system}.ah-agents')

# Bundle the install script with store paths injected
"${root_dir}/scripts/bundle-install-script.sh" "${OUTPUT_DIR}"

echo ""
echo "All files generated in ${OUTPUT_DIR}:"
ls -la "${OUTPUT_DIR}/"*.sh 2>/dev/null || true
