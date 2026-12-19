#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# `just build-loop-driver` must leave ah-lib/ untouched when nothing in it
# changed, and must still restore outputs that were deleted.
#
# Why: crates/ah-lib-loader embeds all of ah-lib/ (dist/ included) and its
# build script reruns on `cargo:rerun-if-changed=../../ah-lib`, an mtime check
# over the whole tree. A plain `tsc` rewrites every file of ah-lib/dist/ on
# each run, so every run made ah-lib-loader and every crate above it
# (ah-agents, ah-rest-server, llm-api-proxy, ah) stale, and the nextest setup
# scripts that build llm-api-proxy and ah recompiled that graph inside their
# 1200 s limit (issues/2026-11-24-the-llm-api-proxy-setup-script-recompiles-
# ah-lib-loader-and-its-dependents-on-every-package-run.org).
#
# Cases, all through the real recipe and the real TypeScript compiler:
# 1. After one run, ah-lib/dist/ holds compiled JavaScript (the guard that
#    keeps case 2 from passing on an empty tree).
# 2. A second run with no source change rewrites no file under ah-lib/
#    (node_modules/ aside). Falsifying mutation: drop `-b` from the recipe's
#    `cd ah-lib && ... tsc -b` line and every file of dist/ is listed.
# 3. A deleted output is re-emitted by the next run. Falsifying mutation:
#    replace `-b` with `--incremental` (ah-lib/tsconfig.json names the build
#    state file), which skips the emit because its build state still says the
#    output is current, and this case fails.
#
# It runs in this checkout because the recipe is what is under test; it writes
# only ah-lib/dist/ and the build state in node_modules/.cache/, the ignored
# outputs the recipe writes in normal use. After trying a mutation, remove both
# (`rm -rf node_modules/.cache/ah-lib ah-lib/dist`): the mutated compile leaves
# build state that `tsc -b` then trusts, and the next runs fail until it is gone.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
cd "$REPO_ROOT"

failures=0
fail() {
  echo "FAIL: $*" >&2
  failures=$((failures + 1))
}

# Every file under ah-lib/ newer than $1, node_modules/ excluded.
newer_than() {
  find ah-lib -path ah-lib/node_modules -prune -o -type f -newer "$1" -print
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

just build-loop-driver >"$work/run1.log" 2>&1 || {
  cat "$work/run1.log" >&2
  echo "FAIL: just build-loop-driver failed" >&2
  exit 1
}

# Case 1.
mapfile -t compiled < <(find ah-lib/dist -type f -name '*.js' 2>/dev/null | sort)
if ((${#compiled[@]} == 0)); then
  fail "case 1: ah-lib/dist/ holds no compiled JavaScript after a run"
  exit 1
fi
echo "case 1: ah-lib/dist/ holds ${#compiled[@]} JavaScript file(s)"

# Case 2. The marker is older than anything the second run could write: the
# sleep covers file systems with one-second mtimes.
marker="$work/marker"
touch "$marker"
sleep 1
just build-loop-driver >"$work/run2.log" 2>&1 || {
  cat "$work/run2.log" >&2
  echo "FAIL: the second just build-loop-driver failed" >&2
  exit 1
}
mapfile -t rewritten < <(newer_than "$marker")
if ((${#rewritten[@]} > 0)); then
  fail "case 2: a run with no source change rewrote ${#rewritten[@]} file(s) under ah-lib/, e.g. ${rewritten[0]}"
else
  echo "case 2: a run with no source change rewrote nothing under ah-lib/"
fi

# Case 3.
victim="${compiled[0]}"
rm -f "$victim"
just build-loop-driver >"$work/run3.log" 2>&1 || {
  cat "$work/run3.log" >&2
  echo "FAIL: the third just build-loop-driver failed" >&2
  exit 1
}
if [[ -f "$victim" ]]; then
  echo "case 3: the deleted $victim was re-emitted"
else
  fail "case 3: the deleted $victim was not re-emitted"
fi

if ((failures > 0)); then
  echo "$failures case(s) failed" >&2
  exit 1
fi
echo "PASS: build-loop-driver keeps ah-lib/ stable and restores deleted outputs"
