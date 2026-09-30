#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Fail loudly when `cargo <subcommand>` would run a different tool than the dev
# environment provides.
#
# Usage: scripts/check-cargo-subcommand-toolchain.sh <subcommand>...
#        e.g. `... clippy`, `... fmt`, `... nextest`
#
# Why this exists. `cargo clippy` is not part of cargo: cargo runs the first
# `cargo-clippy` it finds, searching `$CARGO_HOME/bin` BEFORE PATH unless PATH
# already contains that exact directory
# (https://doc.rust-lang.org/cargo/reference/external-tools.html#custom-subcommands,
# `search_directories` in https://github.com/rust-lang/cargo/blob/0.95.0/src/bin/cargo/main.rs).
# A rustup install keeps proxies for its DEFAULT toolchain there, so on a host
# with one, `cargo clippy` ran clippy 0.1.98 while the pinned toolchain is
# 1.94 -- and the gate reported lints (`chunks_exact_to_as_chunks`) that the
# pinned toolchain does not have, with nothing in the output saying which clippy
# had run. `dev-bin/cargo` now makes the lookup follow PATH; this check is what
# turns any regression of that, or any other way of reaching a foreign tool,
# into an explicit failure instead of a confusing lint report.
#
# What is compared, for each <subcommand> X:
#   1. `cargo X --version` against `cargo-X X --version`, i.e. what cargo
#      dispatches to against the `cargo-X` PATH provides, invoked with the
#      exact argv cargo would pass it. Identical output means the same tool.
#   2. For `clippy` only, additionally against `rustc --version`: clippy is
#      built from the same rust-lang/rust commit as rustc, so its `0.1.N`
#      must match rustc's `1.N` and the commit hashes must agree where both
#      report one. Mismatched lints are the symptom this whole check is for.
#
# Exit status: 0 when everything matches, 1 on any mismatch, 2 on misuse.

set -uo pipefail

if [ "$#" -eq 0 ]; then
  echo "usage: $0 <cargo-subcommand>..." >&2
  exit 2
fi

failures=0

report_mismatch() {
  # $1 = headline, remaining = detail lines
  local headline="$1"
  shift
  {
    echo ""
    echo "=========================================================================="
    echo "ERROR: $headline"
    local line
    for line in "$@"; do
      echo "  $line"
    done
    echo ""
    echo "  cargo searches \$CARGO_HOME/bin (${CARGO_HOME:-~/.cargo}/bin) BEFORE PATH"
    echo "  for external subcommands unless PATH already lists that exact directory."
    echo "  dev-bin/cargo appends it to PATH so the dev environment's toolchain wins;"
    echo "  check that \`cargo\` resolves to dev-bin/cargo (command -v cargo) and that"
    echo "  the pinned toolchain precedes any rustup install on PATH."
    echo "=========================================================================="
    echo ""
  } >&2
  failures=$((failures + 1))
}

# First line of a command's output, CR-stripped (Windows tools print CRLF).
first_line() {
  "$@" 2>&1 | head -n 1 | tr -d '\r'
}

# Whole output, CR-stripped.
all_output() {
  "$@" 2>&1 | tr -d '\r'
}

# `rustc 1.94.0 (4a4ef493e 2026-03-02)` -> `94 4a4ef493e`
# `clippy 0.1.94 (4a4ef493e3 2026-03-02)` -> `94 4a4ef493e3`
# Missing parts come out empty; a hash is only emitted when it looks like one.
version_minor_and_hash() {
  local line="$1" prefix="$2"
  local rest minor hash="" hash_re='\(([0-9a-f]{7,40}) '
  rest="${line#* }"
  # `$prefix` is the major (and for clippy, `0.1`) part before the minor.
  case "$rest" in
  "$prefix".*) ;;
  *)
    printf '\n'
    return
    ;;
  esac
  minor="${rest#"$prefix".}"
  minor="${minor%%[!0-9]*}"
  if [[ "$line" =~ $hash_re ]]; then
    hash="${BASH_REMATCH[1]}"
  fi
  printf '%s %s\n' "$minor" "$hash"
}

check_clippy_against_rustc() {
  local clippy_line="$1" rustc_line clippy_parts rustc_parts
  rustc_line="$(first_line rustc --version)"
  clippy_parts="$(version_minor_and_hash "$clippy_line" "0.1")"
  rustc_parts="$(version_minor_and_hash "$rustc_line" "1")"
  local clippy_minor="${clippy_parts%% *}" clippy_hash="${clippy_parts#* }"
  local rustc_minor="${rustc_parts%% *}" rustc_hash="${rustc_parts#* }"
  if [ -z "$clippy_minor" ] || [ -z "$rustc_minor" ]; then
    report_mismatch "could not parse clippy/rustc versions" \
      "cargo clippy --version: $clippy_line" \
      "rustc --version:        $rustc_line"
    return
  fi
  local hash_mismatch=0
  if [ -n "$clippy_hash" ] && [ -n "$rustc_hash" ]; then
    local n=${#rustc_hash}
    [ ${#clippy_hash} -lt "$n" ] && n=${#clippy_hash}
    [ "${clippy_hash:0:n}" = "${rustc_hash:0:n}" ] || hash_mismatch=1
  fi
  if [ "$clippy_minor" != "$rustc_minor" ] || [ "$hash_mismatch" -ne 0 ]; then
    report_mismatch "cargo clippy is not the active rustc's clippy" \
      "cargo clippy --version: $clippy_line" \
      "rustc --version:        $rustc_line" \
      "rustc:  $(command -v rustc || echo '<not on PATH>')"
  fi
}

for sub in "$@"; do
  tool="cargo-$sub"
  if ! command -v "$tool" >/dev/null 2>&1; then
    report_mismatch "$tool is not on PATH" \
      "The dev environment is expected to provide it; \`cargo $sub\` would" \
      "otherwise run whatever \$CARGO_HOME/bin happens to hold."
    continue
  fi
  via_cargo="$(all_output cargo "$sub" --version)"
  via_path="$(all_output "$tool" "$sub" --version)"
  if [ "$via_cargo" != "$via_path" ]; then
    report_mismatch "\`cargo $sub\` does not run the dev environment's $tool" \
      "cargo $sub --version:    $(printf '%s' "$via_cargo" | head -n 1)" \
      "$tool $sub --version: $(printf '%s' "$via_path" | head -n 1)" \
      "cargo:        $(command -v cargo || echo '<not on PATH>')" \
      "$tool: $(command -v "$tool")"
    continue
  fi
  if [ "$sub" = "clippy" ]; then
    check_clippy_against_rustc "$(printf '%s' "$via_cargo" | head -n 1)"
  fi
done

[ "$failures" -eq 0 ] || exit 1
exit 0
