#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

output_dir="${1:-target/visual-captures/launcher}"
shift || true

root_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root_dir"

if [[ "$(uname -s)" == "Linux" && -z "${DISPLAY:-}" && -x "$root_dir/scripts/xvfb-run-test.sh" ]]; then
  exec "$root_dir/scripts/xvfb-run-test.sh" cargo run -p ah-background -- --capture-visuals "$output_dir" "$@"
fi

exec cargo run -p ah-background -- --capture-visuals "$output_dir" "$@"
