#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Nextest setup script — build the named binaries of OTHER workspace packages
# that a test runs, once per run, and hand each path to the tests as
# `AH_TEST_WORKSPACE_BIN_<name>` (`-` spelled `_`, as nextest's environment
# file requires: `AH_TEST_WORKSPACE_BIN_llm_api_proxy`).
#
# Usage (from `.config/nextest.toml`):
#   command = ['bash', 'scripts/build-workspace-binaries-for-tests.sh', 'llm-api-proxy']
#
# Why: Cargo builds and names (`CARGO_BIN_EXE_<name>`) only the binaries of the
# package under test. A test that runs another package's binary depends on
# that package as a library at most, so `cargo nextest run -p <pkg>` (and
# `just test-rust-package-focused <pkg>`) neither builds the binary nor
# rebuilds it after its sources change. A lookup in the target directory then
# finds whatever an earlier build left there, and the test judges old code
# without any sign of it. The tests read the variable this script exports
# through `ah_test_paths::require_workspace_binary`, which fails loudly when
# it is missing rather than falling back to the target directory.
#
# Feature set: the binaries are built with the SAME package selection as
# `just build-rust-test-binaries` (`CARGO_BUILD_RUST_TEST_BINARIES_PLATFORM`),
# restricted by `--bin`. Cargo resolves features over the selected packages,
# and a `--bin` filter does not pull in dev-dependencies (a plain `cargo
# build` does not either), so the selection resolves exactly as the workspace
# test build does and reuses its artifacts: a no-op when that build is
# current, an incremental rebuild of what changed otherwise. `cargo build -p
# <package>` alone resolves a different feature set, recompiles most of the
# dependency graph the first time, and overwrites the binary
# `build-rust-test-binaries` left, so the two builds would keep relinking it.
# For the same reason this is the ONLY setup script that builds a given
# binary: every test that runs another package's `ah` (the command-trace e2e
# tests, `ah-tui`'s account limits hub test) takes it from here, and relies on
# the selection's `ah-cli/account-limits-test-support`.
# The profile is the caller's: nextest runs this with the environment of the
# `just` recipe (`CARGO_DEBUG_ENV`).
#
# Same shape as `build-standalone-cli-binaries-for-tests.sh`: the build runs
# in the setup phase, outside the per-test timeout and off Cargo's
# package-cache lock, and only when a test that needs it is selected.

set -euo pipefail

if [[ $# -eq 0 ]]; then
  echo "usage: $0 <bin>..." >&2
  exit 64
fi
bins=("$@")

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

# The workspace test build's package selection (and its `--features`). The
# value is a list of cargo arguments with no quoted words (`just --evaluate`
# prints it verbatim), so splitting it on whitespace is intended; `read -a`
# does that without also expanding glob characters.
selection=$(just --evaluate CARGO_BUILD_RUST_TEST_BINARIES_PLATFORM)
args=()
read -r -a args <<<"$selection"
if [[ ${#args[@]} -eq 0 ]]; then
  echo "ERROR: just --evaluate CARGO_BUILD_RUST_TEST_BINARIES_PLATFORM printed nothing." >&2
  exit 1
fi
for bin in "${bins[@]}"; do
  args+=(--bin "$bin")
done

log_dir="$root/target/test-logs"
mkdir -p "$log_dir"
log="$log_dir/build-workspace-binaries-$$.log"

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
  # A Windows path arrives JSON-escaped (`C:\\a\\b.exe`): unescape the
  # backslashes, and accept either separator before the name.
  path=$(sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' "$log.json" |
    sed 's/\\\\/\\/g' |
    grep -E "[/\\\\]${bin}(\\.exe)?\$" | tail -n 1 || true)
  if [[ -z "$path" || ! -f "$path" ]]; then
    echo "ERROR: cargo build reported no executable artifact for $bin." >&2
    echo "       cargo JSON: $log.json ($(wc -c <"$log.json") bytes)" >&2
    exit 1
  fi
  assignments+=("AH_TEST_WORKSPACE_BIN_${bin//-/_}=${path}")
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
