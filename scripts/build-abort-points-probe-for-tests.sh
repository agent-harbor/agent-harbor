#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Nextest setup script — build `ah-session-subset`'s `abort_points_probe`
# example (a program linking the preparer crate) twice, in the
# `release-check` profile (the release configuration; see the root
# `Cargo.toml`) and in the dev profile (the test build), and hand both paths
# to `tests/wa3_abort_points_release.rs` and `tests/nsp3_abort_points_release.rs`:
#
#   AH_WA3_ABORT_PROBE_RELEASE=<release-check build>
#   AH_WA3_ABORT_PROBE_DEV=<dev build>
#
# Each artifact is accepted only when Cargo reports the profile it was built
# with: `debug_assertions` false and `opt_level` "3" for the release
# configuration, `debug_assertions` true for the test build. The cold
# release-check build compiles the crate's whole dependency graph once, so it
# runs here, in the setup phase, outside the per-test timeout, and only when
# that test is selected. The dev build reuses the test build's artifacts.

set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

log_dir="$root/target/test-logs"
mkdir -p "$log_dir"

# build <profile> <expected debug_assertions> <expected opt_level or ''> <var>
build() {
  local profile=$1 assertions=$2 opt=$3 var=$4
  local log="$log_dir/abort-points-probe-$profile-$$.log"
  local status=0
  cargo build --locked -p ah-session-subset --example abort_points_probe --profile "$profile" \
    --message-format=json-render-diagnostics >"$log.json" 2>"$log" || status=$?
  if [[ $status -ne 0 ]]; then
    echo "ERROR: cargo build --profile $profile of abort_points_probe failed (exit $status)." >&2
    echo "       build log: $log ($(wc -c <"$log") bytes)" >&2
    exit "$status"
  fi
  local found
  found=$(
    python3 -I - "$log.json" "$assertions" "$opt" <<'PY'
import json, sys
path, assertions, opt = sys.argv[1], sys.argv[2] == "true", sys.argv[3]
found = None
for line in open(path, encoding="utf-8"):
    try:
        message = json.loads(line)
    except ValueError:
        continue
    target = message.get("target") or {}
    if message.get("reason") != "compiler-artifact" or target.get("name") != "abort_points_probe":
        continue
    profile = message.get("profile") or {}
    if profile.get("debug_assertions") != assertions:
        sys.exit(f"abort_points_probe was built with debug_assertions={profile.get('debug_assertions')}")
    if opt and str(profile.get("opt_level")) != opt:
        sys.exit(f"abort_points_probe was built with opt_level={profile.get('opt_level')}")
    found = message.get("executable")
if not found:
    sys.exit("cargo reported no abort_points_probe executable")
print(found)
PY
  ) || {
    echo "ERROR: $profile build of abort_points_probe is not the one expected." >&2
    echo "       cargo JSON: $log.json ($(wc -c <"$log.json") bytes)" >&2
    exit 1
  }
  rm -f "$log" "$log.json"
  if [[ -n "${NEXTEST_ENV:-}" ]]; then
    echo "$var=$found" >>"$NEXTEST_ENV"
  else
    echo "$var=$found"
  fi
}

build release-check false 3 AH_WA3_ABORT_PROBE_RELEASE
build dev true '' AH_WA3_ABORT_PROBE_DEV
