#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Nextest setup script — build the standalone binaries `ah-cli`'s parity tests
# run (`ah-fleetctl`, `ah-followerd`, `ah-access-pointd`) once per run and hand
# their paths to the tests as `CARGO_BIN_EXE_<name>` (with `_` for `-`).
#
# Cargo sets `CARGO_BIN_EXE_<name>` only for the package under test's own
# binaries, so `cargo nextest run -p ah-cli` neither builds these three (they
# belong to the packages of the same name) nor tells the tests where they are.
# `just` recipes cover that through `scripts/rust-test-binary-env.sh`; a bare
# nextest run did not, and the seven `*_help_*` parity tests failed on a binary
# that was never built (or ran one left over from an older build). Building
# them from inside the tests instead charged a cold `cargo build` to the first
# test's 60s budget while the others waited on Cargo's lock: all seven timed
# out that way on 2026-10-27 at load ~140.
#
# Same rationale, and same shape, as `build-sbx-helper` in
# `.config/nextest.toml`. The tests keep a build of their own as the fallback
# for a plain `cargo test` (`crates/ah-cli/tests/common/workspace_bin.rs`).

set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

bins=(ah-fleetctl ah-followerd ah-access-pointd)

log_dir="$root/target/test-logs"
mkdir -p "$log_dir"
log="$log_dir/build-standalone-cli-binaries-$$.log"

args=()
for bin in "${bins[@]}"; do
  # Each binary is the package of the same name's only binary target.
  args+=(-p "$bin" --bin "$bin")
done

status=0
cargo build "${args[@]}" \
  --message-format=json-render-diagnostics >"$log.json" 2>"$log" || status=$?
if [[ $status -ne 0 ]]; then
  echo "ERROR: cargo build ${args[*]} failed (exit $status)." >&2
  echo "       build log: $log ($(wc -c <"$log") bytes)" >&2
  exit "$status"
fi

assignments=()
for bin in "${bins[@]}"; do
  # Build-script artifacts carry an `executable` too, so select by file name.
  # On Windows the name follows a backslash, which cargo's JSON escapes.
  path=$(sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' "$log.json" |
    grep -E "[/\\\\]${bin}(\\.exe)?\$" | tail -n 1)
  path=${path//\\\\/\\}
  if [[ -z "$path" || ! -x "$path" ]]; then
    echo "ERROR: cargo build reported no executable artifact for $bin." >&2
    echo "       cargo JSON: $log.json ($(wc -c <"$log.json") bytes)" >&2
    exit 1
  fi
  # nextest's environment file takes only letters, digits and underscores in
  # a key, so `-` becomes `_` (`CARGO_BIN_EXE_ah_fleetctl`), the spelling
  # `tests/fleet-connectivity-harness-local` also reads.
  assignments+=("CARGO_BIN_EXE_${bin//-/_}=${path}")
done
rm -f "$log" "$log.json"

for assignment in "${assignments[@]}"; do
  if [[ -n "${NEXTEST_ENV:-}" ]]; then
    echo "$assignment" >>"$NEXTEST_ENV"
  else
    # Invoked by hand: print the assignment so a caller can export it.
    echo "$assignment"
  fi
done
