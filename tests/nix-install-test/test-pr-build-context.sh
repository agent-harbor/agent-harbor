#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Regression test for install build-context detection.
# Ensures native install is not disabled on main/release installers that
# include commit provenance but are not PR builds.

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
COMMON_LIB="${ROOT_DIR}/install/lib/common.sh"
LOG_FILE="$(mktemp "${TMPDIR:-/tmp}/ah-install-pr-build-context.XXXXXX.log")"

exec > >(tee -a "${LOG_FILE}") 2>&1

echo "[INFO] Log file: ${LOG_FILE}"

if [[ ! -f "${COMMON_LIB}" ]]; then
  echo "[ERROR] Missing common library: ${COMMON_LIB}"
  exit 1
fi

# shellcheck source=../../install/lib/common.sh
source "${COMMON_LIB}"

run_case() {
  local case_name="$1"
  local build_is_pr="$2"
  local build_pr_url="$3"
  local build_commit_sha="$4"
  local expected="$5"

  BUILD_IS_PR="${build_is_pr}"
  BUILD_PR_URL="${build_pr_url}"
  BUILD_COMMIT_SHA="${build_commit_sha}"

  local actual="no"
  if is_pr_build_context; then
    actual="yes"
  fi

  if [[ "${actual}" != "${expected}" ]]; then
    echo "[FAIL] ${case_name}: expected ${expected}, got ${actual}"
    return 1
  fi

  echo "[PASS] ${case_name}"
}

run_case "main installer with commit provenance" "false" "" "deadbeef" "no"
run_case "explicit PR marker true" "true" "" "deadbeef" "yes"
run_case "explicit PR marker numeric" "1" "" "deadbeef" "yes"
run_case "legacy PR URL fallback" "" "https://github.com/org/repo/pull/123" "deadbeef" "yes"

echo "[INFO] All PR build detection checks passed."
