#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Warn (never fail) when the clippy hook's dep-info workaround is no longer
# needed or no longer matches what the toolchain records.
#
# Usage: scripts/hooks/check-clippy-depinfo-workaround.sh
#        scripts/hooks/check-clippy-depinfo-workaround.sh --depinfo <file.d>
#        scripts/hooks/check-clippy-depinfo-workaround.sh --value <encoding>
#
# The workaround and the arguments it is derived from live in
# scripts/hooks/clippy-lint-args.sh, which says why it exists; the issue is
# issues/2026-12-04-under-no-deps-clippy-records-clippy-args-as-linux-so-every-run-re-checks-path-dependencies.org.
#
# Without arguments it builds a throwaway workspace in a temporary directory
# (crate `probe_top` depending on path crate `probe_dep`, with its own target
# directory), and runs `cargo clippy -p probe_top` twice with the hook's clippy
# arguments and the hook's workaround variable. Then it reads:
#
#   - the dep-info of `probe_dep`, the non-primary crate. If it records
#     `CLIPPY_ARGS`, the toolchain is fixed and the workaround can go. If it
#     records neither `CLIPPY_ARGS` nor the workaround's exact name and value,
#     the workaround no longer matches.
#   - the second run. A crate it re-checks means the workaround no longer
#     keeps repeated runs warm.
#
# `--depinfo <file>` reads only that dep-info file, built by nothing.
# `--value <encoding>` replaces the workaround's value, to show what a wrong
# one does; only the tests use it. Either way the exit status is 0: this is a
# notice for whoever changes the toolchain pin or the hook, not a gate.

set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=clippy-lint-args.sh
. "$here/clippy-lint-args.sh"

prefix="clippy-depinfo-workaround"
var="$CLIPPY_DEPINFO_WORKAROUND_VAR"
value="$CLIPPY_DEPINFO_WORKAROUND_VALUE"
depinfo=""

while [ "$#" -gt 0 ]; do
  case "$1" in
  --depinfo)
    depinfo="${2:-}"
    shift 2 || shift
    ;;
  --value)
    value="${2:-}"
    shift 2 || shift
    ;;
  *)
    echo "$prefix: WARNING: unknown argument $1; nothing checked" >&2
    exit 0
    ;;
  esac
done

# classify_depinfo <file>: prints `fixed`, `matched` or `drifted`.
classify_depinfo() {
  if grep -q '^# env-dep:CLIPPY_ARGS=' "$1"; then
    echo fixed
  elif grep -qxF "# env-dep:$var=$value" "$1"; then
    echo matched
  else
    echo drifted
  fi
}

# report_depinfo <file>: prints the warning its verdict calls for, if any, and
# returns 1 when it printed one.
report_depinfo() {
  case "$(classify_depinfo "$1")" in
  fixed)
    echo "$prefix: WARNING: the toolchain now records CLIPPY_ARGS for a non-primary crate under --no-deps, so the workaround is no longer needed: remove it (scripts/hooks/clippy-lint-args.sh and the env prefix in the clippy hook entry)"
    return 1
    ;;
  drifted)
    echo "$prefix: WARNING: the dep-info of a non-primary crate records neither CLIPPY_ARGS nor $var=$value, so the workaround no longer matches what the toolchain records; its env-dep lines:"
    grep '^# env-dep:' "$1" | sed "s/^/$prefix:   /"
    return 1
    ;;
  esac
  return 0
}

if [ -n "$depinfo" ]; then
  if [ ! -r "$depinfo" ]; then
    echo "$prefix: WARNING: cannot read $depinfo; nothing checked"
  else
    report_depinfo "$depinfo"
  fi
  exit 0
fi

if ! command -v cargo >/dev/null 2>&1; then
  echo "$prefix: WARNING: no cargo on PATH (run inside the dev shell); nothing checked"
  exit 0
fi

work="$(mktemp -d "${TMPDIR:-/tmp}/clippy-depinfo-check.XXXXXX")" || {
  echo "$prefix: WARNING: cannot create a temporary directory; nothing checked"
  exit 0
}
trap 'rm -rf -- "${work:?}"' EXIT

mkdir -p "$work/probe_top/src" "$work/probe_dep/src"
cat >"$work/Cargo.toml" <<'EOF'
[workspace]
members = ["probe_top", "probe_dep"]
resolver = "2"
EOF
cat >"$work/probe_dep/Cargo.toml" <<'EOF'
[package]
name = "probe_dep"
version = "0.0.0"
edition = "2021"
publish = false
EOF
cat >"$work/probe_top/Cargo.toml" <<'EOF'
[package]
name = "probe_top"
version = "0.0.0"
edition = "2021"
publish = false

[dependencies]
probe_dep = { path = "../probe_dep" }
EOF
printf '%s\n' '/// A dependency for the probe.' 'pub fn value() -> u32 {' '    1' '}' >"$work/probe_dep/src/lib.rs"
printf '%s\n' '/// The probe.' 'pub fn value() -> u32 {' '    probe_dep::value() + 1' '}' >"$work/probe_top/src/lib.rs"

# One clippy run as the hook makes it, in the throwaway workspace: its own
# target directory (the dev shell exports a shared CARGO_TARGET_DIR), no
# incremental cache (as in the hook), and the workaround variable set for this
# command only.
run_clippy() {
  (cd "$work" && env -u CARGO_BUILD_TARGET_DIR CARGO_TARGET_DIR="$work/target" CARGO_INCREMENTAL=0 \
    "$var=$value" \
    cargo clippy --offline -p probe_top "${CLIPPY_HOOK_CARGO_ARGS[@]}" -- "${CLIPPY_HOOK_LINT_ARGS[@]}")
}

for run in 1 2; do
  if ! run_clippy >"$work/run$run.log" 2>&1; then
    echo "$prefix: WARNING: clippy run $run on the probe workspace failed; nothing checked. Its output:"
    sed "s/^/$prefix:   /" "$work/run$run.log"
    exit 0
  fi
done

# clippy writes `probe_dep-<hash>.d` next to the metadata it checks.
found="$(ls -t "$work"/target/debug/deps/probe_dep-*.d 2>/dev/null | head -n 1)"
warned=0
if [ -z "$found" ]; then
  echo "$prefix: WARNING: clippy wrote no dep-info for probe_dep; the dep-info check did not run"
  warned=1
else
  report_depinfo "$found" || warned=1
fi

rechecked="$(grep -E '^[[:space:]]*(Checking|Compiling) ' "$work/run2.log" | sed 's/^[[:space:]]*//' | tr '\n' ';')"
if [ -n "$rechecked" ]; then
  echo "$prefix: WARNING: a second clippy run with nothing changed re-checked crates despite the workaround ($rechecked), so the workaround no longer keeps clippy warm; see scripts/hooks/clippy-lint-args.sh"
  warned=1
fi

if [ "$warned" = 0 ]; then
  echo "$prefix: OK: the toolchain still records CLIPPY_ARGS as $var for non-primary crates, and with the workaround a second clippy run re-checks nothing"
fi
exit 0
