#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Nextest setup script: build, once per run and outside the per-test timeout,
# the test targets that `cargo-test-catalog`'s `e2e_*` tests list through a
# nested `cargo nextest list` / `show-config`.
#
# Those four tests resolve nextest groups against real test binaries:
# `ah-cli`'s lib tests, `ah-command-trace-e2e-tests`' `passthrough_recorder`,
# `ah-vm-recipe`'s `agent_harbor_recipe` and the shared-pgcrypto targets. A
# nested `cargo nextest list` builds whatever of those is stale first. Inside a
# full `just test-rust` the outer build has already made them, so the nested
# call is a fingerprint check. In `cargo nextest run -p cargo-test-catalog`
# nothing has, and the first of them paid a cold `ah-cli` test build against
# its own budget: on 2026-10-27 at load ~140, two of them were killed at 600s
# while compiling, and the pgcrypto one took 62s. Here, cold, the same builds
# took 46 minutes at load ~120 (2026-10-28, hms); warm, about two minutes of
# fingerprint checks.
#
# The commands are not repeated here. The ignored test
# `prebuild_nested_cargo_catalog_targets` runs the very invocations the four
# tests run (same functions, same arguments, same environment), so this
# script cannot drift from them.

set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

log_dir="${CARGO_TARGET_DIR:-$root/target}/test-logs"
mkdir -p "$log_dir"
log="$log_dir/prebuild-nested-cargo-catalog-targets-$$.log"

# `cargo test` is disabled in the dev shell (`dev-bin/cargo`), so run the test
# binary itself; `cargo nextest list` builds it if needed and names it.
status=0
cargo nextest list --cargo-quiet --offline --list-type binaries-only --message-format json \
  -p cargo-test-catalog --test nextest_resource_config_tests >"$log.json" 2>"$log" || status=$?
if [[ $status -ne 0 ]]; then
  echo "WARNING: cargo nextest list for nextest_resource_config_tests failed (exit $status);" \
    "skipping the prebuild. log: $log" >&2
  exit 0
fi
binary=$(grep -o '"binary-path":"[^"]*"' "$log.json" | sed 's/^"binary-path":"//; s/"$//' |
  grep -E '/nextest_resource_config_tests-[^/]*$' | tail -n 1)
if [[ -z "$binary" || ! -x "$binary" ]]; then
  echo "WARNING: no nextest_resource_config_tests binary in $log.json; skipping the prebuild." >&2
  exit 0
fi

# Never fail the run. nextest cancels EVERY test when a setup script fails, so
# a prebuild that cannot finish (a cold build at load ~190 took longer than an
# hour on 2026-10-29) must not take the other 65 checks with it. On failure the
# four checks build what they need themselves, as they did before this script.
# The bound stops a wedged build; `timeout` signals its whole process group, so
# the nested cargo goes with the test binary. It is 6h, not the 2h it was,
# because a cold build is that long: after a platform submodule bump the
# prebuild took 5 936s at load ~50-100 and passed 7 213s at load 250-350 (hms,
# 2026-11-02). A bound below the work only hands it to the four checks, whose
# 600s budgets cannot finish it either, and they compile beside every other
# check instead of before them.
bound="${AH_PREBUILD_NESTED_CARGO_BOUND:-6h}"
timeout "$bound" "$binary" --ignored --exact --nocapture prebuild_nested_cargo_catalog_targets >>"$log" 2>&1 ||
  status=$?
if [[ $status -ne 0 ]]; then
  echo "WARNING: prebuilding the nested-cargo catalog targets failed (exit $status;" \
    "124 is the $bound bound); the e2e_* checks will build them themselves." >&2
  echo "         log: $log ($(wc -c <"$log") bytes)" >&2
  tail -n 40 "$log" >&2
fi
exit 0
