#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Run the hub hot-path load harness (specs/REST-Service/API.md HPA-AREQ3)
# against a local hub started with production's flags, in an isolated data
# directory. The hub is started here and only that process is stopped.
#
# Usage:
#   bench/hub-hot-paths/run.sh [--ah PATH] [--loadgen PATH] [--work DIR]
#                              [--port N] [--keep] [--hub-cpus LIST]
#                              [--loadgen-cpus LIST] [--no-data-credential]
#                              [-- <ah-hub-loadgen args>]
#
# By default a UI credential is minted from the started hub over its control
# socket (`ah webui --gui-token`), once the hub answers /healthz, and handed
# to the load generator in AH_LOADGEN_DATA_AUTHORIZATION for the SDS5 data
# endpoints it calls (GET /account-limits). Without one those requests would
# be refused at the auth check and never reach their handler, so the load
# generator then skips that traffic and its report's workload says so. If the
# mint fails, run.sh warns and carries on without it. --no-data-credential
# skips the mint. (--data-credential, the former opt-in, is accepted and does
# nothing.) The token is never printed.
#
# When the hub binary supports --metrics-listen (HHP-M1), the hub serves its
# metrics on a second loopback port, and their final state is saved next to
# the report as <work>/metrics-<timestamp>.txt, so a slow run can be explained
# afterwards (job durations, topic counters, pool waits).
#
# --hub-cpus / --loadgen-cpus pin each process to a CPU list (taskset -c),
# e.g. --hub-cpus 0-3 for a macbook-2012-class hub and --loadgen-cpus 8-15,
# so the load generator does not compete with the hub it measures.
#
# --work DIR reuses a seeded data directory: pass `-- --skip-seed` to measure
# again without seeding. Without --work a fresh directory is made under
# ${TMPDIR:-/tmp} and removed afterwards unless --keep is given.
#
# The report (JSON) is written to <work>/report-<timestamp>.json and the table
# to stdout.

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
target_dir="${CARGO_TARGET_DIR:-$repo_root/target}"
ah_bin="$target_dir/release/ah"
loadgen_bin="$target_dir/release/ah-hub-loadgen"
work=""
port=""
keep=0
hub_cpus=""
loadgen_cpus=""
loadgen_args=()
data_credential=1

while [[ $# -gt 0 ]]; do
  case "$1" in
  --ah)
    ah_bin="$2"
    shift 2
    ;;
  --loadgen)
    loadgen_bin="$2"
    shift 2
    ;;
  --work)
    work="$2"
    shift 2
    ;;
  --port)
    port="$2"
    shift 2
    ;;
  --keep)
    keep=1
    shift
    ;;
  --hub-cpus)
    hub_cpus="$2"
    shift 2
    ;;
  --loadgen-cpus)
    loadgen_cpus="$2"
    shift 2
    ;;
  --data-credential)
    data_credential=1
    shift
    ;;
  --no-data-credential)
    data_credential=0
    shift
    ;;
  --)
    shift
    loadgen_args=("$@")
    break
    ;;
  *)
    echo "unknown option: $1" >&2
    exit 2
    ;;
  esac
done

for bin in "$ah_bin" "$loadgen_bin"; do
  [[ -x $bin ]] || {
    # Two commands: `--bin ah` would filter the binaries of every package
    # listed with it, silently skipping ah-hub-loadgen.
    echo "not built: $bin (cargo build --release -p ah-cli --bin ah && cargo build --release -p ah-hub-loadgen; inside the dev shell, or pass --ah/--loadgen)" >&2
    exit 2
  }
done

fresh=0
if [[ -z $work ]]; then
  work="$(mktemp -d "${TMPDIR:-/tmp}/hub-hot-paths.XXXXXX")"
  fresh=1
fi
mkdir -p "$work/home" "$work/recordings" "$work/run"

if [[ -z $port ]]; then
  # A free port: bind :0 and read it back.
  port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
fi
base_url="http://127.0.0.1:$port"

# The metrics listener, when this hub binary has one.
metrics_args=()
metrics_url=""
if "$ah_bin" server start --help 2>/dev/null | grep -q -- '--metrics-listen'; then
  metrics_port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
  metrics_args=(--metrics-listen "127.0.0.1:$metrics_port")
  metrics_url="http://127.0.0.1:$metrics_port/metrics"
fi

