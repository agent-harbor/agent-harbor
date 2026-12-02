#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Nextest setup helper — build ONE binary of ONE other workspace package with
# `cargo build -p <package> --bin <binary>`, and hand its exact path to the
# tests in the environment variable the caller names.
#
# Usage:
#   scripts/build-package-bin-for-tests.sh <package> <binary> <ENV_VAR>
#
# Two scripts in this directory build a helper a test needs, and they differ
# only in those three words, so the body lives here and each keeps its own
# rationale: `build-sbx-helper-for-tests.sh` (defence layer 2 on Linux) and
# the `build-macos-launcher` setup entry in `.config/nextest.toml` (defence
# layer 2 on macOS).
#
# This is deliberately NOT
# `build-workspace-binaries-for-tests.sh`, which builds with the whole
# workspace test build's package selection so it can reuse those artifacts.
# That is right for a binary the workspace build produces anyway (`ah`,
# `llm-api-proxy`); it is wrong for a small helper that a *focused* package
# run needs, where it would pull the entire test-binary selection in behind
# it. `cargo build -p <package> --bin <binary>` is what a focused run should
# pay for.
#
# Why a setup script at all: the artifact belongs to another workspace member,
# so `cargo nextest run -p <consumer>` does not build it. Building it from
# inside the consumer instead makes every test of the package pay for it —
# on a cold tree the nested `cargo build` runs inside the FIRST test's time
# budget while the others block on Cargo's package-cache lock. All 21 tests of
# `ah-safety-harness` timed out that way in the `just test-in-vm` guest on
# 2026-10-18. The consumers keep their own build as the fallback, so a plain
# `cargo test` with no setup script still works.

set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: $0 <package> <binary> <ENV_VAR>" >&2
  exit 64
fi
package=$1
binary=$2
env_var=$3

# Nextest runs setup scripts with the workspace root as the working directory;
# be explicit so the script also works when invoked by hand.
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

log_dir="$root/target/test-logs"
mkdir -p "$log_dir"
log="$log_dir/build-$binary-$$.log"

# `--message-format=json` puts one artifact record per line on stdout and the
# rendered diagnostics on stderr. The record's `executable` field is the exact
# path of the built binary, which beats re-deriving it from CARGO_TARGET_DIR
# and the profile directory name.
status=0
cargo build -p "$package" --bin "$binary" \
  --message-format=json-render-diagnostics >"$log.json" 2>"$log" || status=$?
if [[ $status -ne 0 ]]; then
  echo "ERROR: cargo build -p $package --bin $binary failed (exit $status)." >&2
  echo "       build log: $log ($(wc -c <"$log") bytes)" >&2
  exit "$status"
fi

# Build-script artifacts carry an `executable` too (`.../build-script-build`),
# so select by file name rather than by position in the stream.
built=$(sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' "$log.json" |
  grep -E "/${binary}\$" | tail -n 1)
if [[ -z "$built" || ! -x "$built" ]]; then
  echo "ERROR: cargo build -p $package reported no executable artifact for $binary." >&2
  echo "       cargo JSON: $log.json ($(wc -c <"$log.json") bytes)" >&2
  exit 1
fi
rm -f "$log" "$log.json"

if [[ -n "${NEXTEST_ENV:-}" ]]; then
  echo "$env_var=$built" >>"$NEXTEST_ENV"
else
  # Invoked by hand: print the assignment so a caller can export it.
  echo "$env_var=$built"
fi
