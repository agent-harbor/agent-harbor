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
  echo "ERROR: cargo nextest list for nextest_resource_config_tests failed (exit $status)." >&2
  echo "       log: $log ($(wc -c <"$log") bytes)" >&2
  exit "$status"
fi
binary=$(grep -o '"binary-path":"[^"]*"' "$log.json" | sed 's/^"binary-path":"//; s/"$//' |
  grep -E '/nextest_resource_config_tests-[^/]*$' | tail -n 1)
if [[ -z "$binary" || ! -x "$binary" ]]; then
  echo "ERROR: no nextest_resource_config_tests binary in $log.json." >&2
  exit 1
fi

"$binary" --ignored --exact prebuild_nested_cargo_catalog_targets >>"$log" 2>&1 || status=$?
if [[ $status -ne 0 ]]; then
  echo "ERROR: prebuilding the nested-cargo catalog targets failed (exit $status)." >&2
  echo "       log: $log ($(wc -c <"$log") bytes)" >&2
  tail -n 40 "$log" >&2
  exit "$status"
fi
