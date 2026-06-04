#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Verification test for IP-M0 (Iterative Planning milestone plan).
#
# Asserts:
#   - Iterative-Planning-Decisions.md and Iterative-Planning-Risks.md
#     exist under specs/Public/.
#   - Both docs cross-reference Iterative-Planning.milestones.org.
#   - The REST API spec has the iterative-planning cross-reference
#     paragraph (mentions taskExecutor.mode and iterativePlanning).
#   - The Long-Horizon Loop Driver spec has the cross-reference paragraph
#     (mentions Iterative-Planning.milestones.org and the new mode).
#
# Idempotent: run as many times as you like, never mutates anything.
# Exits 0 on success, 1 on the first failed assertion.

set -euo pipefail

# Resolve the repo root by walking up from this script's location.
# Layout expected: <repo>/specs/Public/tests/<this script>
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SPECS_PUBLIC="$(cd "${SCRIPT_DIR}/.." && pwd)"

DECISIONS="${SPECS_PUBLIC}/Iterative-Planning-Decisions.md"
RISKS="${SPECS_PUBLIC}/Iterative-Planning-Risks.md"
MILESTONES="${SPECS_PUBLIC}/Iterative-Planning.milestones.org"
REST_API="${SPECS_PUBLIC}/REST-Service/API.md"
LOOP_DRIVER="${SPECS_PUBLIC}/Long-Horizon-Loop-Driver.plan.org"

fail() {
  printf 'FAIL: %s\n' "$1" >&2
  exit 1
}

pass() {
  printf 'PASS: %s\n' "$1"
}

# ---- Existence checks ----

[[ -f "${DECISIONS}" ]] || fail "missing file: ${DECISIONS}"
pass "exists: Iterative-Planning-Decisions.md"

[[ -f "${RISKS}" ]] || fail "missing file: ${RISKS}"
pass "exists: Iterative-Planning-Risks.md"

[[ -f "${MILESTONES}" ]] || fail "missing file: ${MILESTONES}"
pass "exists: Iterative-Planning.milestones.org"

[[ -f "${REST_API}" ]] || fail "missing file: ${REST_API}"
pass "exists: REST-Service/API.md"

[[ -f "${LOOP_DRIVER}" ]] || fail "missing file: ${LOOP_DRIVER}"
pass "exists: Long-Horizon-Loop-Driver.plan.org"

# ---- Cross-reference checks ----

grep -q 'Iterative-Planning.milestones.org' "${DECISIONS}" ||
  fail "Iterative-Planning-Decisions.md does not reference Iterative-Planning.milestones.org"
pass "decisions doc cross-references milestone file"

grep -q 'Iterative-Planning.milestones.org' "${RISKS}" ||
  fail "Iterative-Planning-Risks.md does not reference Iterative-Planning.milestones.org"
pass "risks doc cross-references milestone file"

# ---- REST API paragraph check ----
# Looks for both the new taskExecutor.mode field documentation and the
# pointer to the iterative-planning campaign.

grep -q '`mode`' "${REST_API}" ||
  fail "REST API spec missing taskExecutor.mode documentation"
grep -q 'iterative-planning' "${REST_API}" ||
  fail "REST API spec does not mention iterative-planning mode"
grep -q 'Iterative-Planning.milestones.org' "${REST_API}" ||
  fail "REST API spec missing pointer to Iterative-Planning.milestones.org"
pass "REST API spec has iterative-planning cross-reference paragraph"

# ---- Loop Driver paragraph check ----

grep -q 'Iterative-Planning.milestones.org' "${LOOP_DRIVER}" ||
  fail "Long-Horizon-Loop-Driver.plan.org missing pointer to Iterative-Planning.milestones.org"
grep -q 'iterative-planning' "${LOOP_DRIVER}" ||
  fail "Long-Horizon-Loop-Driver.plan.org does not mention iterative-planning mode"
grep -q 'IP-M6' "${LOOP_DRIVER}" ||
  fail "Long-Horizon-Loop-Driver.plan.org missing reference to IP-M6 (campaign milestone)"
pass "Loop Driver spec has iterative-planning cross-reference paragraph"

# ---- IP-M0 status checks ----

grep -q ':current_milestone: IP-M1' "${MILESTONES}" ||
  fail "milestone file's :current_milestone: is not IP-M1"
pass "milestone file advanced :current_milestone: to IP-M1"

printf '\nAll assertions passed.\n'
exit 0
