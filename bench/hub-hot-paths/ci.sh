#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The hub hot-path harness in CI (HHP-M1; specs/REST-Service/API.md
# HPA-AREQ3): a scaled-down run, repeated, gated against this host's stored
# baseline by ci_gate.py (fails on a p99 regression over 25 %, on errors, and
# on more requests left incomplete or timed out than the baseline, beyond
# max(1, 10 %)).
#
# Usage:
#   bench/hub-hot-paths/ci.sh [--repeats N] [--update-baseline] [--ah PATH]
#                             [--loadgen PATH] [-- <ah-hub-loadgen args>]
#
# Needs the release binaries (`just hub-hot-paths-build`). The history is
# seeded once; each repeat starts a fresh hub on it and measures for
# AH_HUB_PERF_CI_DURATION seconds (default 60).
# On a host with the shared hub-bench lock and slot it runs under them
# (bench-slot.sh), waiting at most AH_HUB_PERF_SLOT_WAIT_SECS (default 4 h).
# Baselines live in AH_HUB_PERF_BASELINE_DIR (default
# ~/.cache/agent-harbor/hub-hot-paths-baselines), one file per host.
#
# HUB_PERF_GATE=enforce fails on a regression; anything else (the default,
# until HPA-AREQ3 is approved) only reports it: a `REGRESSION:` line, the
# table, exit 0.
# The hub runs on CPUs AH_HUB_PERF_HUB_CPUS (default 0-3, a macbook-2012-class
# hub) and the load generator on AH_HUB_PERF_LOADGEN_CPUS (default 8-15), when
# the host has 16 CPUs or more; set either to "none" to leave it unpinned.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repeats=3
args=("$@")
update=()
bins=()
extra=()
while [[ $# -gt 0 ]]; do
  case "$1" in
  --repeats)
    repeats="$2"
    shift 2
    ;;
  --ah | --loadgen)
    bins+=("$1" "$2")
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

# The whole series (seed and repeats) is one measurement: on a host with the
# shared hub-bench lock and slot (/run/hub-perf-bench, xps-nixos), it waits
# for an empty slot, claims it and holds the lock exclusive (bench-slot.sh).
if [[ -z ${AH_HUB_PERF_IN_SLOT:-} ]]; then
  export AH_HUB_PERF_IN_SLOT=1
  exec "$here/bench-slot.sh" --owner "ci:$(uname -n):${GITHUB_RUN_ID:-$$}" --what "hub-hot-paths CI gate" \
    --expected-secs "$(((duration + 180) * repeats + 600))" --wait-secs "${AH_HUB_PERF_SLOT_WAIT_SECS:-14400}" \
    -- "$0" "${args[@]}"
fi
baselines="${AH_HUB_PERF_BASELINE_DIR:-$HOME/.cache/agent-harbor/hub-hot-paths-baselines}"
work="$(mktemp -d "${TMPDIR:-/tmp}/hub-hot-paths-ci.XXXXXX")"
trap 'rm -rf -- "${work:?}"' EXIT

host="$(uname -n)"
mode=report
[[ ${HUB_PERF_GATE:-} == enforce ]] && mode=enforce

pin=()
if [[ $(nproc) -ge 16 ]]; then
  hub_cpus="${AH_HUB_PERF_HUB_CPUS:-0-3}"
  loadgen_cpus="${AH_HUB_PERF_LOADGEN_CPUS:-8-15}"
  [[ $hub_cpus != none ]] && pin+=(--hub-cpus "$hub_cpus")
  [[ $loadgen_cpus != none ]] && pin+=(--loadgen-cpus "$loadgen_cpus")
fi

# Scale 0.05 of the reference workload (the loadgen's default scale), with a
# fleet daemon's upload shape (AH_HUB_PERF_UPLOAD_SHAPE: daemon or in-vm), the
# one whose followers take the live fan-out path.
common=(--scale 0.05 --upload-shape "${AH_HUB_PERF_UPLOAD_SHAPE:-daemon}" "${extra[@]}")

# The host's CPU frequency policy, before the runs: the gate refuses a
# baseline measured under a different one.
python3 -I "$here/ci_gate.py" snapshot-cpu-policy "$work/cpu-policy.json"

echo "seeding (scale 0.05) in $work; gate mode: $mode; pinning: ${pin[*]:-none}" >&2
"$here/run.sh" --work "$work" --keep "${bins[@]}" "${pin[@]}" -- "${common[@]}" --seed-only

for i in $(seq 1 "$repeats"); do
  echo "run $i/$repeats: ${duration}s measured" >&2
  "$here/run.sh" --work "$work" --keep "${bins[@]}" "${pin[@]}" -- "${common[@]}" --skip-seed \
    --warmup-secs 10 --duration-secs "$duration"
done

summary=()
[[ -n ${GITHUB_STEP_SUMMARY:-} ]] && summary=(--summary "$GITHUB_STEP_SUMMARY")

status=0
python3 -I "$here/ci_gate.py" --baseline-dir "$baselines" --host "$host" --mode "$mode" "${update[@]}" "${summary[@]}" \
  --cpu-policy "$work/cpu-policy.json" \
  "$work"/report-*.json | tee "$work/gate.txt" || status=$?

# Kept for the CI artifact when AH_HUB_PERF_REPORTS_DIR is set: the reports,
# the gate's table, the hub's log and the baseline gated against.
if [[ -n ${AH_HUB_PERF_REPORTS_DIR:-} ]]; then
  mkdir -p "$AH_HUB_PERF_REPORTS_DIR"
  cp "$work"/report-*.json "$work/gate.txt" "$work/cpu-policy.json" "$work"/hub.stderr.log "$AH_HUB_PERF_REPORTS_DIR"/ 2>/dev/null || true
  cp "$baselines/$host.json" "$AH_HUB_PERF_REPORTS_DIR/baseline.json" 2>/dev/null || true
fi
exit "$status"
