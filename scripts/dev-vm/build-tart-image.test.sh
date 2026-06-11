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

# Each STEP line the real-run path logs MUST appear in dry-run too —
# that's how the smoke test guards against accidental regressions in
# the pipeline shape (e.g. someone removing the BI4 guard call).
assert_logged "STEP: preflight"
assert_logged "STEP: clone base into target image 'ah-test-runner-macos-v2'"
assert_logged "STEP: boot image in background"
assert_logged "STEP: scp AH binary + plists"
assert_logged "STEP: install AH binary to /usr/local/bin/ah"
assert_logged "STEP: install bootstrap LaunchDaemon"
assert_logged "STEP: install enrollment-daemon LaunchDaemon"
assert_logged "STEP: load both LaunchDaemons via launchctl"
assert_logged "STEP: create /var/lib/ah/enrollment-daemon state dir"
assert_logged "STEP: hygiene: scrub default admin:admin password"
assert_logged "STEP: hygiene: empty ~admin/.ssh/authorized_keys"
assert_logged "STEP: hygiene: enable first-boot SSH host-key regeneration"
assert_logged "STEP: BI4 credential guard"
assert_logged "STEP: build complete: image 'ah-test-runner-macos-v2'"

# Dry-run must NEVER execute a real command — guard against accidental
# real `tart` invocations. The output should contain the canonical
# DRY-RUN tag for each `run` block.
if ! grep -qF "DRY-RUN: would run: tart clone" <<<"${OUTPUT}"; then
  echo "[smoke] FAIL: dry-run did not emit the canonical 'DRY-RUN: would run: tart clone' line" >&2
  exit 1
fi
echo "[smoke] OK: DRY-RUN tag present on the tart-clone step"

echo "[smoke] PASS: all expected steps logged"
