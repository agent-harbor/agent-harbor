#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Regression test for native installer tmux behavior.
# Ensures each Linux native install backend installs tmux alongside Agent Harbor.

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
INSTALLER="${ROOT_DIR}/install/install-native.sh"
LOG_FILE="$(mktemp "${TMPDIR:-/tmp}/ah-native-installer-tmux.XXXXXX.log")"

exec > >(tee -a "${LOG_FILE}") 2>&1

echo "[INFO] Log file: ${LOG_FILE}"

if [[ ! -f "${INSTALLER}" ]]; then
  echo "[ERROR] Missing installer script: ${INSTALLER}"
  exit 1
fi

assert_contains() {
  local needle="$1"
  local label="$2"

  if ! rg -Fq "${needle}" "${INSTALLER}"; then
    echo "[FAIL] ${label}: missing '${needle}'"
    return 1
  fi

  echo "[PASS] ${label}"
}

# APT
assert_contains 'apt-get install -y ${PACKAGE_VARIANT} tmux"' "apt preview includes tmux"
assert_contains '${SUDO} apt-get install -y "$PACKAGE_VARIANT" tmux' "apt install includes tmux"

# DNF/YUM
assert_contains 'dnf install -y ${PACKAGE_VARIANT} tmux"' "dnf preview includes tmux"
assert_contains '${SUDO} dnf install -y "$PACKAGE_VARIANT" tmux' "dnf install includes tmux"
assert_contains 'yum install -y ${PACKAGE_VARIANT} tmux"' "yum preview includes tmux"
assert_contains '${SUDO} yum install -y "$PACKAGE_VARIANT" tmux' "yum install includes tmux"

# APK/Pacman/Zypper
assert_contains 'apk add ${PACKAGE_VARIANT} tmux"' "apk preview includes tmux"
assert_contains '${SUDO} apk add "$PACKAGE_VARIANT" tmux' "apk install includes tmux"
assert_contains 'pacman -S --noconfirm ${PACKAGE_VARIANT} tmux"' "pacman preview includes tmux"
assert_contains '${SUDO} pacman -S --noconfirm "$PACKAGE_VARIANT" tmux' "pacman install includes tmux"
assert_contains 'zypper install -y ${PACKAGE_VARIANT} tmux"' "zypper preview includes tmux"
assert_contains '${SUDO} zypper install -y "$PACKAGE_VARIANT" tmux' "zypper install includes tmux"

echo "[INFO] Native installer tmux checks passed."
