#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Nextest setup script — build the command-trace shim once per run and hand
# its path to the tests in `AH_CMDTRACE_SHIM`.
#
# The exec-time veto (specs/Agent-Safety-Prompts.md § "Exec-time veto") lives
# in the shim, so the tests that measure it have to load the real artifact.
# Two of them are in packages that do NOT build it:
#
#   * `crates/ah-recorder/tests/enforcement_self_test.rs` — `ah-recorder` has
#     no dependency on the shim at all, and must not grow one: the shim is a
#     cdylib loaded by `LD_PRELOAD`, not a library anything links;
#   * `crates/ah-command-trace-shim/tests/exec_check.rs` — `cargo nextest run
#     -p ah-command-trace-shim` does build the cdylib, so that one would work
#     without this script; it still prefers `AH_CMDTRACE_SHIM` so both tests
#     load the same artifact.
#
# Same shape as `build-sbx-helper-for-tests.sh`: the artifact is produced in
# the setup phase, outside any per-test timeout, off Cargo's package-cache
# lock, and only when a test that needs it is selected. The tests keep their
# own search of the target directory as the fallback for a plain `cargo test`.

set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

log_dir="$root/target/test-logs"
mkdir -p "$log_dir"
log="$log_dir/build-cmdtrace-shim-$$.log"

status=0
cargo build -p ah-command-trace-shim \
  --message-format=json-render-diagnostics >"$log.json" 2>"$log" || status=$?
if [[ $status -ne 0 ]]; then
  echo "ERROR: cargo build -p ah-command-trace-shim failed (exit $status)." >&2
  echo "       build log: $log ($(wc -c <"$log") bytes)" >&2
  exit "$status"
fi

# A cdylib is reported in `filenames`, not `executable`. Pick the one whose
# name is the shim's own artifact on this platform (`ah_command_trace_shim`,
# never the SBI static-injection shim, which shares the stem).
shim=$(tr ',' '\n' <"$log.json" |
  sed -n 's/.*"\(\/[^"]*\(lib\)\?ah_command_trace_shim\.\(so\|dylib\|dll\)\)".*/\1/p' |
  tail -n 1)
if [[ -z "$shim" || ! -f "$shim" ]]; then
  echo "ERROR: cargo build -p ah-command-trace-shim reported no shim artifact." >&2
  echo "       cargo JSON: $log.json ($(wc -c <"$log.json") bytes)" >&2
  exit 1
fi
rm -f "$log" "$log.json"

if [[ -n "${NEXTEST_ENV:-}" ]]; then
  echo "AH_CMDTRACE_SHIM=$shim" >>"$NEXTEST_ENV"
else
  echo "AH_CMDTRACE_SHIM=$shim"
fi
