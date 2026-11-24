#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The hub hot-path harness in CI (HHP-M1; specs/REST-Service/API.md
# HPA-AREQ3): a scaled-down run, repeated, gated against this host's stored
# baseline by ci_gate.py (fails on a p99 regression over 25 %).
#
# Usage:
#   bench/hub-hot-paths/ci.sh [--repeats N] [--update-baseline] [-- <ah-hub-loadgen args>]
#
# Needs the release binaries (cargo build --release -p ah-cli --bin ah -p
# ah-hub-loadgen). The history is seeded once; each repeat starts a fresh hub
# on it and measures for AH_HUB_PERF_CI_DURATION seconds (default 60).
# Baselines live in AH_HUB_PERF_BASELINE_DIR (default
# ~/.cache/agent-harbor/hub-hot-paths-baselines), one file per host.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repeats=3
update=()
extra=()
while [[ $# -gt 0 ]]; do
  case "$1" in
  --repeats)
    repeats="$2"
    shift 2
    ;;
  --update-baseline)
    update=(--update)
    shift
    ;;
  --)
    shift
    extra=("$@")
    break
    ;;
  *)
    echo "unknown option: $1" >&2
    exit 2
    ;;
  esac
done

duration="${AH_HUB_PERF_CI_DURATION:-60}"
baselines="${AH_HUB_PERF_BASELINE_DIR:-$HOME/.cache/agent-harbor/hub-hot-paths-baselines}"
work="$(mktemp -d "${TMPDIR:-/tmp}/hub-hot-paths-ci.XXXXXX")"
trap 'rm -rf -- "${work:?}"' EXIT

# Scale 0.05 of the reference workload (the loadgen's default scale).
common=(--scale 0.05 "${extra[@]}")

echo "seeding (scale 0.05) in $work" >&2
"$here/run.sh" --work "$work" --keep -- "${common[@]}" --seed-only

for i in $(seq 1 "$repeats"); do
  echo "run $i/$repeats: ${duration}s measured" >&2
  "$here/run.sh" --work "$work" --keep -- "${common[@]}" --skip-seed \
    --warmup-secs 10 --duration-secs "$duration"
done

# Kept for the CI artifact when AH_HUB_PERF_REPORTS_DIR is set.
if [[ -n ${AH_HUB_PERF_REPORTS_DIR:-} ]]; then
  mkdir -p "$AH_HUB_PERF_REPORTS_DIR"
  cp "$work"/report-*.json "$work"/hub.stderr.log "$AH_HUB_PERF_REPORTS_DIR"/ 2>/dev/null || true
fi

python3 -I "$here/ci_gate.py" --baseline-dir "$baselines" "${update[@]}" "$work"/report-*.json
