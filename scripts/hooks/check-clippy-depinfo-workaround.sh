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
# scripts/hooks/clippy-lint-args.sh, which says why it exists; the issues are
# issues/2026-12-04-under-no-deps-clippy-records-clippy-args-as-linux-so-every-run-re-checks-path-dependencies.org
# and issues/2026-12-15-clippy-records-clippy-args-under-names-other-than-linux-so-the-depinfo-workaround-misses-some-crates.org.
#
# Without arguments it builds a throwaway workspace in a temporary directory,
# with its own target directory: crate `probe_top` depending on two path
# crates, `probe_dep` (no features) and `probe_feat` (two features enabled).
# The affected toolchain records the clippy arguments of those two under
# different names, so no single fixed name passes for the workaround. It runs
# `cargo clippy -p probe_top` twice with the hook's clippy arguments, each time
# with the variables the hook's workaround derives from the probe's target
# directory, as the hook derives them from its own. Then it reads:
#
#   - the dep-info of the non-primary crates. If every one records
#     `CLIPPY_ARGS`, the toolchain is fixed and the workaround can go. If one
#     records the hook's value under no name the workaround sets, the
#     workaround no longer matches.
#   - the second run. A crate it re-checks means the workaround no longer
#     keeps repeated runs warm.
#
# When it warns about nothing, it names the variables the workaround set.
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

# classify_depinfo <file>: prints `fixed`, `matched` or `drifted`. `matched`
# means the file records the value under a name the workaround sets, as the
# hook would set it with this file in its target directory.
classify_depinfo() {
  local name
  if grep -q '^# env-dep:CLIPPY_ARGS=' "$1"; then
    echo fixed
    return
  fi
  while IFS= read -r name; do
    if clippy_depinfo_workaround_may_set "$name"; then
      echo matched
      return
    fi
  done < <(clippy_depinfo_recorded_names "$value" "$1")
  echo drifted
}

# report_depinfo <file>...: prints the warnings their verdicts call for, if
# any, and returns 1 when it printed one. The "no longer needed" warning is
# printed once, and only when every file records CLIPPY_ARGS.
report_depinfo() {
  local file fixed=0 total=0 warned=0
  for file in "$@"; do
    total=$((total + 1))
    case "$(classify_depinfo "$file")" in
    fixed) fixed=$((fixed + 1)) ;;
    drifted)
      echo "$prefix: WARNING: the dep-info of a non-primary crate ($(basename "$file")) records $value neither as CLIPPY_ARGS nor under a name the workaround sets, so the workaround no longer matches what the toolchain records; its env-dep lines:"
      grep '^# env-dep:' "$file" | sed "s/^/$prefix:   /"
      warned=1
      ;;
    esac
  done
  if [ "$total" -gt 0 ] && [ "$fixed" = "$total" ]; then
    echo "$prefix: WARNING: the toolchain now records CLIPPY_ARGS for a non-primary crate under --no-deps, so the workaround is no longer needed: remove it (scripts/hooks/clippy-lint-args.sh and the env prefix in the clippy hook entry)"
    warned=1
  fi
  return "$warned"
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

mkdir -p "$work/probe_top/src" "$work/probe_dep/src" "$work/probe_feat/src"
cat >"$work/Cargo.toml" <<'EOF'
[workspace]
members = ["probe_top", "probe_dep", "probe_feat"]
resolver = "2"
EOF
cat >"$work/probe_dep/Cargo.toml" <<'EOF'
[package]
name = "probe_dep"
version = "0.0.0"
edition = "2021"
publish = false
EOF
# The session that compiles it interns its two features before the target's
# cfg values, which moves the name the affected toolchain records its clippy
# arguments under.
cat >"$work/probe_feat/Cargo.toml" <<'EOF'
[package]
name = "probe_feat"
version = "0.0.0"
edition = "2021"
publish = false

[features]
first = []
second = []
EOF
cat >"$work/probe_top/Cargo.toml" <<'EOF'
[package]
name = "probe_top"
version = "0.0.0"
edition = "2021"
publish = false

[dependencies]
probe_dep = { path = "../probe_dep" }
probe_feat = { path = "../probe_feat", features = ["first", "second"] }
EOF
printf '%s\n' '/// A dependency for the probe.' 'pub fn value() -> u32 {' '    1' '}' >"$work/probe_dep/src/lib.rs"
cp "$work/probe_dep/src/lib.rs" "$work/probe_feat/src/lib.rs"
printf '%s\n' '/// The probe.' 'pub fn value() -> u32 {' '    probe_dep::value() + probe_feat::value()' '}' >"$work/probe_top/src/lib.rs"

# One clippy run as the hook makes it, in the throwaway workspace: its own
# target directory (the dev shell exports a shared CARGO_TARGET_DIR), no
# incremental cache (as in the hook), and the workaround's variables, derived
# from that target directory as the hook derives them from its own, set for
# this command only.
run_clippy() {
  clippy_depinfo_workaround_env "$work/target" "$value"
  (cd "$work" && env -u CARGO_BUILD_TARGET_DIR CARGO_TARGET_DIR="$work/target" CARGO_INCREMENTAL=0 \
    ${CLIPPY_DEPINFO_WORKAROUND_ENV[@]+"${CLIPPY_DEPINFO_WORKAROUND_ENV[@]}"} \
    cargo clippy --offline -p probe_top "${CLIPPY_HOOK_CARGO_ARGS[@]}" -- "${CLIPPY_HOOK_LINT_ARGS[@]}")
}

for run in 1 2; do
  # Not in a subshell: the arrays it sets name what the second run set.
  if ! run_clippy >"$work/run$run.log" 2>&1; then
    echo "$prefix: WARNING: clippy run $run on the probe workspace failed; nothing checked. Its output:"
    sed "s/^/$prefix:   /" "$work/run$run.log"
    exit 0
  fi
done

# clippy writes `<crate>-<hash>.d` next to the metadata it checks.
warned=0
found=()
for crate in probe_dep probe_feat; do
  file="$(ls -t "$work"/target/debug/deps/"$crate"-*.d 2>/dev/null | head -n 1)"
  if [ -z "$file" ]; then
    echo "$prefix: WARNING: clippy wrote no dep-info for $crate; its dep-info check did not run"
    warned=1
  else
    found+=("$file")
  fi
done
if [ "${#found[@]}" -gt 0 ]; then
  report_depinfo "${found[@]}" || warned=1
fi

rechecked="$(grep -E '^[[:space:]]*(Checking|Compiling) ' "$work/run2.log" | sed 's/^[[:space:]]*//' | tr '\n' ';')"
if [ -n "$rechecked" ]; then
  echo "$prefix: WARNING: a second clippy run with nothing changed re-checked crates despite the workaround ($rechecked), so the workaround no longer keeps clippy warm; see scripts/hooks/clippy-lint-args.sh"
  warned=1
fi

if [ "$warned" = 0 ]; then
  set_names=""
  for assignment in ${CLIPPY_DEPINFO_WORKAROUND_ENV[@]+"${CLIPPY_DEPINFO_WORKAROUND_ENV[@]}"}; do
    set_names="${set_names:+$set_names }${assignment%%=*}"
  done
  echo "$prefix: OK: the toolchain still records CLIPPY_ARGS under other names for non-primary crates, and with the workaround (it set: ${set_names:-nothing}) a second clippy run re-checks nothing"
fi
exit 0
