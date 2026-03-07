#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

readonly LOG_FILE="$(mktemp "${TMPDIR:-/tmp}/test-verify-macos-cli-tarball-deps.XXXXXX.log")"
readonly SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TEST_ROOT=""
TEST_STATUS=1

cleanup() {
  local exit_code=$?

  if [[ -n "$TEST_ROOT" && -d "$TEST_ROOT" ]]; then
    rm -rf "$TEST_ROOT"
  fi

  if [[ $TEST_STATUS -eq 0 && $exit_code -eq 0 ]]; then
    printf 'PASS: verify macos cli tarball deps\n' >&3
  else
    local log_size=0
    if [[ -f "$LOG_FILE" ]]; then
      log_size=$(wc -c <"$LOG_FILE")
    fi
    printf 'FAIL: verify macos cli tarball deps (log: %s, size: %s bytes)\n' "$LOG_FILE" "$log_size" >&3
  fi
}

exec 3>&1
exec >"$LOG_FILE" 2>&1
trap cleanup EXIT

TEST_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/test-verify-macos-cli-tarball-deps.dir.XXXXXX")"
mkdir -p "${TEST_ROOT}/good/ah-macos-arm64" "${TEST_ROOT}/bad/ah-macos-arm64"

for root in good bad; do
  printf 'fake-%s-ah\n' "$root" >"${TEST_ROOT}/${root}/ah-macos-arm64/ah"
  printf 'fake-daemon\n' >"${TEST_ROOT}/${root}/ah-macos-arm64/ah-fs-snapshots-daemon"
  chmod +x "${TEST_ROOT}/${root}/ah-macos-arm64/ah" "${TEST_ROOT}/${root}/ah-macos-arm64/ah-fs-snapshots-daemon"
  (
    cd "${TEST_ROOT}/${root}"
    tar -czf "${TEST_ROOT}/${root}.tar.gz" ah-macos-arm64
  )
done

cat >"${TEST_ROOT}/list-dylibs" <<'LIST'
#!/usr/bin/env bash
set -euo pipefail
if grep -q 'fake-bad-ah' "$1"; then
    printf '/nix/store/test-libiconv/lib/libiconv.2.dylib\n'
else
  printf '/usr/lib/libSystem.B.dylib\n'
fi
LIST
chmod +x "${TEST_ROOT}/list-dylibs"

export AH_MACOS_DYLIB_LISTER="${TEST_ROOT}/list-dylibs"

"$SCRIPT_DIR/verify-macos-cli-tarball-deps.sh" "${TEST_ROOT}/good.tar.gz"

if "$SCRIPT_DIR/verify-macos-cli-tarball-deps.sh" "${TEST_ROOT}/bad.tar.gz"; then
  echo "Expected verify-macos-cli-tarball-deps.sh to reject bad.tar.gz"
  exit 1
fi

TEST_STATUS=0
