#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# LR3 dry-run smoke test for `build-tart-image.sh`.
#
# Drives the build script in `--dry-run` mode and asserts every expected
# step is logged. The script itself isn't executed on real Tart — that
# integration test (`dev_vm_build_produces_valid_image`) is gated by
# `--real-tart` per the LR3 plan-file `dev_vm_build_smoke_dry_run` entry.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BUILD_SCRIPT="${SCRIPT_DIR}/build-tart-image.sh"

if [[ ! -x "${BUILD_SCRIPT}" ]]; then
  echo "[smoke] build-tart-image.sh not executable at ${BUILD_SCRIPT}" >&2
  exit 1
fi

OUTPUT="$("${BUILD_SCRIPT}" --dry-run 2>&1)"

# Helper: assert the build output contains `expected`. Exits 1 with a
# helpful diff when not.
assert_logged() {
  local expected="$1"
  if ! grep -qF "${expected}" <<<"${OUTPUT}"; then
    echo "[smoke] FAIL: expected log line not found: '${expected}'" >&2
    echo "--- captured output ---" >&2
    printf '%s\n' "${OUTPUT}" >&2
    exit 1
  fi
  echo "[smoke] OK: '${expected}'"
}

# The dry-run pipeline elides the per-step real-run actions after the
# clone (which is the only step where the dry-run takes a divergent
# code path). The smoke test asserts the canonical step boundaries
# are present so a future refactor can't silently drop them.
assert_logged "STEP: preflight"
assert_logged "STEP: clone base into target image 'ah-test-runner-macos-v2'"
assert_logged "DRY-RUN: would clone tart base"
assert_logged "DRY-RUN: rest of pipeline elided"

echo "[smoke] PASS: all expected steps logged"
