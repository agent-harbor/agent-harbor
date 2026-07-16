#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# check-static-shim-invariants.sh
#
# Guards the SBI-M1 invariant for `ah-command-trace-shim-static`: the injected
# static shim MUST be a zero-DT_NEEDED, zero-undefined-dynsym cdylib, otherwise
# it cannot load into a libc-less (static-pie / Go) target. See
# specs/Public/Static-Binary-Command-Interception.md (SBI-M1).
#
# It builds the release cdylib, then asserts via readelf:
#   1. DT_NEEDED count == 0
#   2. undefined dynamic symbols (excluding the mandatory null entry) == 0
#   3. an .init_array constructor is present (the ptrace bootstrap seam)
#   4. the constructor actually fires and emits its raw-write marker
#
# Usage:
#   scripts/check-static-shim-invariants.sh            # builds, then checks
#   scripts/check-static-shim-invariants.sh --no-build # checks existing artifact
#
# Wire-in: this is invoked by the `check-static-shim` Justfile recipe, which
# the workspace test suite calls. Run it under the resource guard:
#   direnv exec . scripts/run-test-suite.sh scripts/check-static-shim-invariants.sh

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CRATE="ah-command-trace-shim-static"
# Honour CARGO_TARGET_DIR so the check works when the build output is
# redirected (e.g. cross-arch CI running inside a VM with the repo mounted
# read-only). Falls back to the in-tree ${REPO_ROOT}/target default.
TARGET_DIR="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}"
SO="${TARGET_DIR}/release/libah_command_trace_shim_static.so"

do_build=1
if [[ "${1:-}" == "--no-build" ]]; then
  do_build=0
fi

# This foundation supports x86_64-linux and aarch64-linux (both carry an
# arch-specific raw-syscall trap: `syscall` vs `svc #0`).
uname_s="$(uname -s)"
uname_m="$(uname -m)"
if [[ "$uname_s" != "Linux" || ("$uname_m" != "x86_64" && "$uname_m" != "aarch64") ]]; then
  echo "check-static-shim: skipping on ${uname_s}/${uname_m} (x86_64/aarch64-linux only)"
  exit 0
fi

if [[ "$do_build" == "1" ]]; then
  echo "check-static-shim: building ${CRATE} (release)..."
  cargo build --release -p "${CRATE}"
fi

if [[ ! -f "$SO" ]]; then
  echo "check-static-shim: FAIL — artifact not found at ${SO}" >&2
  exit 1
fi

fail=0

# --- 1. DT_NEEDED must be zero -------------------------------------------------
needed_count="$(readelf -d "$SO" | grep -c 'NEEDED' || true)"
if [[ "$needed_count" -ne 0 ]]; then
  echo "check-static-shim: FAIL — ${needed_count} DT_NEEDED entries (must be 0):" >&2
  readelf -d "$SO" | grep 'NEEDED' >&2
  fail=1
else
  echo "check-static-shim: OK — 0 DT_NEEDED entries"
fi

# --- 2. No undefined dynamic symbols (ignore the mandatory index-0 null) ------
und_count="$(readelf --dyn-syms "$SO" | awk 'NR>3 && $7=="UND" && $8!="" {c++} END{print c+0}')"
if [[ "$und_count" -ne 0 ]]; then
  echo "check-static-shim: FAIL — ${und_count} undefined dynamic symbols (must be 0):" >&2
  readelf --dyn-syms "$SO" | awk 'NR>3 && $7=="UND" && $8!="" {print}' >&2
  fail=1
else
  echo "check-static-shim: OK — 0 undefined dynamic symbols"
fi

# --- 3. .init_array constructor present (ptrace DT_INIT_ARRAY seam) ------------
if readelf -d "$SO" | grep -q 'INIT_ARRAY'; then
  echo "check-static-shim: OK — .init_array constructor present"
else
  echo "check-static-shim: FAIL — no INIT_ARRAY (ctor seam missing)" >&2
  fail=1
fi

# --- 4. Constructor fires and emits its raw-write marker ----------------------
# Find a real 'true' EXECUTABLE (not the shell builtin) so ld.so honours
# LD_PRELOAD. `command -v` can report the builtin, so probe known paths first.
TRUE_BIN=""
for cand in /usr/bin/true /bin/true /run/current-system/sw/bin/true "$(type -P true 2>/dev/null || true)"; do
  if [[ -n "$cand" && -x "$cand" ]]; then
    TRUE_BIN="$cand"
    break
  fi
done
if [[ -n "$TRUE_BIN" && -x "$TRUE_BIN" ]]; then
  marker_out="$(LD_PRELOAD="$SO" "$TRUE_BIN" 2>&1 1>/dev/null || true)"
  if [[ "$marker_out" == *"SBI ctor ran"* ]]; then
    echo "check-static-shim: OK — ctor fired via .init_array (marker: 'SBI ctor ran')"
  else
    echo "check-static-shim: FAIL — ctor marker not observed (got: '${marker_out}')" >&2
    fail=1
  fi
else
  echo "check-static-shim: WARN — no 'true' binary to run the ctor-fires proof" >&2
fi

if [[ "$fail" -ne 0 ]]; then
  echo "check-static-shim: INVARIANT VIOLATED" >&2
  exit 1
fi
echo "check-static-shim: all SBI-M1 invariants hold"
