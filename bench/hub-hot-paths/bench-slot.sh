#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Runs a hub measurement under the host's shared hub-bench lock and slot, when
# the host has them (/run/hub-perf-bench on xps-nixos, created by infra's
# xps-nixos configuration). Every hub measurement there (the CI gate, hand-run
# benches, ah-redundancy-audit's runs) pins the hub and the load generator to
# overlapping CPUs, so two must never run at once:
#
#   * bench.lock: a measurement holds it EXCLUSIVE (flock -o) for its whole
#     duration; a build that must not overlap one holds it SHARED (--shared).
#   * slot: a series of runs writes `owner=... start=... expected_end=...
#     what=...` here and empties it at the end. Others wait for an empty slot
#     (or one naming themselves) before taking the lock.
#
# Usage:
#   bench-slot.sh [--shared] [--owner ID] [--what TEXT] [--expected-secs N]
#                 [--wait-secs N] -- COMMAND [ARGS...]
#
# Without the lock file (any other host) the command just runs. While waiting
# longer than --wait-secs (default 4 h) for the slot or the lock it gives up
# with exit status 75, naming the claim it waited on. A shared holder claims
# no slot.
#
# AH_HUB_PERF_BENCH_DIR overrides /run/hub-perf-bench (for tests).

set -euo pipefail

dir="${AH_HUB_PERF_BENCH_DIR:-/run/hub-perf-bench}"
mode=exclusive
owner="$(id -un)@$(uname -n):$$"
what="hub measurement"
expected_secs=3600
wait_secs=14400
while [[ $# -gt 0 ]]; do
  case "$1" in
  --shared)
    mode=shared
    shift
    ;;
  --owner)
    owner="$2"
    shift 2
    ;;
  --what)
    what="$2"
    shift 2
    ;;
  --expected-secs)
    expected_secs="$2"
    shift 2
    ;;
  --wait-secs)
    wait_secs="$2"
    shift 2
    ;;
  --)
    shift
    break
    ;;
  *)
    echo "bench-slot.sh: unknown option: $1" >&2
    exit 2
    ;;
  esac
done
[[ $# -gt 0 ]] || {
  echo "bench-slot.sh: no command" >&2
  exit 2
}

lock="$dir/bench.lock"
slot="$dir/slot"
if [[ ! -e $lock ]]; then
  exec "$@"
fi

if [[ $mode == shared ]]; then
  exec flock -o -s -w "$wait_secs" -E 75 "$lock" "$@"
fi

# Whether the slot's claim is this owner's (a plain prefix match on its line).
ours() {
  local line=""
  IFS= read -r line <"$slot" 2>/dev/null || true
  [[ $line == "owner=$owner "* ]]
}

# Wait for the slot: empty, or already ours.
waited=0
while [[ -s $slot ]] && ! ours; do
  if ((waited >= wait_secs)); then
    echo "bench-slot.sh: the hub bench slot is still claimed after ${wait_secs}s: $(cat "$slot")" >&2
    exit 75
  fi
  ((waited == 0)) && echo "bench-slot.sh: waiting for the hub bench slot: $(cat "$slot")" >&2
  sleep 5
  waited=$((waited + 5))
done

release() { if ours; then : >"$slot"; fi; }
trap release EXIT
now="$(date -u +%FT%TZ)"
end="$(date -u -d "+${expected_secs} seconds" +%FT%TZ)"
printf 'owner=%s start=%s expected_end=%s what=%s\n' "$owner" "$now" "$end" "$what" >"$slot"

status=0
flock -o -x -w "$((wait_secs > waited ? wait_secs - waited : 1))" -E 75 "$lock" "$@" || status=$?
if ((status == 75)); then
  echo "bench-slot.sh: gave up waiting for $lock (held by another measurement)" >&2
fi
exit "$status"
