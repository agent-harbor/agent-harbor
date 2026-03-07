#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

readonly LOG_FILE="$(mktemp "${TMPDIR:-/tmp}/test-install-native-macos.XXXXXX.log")"
readonly REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TEST_ROOT=""
TEST_STATUS=1

cleanup() {
  local exit_code=$?

  if [[ -n "$TEST_ROOT" && -d "$TEST_ROOT" ]]; then
    rm -rf "$TEST_ROOT"
  fi

  if [[ $TEST_STATUS -eq 0 && $exit_code -eq 0 ]]; then
    printf 'PASS: install native macos\n' >&3
  else
    local log_size=0
    if [[ -f "$LOG_FILE" ]]; then
      log_size=$(wc -c <"$LOG_FILE")
    fi
    printf 'FAIL: install native macos (log: %s, size: %s bytes)\n' "$LOG_FILE" "$log_size" >&3
  fi
}

exec 3>&1
exec >"$LOG_FILE" 2>&1
trap cleanup EXIT

TEST_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/test-install-native-macos.dir.XXXXXX")"
BREW_PREFIX="${TEST_ROOT}/brew"
TARBALL_ROOT="${TEST_ROOT}/payload/ah-macos-arm64"
mkdir -p "${BREW_PREFIX}/bin" "$TARBALL_ROOT"

printf '#!/usr/bin/env bash\necho ah\n' >"${TARBALL_ROOT}/ah"
printf '#!/usr/bin/env bash\necho daemon\n' >"${TARBALL_ROOT}/ah-fs-snapshots-daemon"
chmod +x "${TARBALL_ROOT}/ah" "${TARBALL_ROOT}/ah-fs-snapshots-daemon"
(
  cd "${TEST_ROOT}/payload"
  tar -czf "${TEST_ROOT}/ah-macos-arm64.tar.gz" ah-macos-arm64
)

source "${REPO_ROOT}/install/install-native.sh"

has_cmd() { return 0; }
confirm_package_manager_install() { return 0; }
fetch_to() { cp "${TEST_ROOT}/ah-macos-arm64.tar.gz" "$2"; }
maybe_sudo() { :; }
ensure_privileges() { :; }
info() { :; }
step() { :; }
warn() { printf '[WARN] %s\n' "$*"; }
die() { printf '[FAIL] %s\n' "$*" >&2; return 1; }
brew() {
  case "$1" in
    --prefix)
      printf '%s\n' "$BREW_PREFIX"
      ;;
    list)
      return 0
      ;;
    install)
      return 0
      ;;
    *)
      printf 'unexpected brew invocation: %s\n' "$*" >&2
      return 1
      ;;
  esac
}
uname() {
  if [[ "$1" == '-m' ]]; then
    printf 'arm64\n'
  else
    command uname "$@"
  fi
}

VERSION=latest
PACKAGE_VARIANT=agent-harbor
MACOS_DOWNLOADS_BASE_URL=https://github.com/agent-harbor/homebrew-tap/releases

install_brew

test -x "${BREW_PREFIX}/bin/ah"
test -x "${BREW_PREFIX}/bin/ah-fs-snapshots-daemon"

TEST_STATUS=0
