#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Nextest setup script — build `sbx-helper` once per run and hand its path to
# the tests in `AH_SBX_HELPER_BIN`.
#
# `tests/safety-harness` launches every sandboxed workload through
# `sbx-helper --static-mode` (defence layer 2 of
# specs/Agent-Safety-Prompts.md § Testing) and deliberately BUILDS the helper
# rather than trusting whatever binary is already on disk, so a stale one (say
# one predating `--ro-bind`) can never stand in for the real thing. Doing that
# build from inside `ah_safety_harness::resolve_sbx_helper` made every test in
# the package pay for it: `sbx-helper` is a separate workspace member, so
# `cargo nextest run -p ah-safety-harness` does not build it, and on a cold
# tree the nested `cargo build` ran inside the FIRST test's time budget while
# the other 20 blocked on Cargo's package-cache lock. All 21 timed out at the
# default profile's 60s in `just test-in-vm` on 2026-10-18 (the host runs had
# missed it: `--profile single` allows 600s, and the host's helper was already
# built, making the nested build a no-op). With the helper pre-built the whole
# package runs in 2.5s, slowest test 2.3s.
#
# Same rationale, and same shape, as `build-mock-tui-dashboard` and
# `build-loop-driver` in `.config/nextest.toml`: a runtime artifact a test
# needs is produced in the setup phase, outside the per-test timeout, and only
# when a test that needs it is selected.
#
# `resolve_sbx_helper` keeps its own build as the fallback, so a plain
# `cargo test -p ah-safety-harness` (no nextest, no setup script) still works.

set -euo pipefail

# Nextest runs setup scripts with the workspace root as the working directory;
# be explicit so the script also works when invoked by hand.
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

log_dir="$root/target/test-logs"
mkdir -p "$log_dir"
log="$log_dir/build-sbx-helper-$$.log"

# `--message-format=json` puts one artifact record per line on stdout and the
# rendered diagnostics on stderr. The record's `executable` field is the exact
# path of the built binary, which beats re-deriving it from CARGO_TARGET_DIR
# and the profile directory name.
status=0
cargo build -p sbx-helper --bin sbx-helper \
  --message-format=json-render-diagnostics >"$log.json" 2>"$log" || status=$?
if [[ $status -ne 0 ]]; then
  echo "ERROR: cargo build -p sbx-helper failed (exit $status)." >&2
  echo "       build log: $log ($(wc -c <"$log") bytes)" >&2
  exit "$status"
fi

# Build-script artifacts carry an `executable` too (`.../build-script-build`),
# so select by file name rather than by position in the stream.
helper=$(sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' "$log.json" |
  grep -E '/sbx-helper$' | tail -n 1)
if [[ -z "$helper" || ! -x "$helper" ]]; then
  echo "ERROR: cargo build -p sbx-helper reported no executable artifact." >&2
  echo "       cargo JSON: $log.json ($(wc -c <"$log.json") bytes)" >&2
  exit 1
fi
rm -f "$log" "$log.json"

if [[ -n "${NEXTEST_ENV:-}" ]]; then
  echo "AH_SBX_HELPER_BIN=$helper" >>"$NEXTEST_ENV"
else
  # Invoked by hand: print the assignment so a caller can export it.
  echo "AH_SBX_HELPER_BIN=$helper"
fi
