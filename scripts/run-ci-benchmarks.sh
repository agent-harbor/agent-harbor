#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Keep workflow-dispatch values as individual argv entries. In particular, do
# not turn these values into shell source: projects and configs are user input.
set -euo pipefail

runs="${AH_BENCHMARK_RUNS:-5}"
projects="${AH_BENCHMARK_PROJECTS:-}"
configs="${AH_BENCHMARK_CONFIGS:-}"

if [[ ! "$runs" =~ ^[1-9][0-9]*$ ]]; then
  printf 'AH_BENCHMARK_RUNS must be a positive integer, got %q\n' "$runs" >&2
  exit 2
fi

benchmark_args=(
  --tier ci
  --mode sandbox
  --runs "$runs"
  --warmup 1
  --ah-binary target/release/ah
  --proxy-binary target/release/llm-api-proxy
  --output bench-results.json
  --detailed-output bench-results-detailed.json
  --html bench-results.html
)

if [[ -n "$projects" ]]; then
  benchmark_args+=(--projects "$projects")
fi
if [[ -n "$configs" ]]; then
  benchmark_args+=(--configs "$configs")
fi

exec python3 bench/ah_bench.py "${benchmark_args[@]}"
