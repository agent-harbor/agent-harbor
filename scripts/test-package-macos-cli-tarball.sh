#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

readonly LOG_FILE="$(mktemp "${TMPDIR:-/tmp}/test-package-macos-cli-tarball.XXXXXX.log")"
readonly SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TEST_ROOT=""
TEST_STATUS=1

cleanup() {
  local exit_code=$?

  if [[ -n "$TEST_ROOT" && -d "$TEST_ROOT" ]]; then
    rm -rf "$TEST_ROOT"
  fi

  if [[ $TEST_STATUS -eq 0 && $exit_code -eq 0 ]]; then
    printf 'PASS: package macos cli tarball\n' >&3
  else
    local log_size=0
    if [[ -f "$LOG_FILE" ]]; then
      log_size=$(wc -c <"$LOG_FILE")
    fi
    printf 'FAIL: package macos cli tarball (log: %s, size: %s bytes)\n' "$LOG_FILE" "$log_size" >&3
  fi
}

exec 3>&1
exec >"$LOG_FILE" 2>&1
trap cleanup EXIT

TEST_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/test-package-macos-cli-tarball.dir.XXXXXX")"
BUILD_DIR="${TEST_ROOT}/target/aarch64-apple-darwin/release"
mkdir -p "$BUILD_DIR" "${TEST_ROOT}/bin"

printf 'fake-ah\n' >"${BUILD_DIR}/ah"
printf 'fake-daemon\n' >"${BUILD_DIR}/ah-fs-snapshots-daemon"
chmod +x "${BUILD_DIR}/ah" "${BUILD_DIR}/ah-fs-snapshots-daemon"

cat >"${TEST_ROOT}/bin/list-dylibs" <<'LIST'
#!/usr/bin/env bash
set -euo pipefail
binary="$1"
if [[ -f "${binary}.rewritten" ]]; then
  printf '/usr/lib/libSystem.B.dylib\n'
  exit 0
fi
printf '/nix/store/test-libiconv/lib/libiconv.2.dylib\n'
printf '/usr/lib/libSystem.B.dylib\n'
LIST
chmod +x "${TEST_ROOT}/bin/list-dylibs"

cat >"${TEST_ROOT}/bin/install_name_tool" <<'TOOL'
#!/usr/bin/env bash
set -euo pipefail
if [[ "$#" -ne 4 || "$1" != '-change' ]]; then
  printf 'unexpected install_name_tool invocation: %s\n' "$*" >&2
  exit 1
fi
touch "${4}.rewritten"
printf '%s\n' "$*" >>"${TEST_ROOT}/install-name-tool.log"
TOOL
chmod +x "${TEST_ROOT}/bin/install_name_tool"

cat >"${TEST_ROOT}/bin/codesign" <<'SIGN'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"${TEST_ROOT}/codesign.log"
SIGN
chmod +x "${TEST_ROOT}/bin/codesign"

export TEST_ROOT
export AH_MACOS_SKIP_PLATFORM_CHECK=true
export AH_MACOS_DYLIB_LISTER="${TEST_ROOT}/bin/list-dylibs"
export AH_MACOS_INSTALL_NAME_TOOL_BIN="${TEST_ROOT}/bin/install_name_tool"
export AH_MACOS_CODESIGN_BIN="${TEST_ROOT}/bin/codesign"

(
  cd "$TEST_ROOT"
  "$SCRIPT_DIR/package-macos-cli-tarball.sh" --triple aarch64-apple-darwin --arch arm64 --build-dir "$BUILD_DIR" --out-dir ah-macos-arm64
)

test -f "${TEST_ROOT}/ah-macos-arm64.tar.gz"
test -f "${TEST_ROOT}/ah-macos-arm64/ah.rewritten"
test -f "${TEST_ROOT}/ah-macos-arm64/ah-fs-snapshots-daemon.rewritten"
grep -q -- '--force --sign - ah-macos-arm64/ah' "${TEST_ROOT}/codesign.log"
grep -q -- '--force --sign - ah-macos-arm64/ah-fs-snapshots-daemon' "${TEST_ROOT}/codesign.log"
tar -tzf "${TEST_ROOT}/ah-macos-arm64.tar.gz" | grep -q '^ah-macos-arm64/ah$'
tar -tzf "${TEST_ROOT}/ah-macos-arm64.tar.gz" | grep -q '^ah-macos-arm64/ah-fs-snapshots-daemon$'

TEST_STATUS=0
