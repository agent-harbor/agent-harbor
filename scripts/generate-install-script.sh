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
eval_helper="${root_dir}/scripts/nix-pkg-build.sh"

echo "Generating bundled install script with embedded store paths..."

# Evaluate store paths using nix-pkg-build.sh eval (outputs STORE_PATH_* format)
echo "Evaluating install payload store paths..."
# Linux installer payload must include both `ah` and `ah-fs-snapshots-daemon`.
linux_env=""
if linux_env=$("$eval_helper" eval -o env -p x86_64-linux -p aarch64-linux '.#packages.{system}.agent-harbor'); then
  :
else
  eval_status=$?
  echo "Failed to evaluate the Linux install payload (exit $eval_status)" >&2
  exit "$eval_status"
fi
# macOS installer payload remains `ah`.
darwin_env=""
if darwin_env=$("$eval_helper" eval -o env -p aarch64-darwin '.#packages.{system}.ah'); then
  :
else
  eval_status=$?
  echo "Failed to evaluate the macOS install payload (exit $eval_status)" >&2
  exit "$eval_status"
fi

echo "Evaluating ah-agents store paths..."
# Capture the complete result before parsing it. A process substitution hides
# its producer's status from `while`, which could otherwise bundle partial data.
agents_env=""
if agents_env=$("$eval_helper" eval -o env '.#packages.{system}.ah-agents'); then
  :
else
  eval_status=$?
  echo "Failed to evaluate the agent bundle payloads (exit $eval_status)" >&2
  exit "$eval_status"
fi

eval "$linux_env"
eval "$darwin_env"
export STORE_PATH_x86_64_linux STORE_PATH_aarch64_linux STORE_PATH_aarch64_darwin

# Rename STORE_PATH_* to STORE_PATH_AGENTS_* for agents bundle.
while IFS='=' read -r key val; do
  if [[ ! "$key" =~ ^STORE_PATH_[A-Za-z0-9_]+$ || "$val" != \"*\" ]]; then
    echo "Invalid agent bundle path assignment: $key=$val" >&2
    exit 65
  fi
  val="${val#\"}"
  val="${val%\"}"
  export "STORE_PATH_AGENTS_${key#STORE_PATH_}=$val"
done <<<"$agents_env"

# Bundle the install script with store paths injected
mkdir -p "${OUTPUT_DIR}"
"${root_dir}/scripts/bundle-install-script.sh" "${OUTPUT_DIR}"

echo ""
echo "All files generated in ${OUTPUT_DIR}:"
ls -la "${OUTPUT_DIR}/"*.sh 2>/dev/null || true
