#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Nextest setup script — build the `ah` binary that another package's account
# limits tests run as real hub and workstation daemon processes (milestone
# AL43: `crates/ah-tui/tests/account_limits_page_hub.rs`), once per run, and
# hand its path to the tests as `AH_TEST_AH_BINARY`.
#
# Cargo sets `CARGO_BIN_EXE_ah` only for `ah-cli`'s own tests, so
# `cargo nextest run -p ah-tui` neither builds `ah` nor says where it is. The
# binary is built with `account-limits-test-support`, as `cargo test` builds
# it for `ah-cli`'s own fleet tests: its daemon collectors then call only a
# loopback fixture, never a real provider, and the fleet harness's device-id
# and clock overrides apply. Building it inside the test instead would charge
# a cold `cargo build` of `ah` to the test's budget. Same rationale, and same
# shape, as `build-standalone-cli-binaries` in `.config/nextest.toml`.

set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

log_dir="$root/target/test-logs"
mkdir -p "$log_dir"
log="$log_dir/build-ah-for-account-limits-tests-$$.log"

args=(-p ah-cli --bin ah --features account-limits-test-support)
status=0
cargo build "${args[@]}" \
  --message-format=json-render-diagnostics >"$log.json" 2>"$log" || status=$?
if [[ $status -ne 0 ]]; then
  echo "ERROR: cargo build ${args[*]} failed (exit $status)." >&2
  echo "       build log: $log ($(wc -c <"$log") bytes)" >&2
  exit "$status"
fi

# Build-script artifacts carry an `executable` too, so select by file name.
path=$(sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' "$log.json" |
  grep -E "/ah(\\.exe)?\$" | tail -n 1)
if [[ -z "$path" || ! -x "$path" ]]; then
  echo "ERROR: cargo build reported no executable artifact for ah." >&2
  echo "       cargo JSON: $log.json ($(wc -c <"$log.json") bytes)" >&2
  exit 1
fi
rm -f "$log" "$log.json"

assignment="AH_TEST_AH_BINARY=${path}"
if [[ -n "${NEXTEST_ENV:-}" ]]; then
  echo "$assignment" >>"$NEXTEST_ENV"
else
  # Invoked by hand: print the assignment so a caller can export it.
  echo "$assignment"
fi
