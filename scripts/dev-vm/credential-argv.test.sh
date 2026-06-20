#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Static regression checks for dev-VM credential handling. These scripts run
# on developer hosts, so generated passwords and p12 passphrases must not be
# interpolated into local ssh/sshpass argv where `ps` can expose them.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LOG_PATH="${TMPDIR:-/tmp}/ah-test-dev-vm-credential-argv-$$.log"
: >"${LOG_PATH}"

log() {
  printf '%s\n' "$*" >>"${LOG_PATH}"
}

log_size() {
  wc -c <"${LOG_PATH}" | tr -d ' '
}

fail() {
  log "FAIL: $*"
  echo "[credential-argv] FAIL: $*; log=${LOG_PATH} ($(log_size) bytes)" >&2
  exit 1
}

assert_not_contains() {
  local file="$1" pattern="$2" description="$3"
  log "checking absence: ${description}"
  if grep -qF -- "${pattern}" "${file}"; then
    fail "${description}"
  fi
}

assert_contains() {
  local file="$1" pattern="$2" description="$3"
  log "checking presence: ${description}"
  if ! grep -qF -- "${pattern}" "${file}"; then
    fail "${description}"
  fi
}

STAGE1="${SCRIPT_DIR}/stage1-toolchain.sh"
BUILD="${SCRIPT_DIR}/build-tart-image.sh"

assert_not_contains "${STAGE1}" "-P '\$P12_PW'" \
  "stage1 must not pass the p12 password in local ssh argv"
assert_not_contains "${STAGE1}" "echo -n '\$P12_PW'" \
  "stage1 must not persist the p12 password through local ssh argv"
assert_not_contains "${STAGE1}" "-p '\$ADMIN_PW'" \
  "stage1 must not pass an override admin password in local ssh argv"
assert_not_contains "${STAGE1}" "-k '\$ADMIN_PW'" \
  "stage1 must not pass an override admin password in local ssh argv"
assert_contains "${STAGE1}" "cat > /tmp/ah-admin-password" \
  "stage1 should stream the admin password through ssh stdin"
assert_contains "${STAGE1}" "apple-dev.p12.password" \
  "stage1 should use the p12 password file instead of argv interpolation"

assert_not_contains "${BUILD}" "sshpass -p \"\${new_secret}\"" \
  "build script must not pass the generated admin password to sshpass argv"
assert_not_contains "${BUILD}" "/Users/admin '\${new_secret}'" \
  "build script must not embed the generated admin password in remote ssh argv"
assert_not_contains "${BUILD}" "echo '\${new_secret}'" \
  "build script must not echo the generated admin password through remote ssh argv"
assert_contains "${BUILD}" "cat > /tmp/ah-new-admin-password" \
  "build script should stream the generated admin password through ssh stdin"

echo "[credential-argv] PASS: log=${LOG_PATH} ($(log_size) bytes)"