# taskset prefixes, empty when no CPU list is given.
hub_pin=()
loadgen_pin=()
[[ -n $hub_cpus ]] && hub_pin=(taskset -c "$hub_cpus")
[[ -n $loadgen_cpus ]] && loadgen_pin=(taskset -c "$loadgen_cpus")

hub_pid=""
cleanup() {
  if [[ -n $hub_pid ]] && kill -0 "$hub_pid" 2>/dev/null; then
    kill -TERM "$hub_pid" 2>/dev/null || true
    for _ in $(seq 1 100); do
      kill -0 "$hub_pid" 2>/dev/null || break
      sleep 0.1
    done
  fi
  if [[ $fresh -eq 1 && $keep -eq 0 ]]; then
    rm -rf -- "${work:?}"
  fi
}
trap cleanup EXIT

# Production's flags (macbook-2012, 2026-11-24) without the fleet identity:
# --no-access-point-loop --rest-host --rest-port --fleet-listen --db-path
# --recordings-dir --fs-snapshots disable --idle-timeout 0.
env -i \
  PATH="$PATH" \
  HOME="$work/home" \
  AH_HOME="$work/home" \
  XDG_RUNTIME_DIR="$work/run" \
  AH_SOCKET_DIR="$work/run" \
  AH_FS_RECONCILE_ENABLED=0 \
  AH_MAX_SESSION_LIFETIME_SECS=86400 \
  RUST_LOG="${RUST_LOG:-info}" \
  "${hub_pin[@]}" "$ah_bin" server start \
  --no-access-point-loop \
  --rest-host 127.0.0.1 \
  --rest-port "$port" \
  --fleet-listen 127.0.0.1:0 \
  --db-path "$work/daemon.sqlite" \
  --recordings-dir "$work/recordings" \
  --fs-snapshots disable \
  --idle-timeout 0 \
  "${metrics_args[@]}" \
  >"$work/hub.stdout.log" 2>"$work/hub.stderr.log" &
hub_pid=$!
echo "hub pid $hub_pid at $base_url, data in $work" >&2

report="$work/report-$(date -u +%Y%m%dT%H%M%SZ).json"
data_authorization=""
if [[ $data_credential -eq 1 ]]; then
  # Mint only after this hub answers /healthz. `ah webui` starts a daemon of
  # its own when it finds none, so asking before the hub holds its instance
  # lock makes that second daemon win the lock and this hub exit ("another
  # daemon is already running"), as agents c990902cff did on 2026-11-26.
  healthy=0
  for _ in $(seq 1 120); do
    if ! kill -0 "$hub_pid" 2>/dev/null; then
      echo "data credential: the hub exited before it became healthy (see $work/hub.stderr.log)" >&2
      exit 1
    fi
    if curl -fsS -o /dev/null "$base_url/api/v1/healthz" 2>/dev/null; then
      healthy=1
      break
    fi
    sleep 0.5
  done
  if [[ $healthy -ne 1 ]]; then
    echo "data credential: the hub did not answer /healthz within 60 s" >&2
    exit 1
  fi
  token=""
  for _ in $(seq 1 30); do
    token="$(env -i PATH="$PATH" HOME="$work/home" AH_HOME="$work/home" \
      XDG_RUNTIME_DIR="$work/run" AH_SOCKET_DIR="$work/run" \
      "$ah_bin" webui --gui-token 2>/dev/null |
      python3 -c 'import json, sys; print(json.loads(sys.stdin.readline())["token"])' 2>/dev/null)" || true
    [[ -n $token ]] && break
    sleep 1
  done
  if [[ -n $token ]]; then
    data_authorization="AhUiToken $token"
    echo "data credential: minted (AhUiToken)" >&2
  else
    echo "data credential: WARNING: the hub did not mint a UI credential (ah webui --gui-token); the load generator skips the account-limits traffic" >&2
  fi
  unset token
fi
AH_LOADGEN_DATA_AUTHORIZATION="$data_authorization" \
  "${loadgen_pin[@]}" "$loadgen_bin" --base-url "$base_url" --hub-pid "$hub_pid" --report "$report" "${loadgen_args[@]}" ||
  loadgen_status=$?
loadgen_status=${loadgen_status:-0}
if [[ -n $metrics_url ]]; then
  curl -fsS -o "${report%.json}.metrics.txt" "$metrics_url" 2>/dev/null ||
    echo "metrics: could not read $metrics_url" >&2
fi
exit $loadgen_status
