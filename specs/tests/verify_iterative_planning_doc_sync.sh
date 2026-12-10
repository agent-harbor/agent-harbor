#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Verification test for IP-M14 (Iterative Planning documentation sync).
#
# Asserts the documentation surface reflects the shipped feature:
#   - Composable-Branch-Agent-Workflow.md contains a section linking
#     to `ah plan` as a planning entry point.
#   - Long-Horizon-Task-Execution.md describes how
#     `mode = "iterative-planning"` composes with the Manager Agent.
#   - AGENTS.md command index lists `ah plan`.
#   - The project changelog (CHANGELOG.md at repo root) has an entry
#     for the `ah plan` iterative mode in the Unreleased section.
#   - ah-lib/workflows/milestone-planning.md carries the single-pass
#     generation banner with links to the iterative-mode templates.
#   - ah-lib/workflows/milestone-plan-review.md carries the parallel
#     single-pass review banner with links to the sub-agent templates.
#
# Idempotent: run as many times as you like, never mutates anything.
# Exits 0 on success, 1 on the first failed assertion.

set -euo pipefail

# Resolve the repo root by walking up from this script's location.
# Layout: <repo>/specs/tests/<this script>
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SPECS_PUBLIC="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${SPECS_PUBLIC}/.." && pwd)"

COMPOSABLE="${SPECS_PUBLIC}/Composable-Branch-Agent-Workflow.md"
LHTE="${SPECS_PUBLIC}/Long-Horizon-Task-Execution.md"
AGENTS_MD="${REPO_ROOT}/AGENTS.md"
CHANGELOG="${REPO_ROOT}/CHANGELOG.md"
MS_PLANNING="${REPO_ROOT}/ah-lib/workflows/milestone-planning.md"
MS_REVIEW="${REPO_ROOT}/ah-lib/workflows/milestone-plan-review.md"
ITER_DIR="${REPO_ROOT}/ah-lib/workflows/iterative-planning"

fail() {
  printf 'FAIL: %s\n' "$1" >&2
  exit 1
}

pass() {
  printf 'PASS: %s\n' "$1"
}

# ---- Repository root resolves to this checkout ----
#
# Every path below hangs off REPO_ROOT, so a wrong root makes each later
# assertion report a missing file instead of the real problem. The script
# must find itself under the root it computed.

[[ "${REPO_ROOT}/specs/tests/$(basename "${BASH_SOURCE[0]}")" -ef "${BASH_SOURCE[0]}" ]] ||
  fail "REPO_ROOT ${REPO_ROOT} is not the checkout holding this script"
pass "REPO_ROOT resolves to the checkout holding this script"

# ---- Existence checks ----

[[ -f "${COMPOSABLE}" ]] || fail "missing file: ${COMPOSABLE}"
pass "exists: Composable-Branch-Agent-Workflow.md"

[[ -f "${LHTE}" ]] || fail "missing file: ${LHTE}"
pass "exists: Long-Horizon-Task-Execution.md"

[[ -f "${AGENTS_MD}" ]] || fail "missing file: ${AGENTS_MD}"
pass "exists: AGENTS.md"

[[ -f "${CHANGELOG}" ]] || fail "missing file: ${CHANGELOG}"
pass "exists: CHANGELOG.md"

[[ -f "${MS_PLANNING}" ]] || fail "missing file: ${MS_PLANNING}"
pass "exists: ah-lib/workflows/milestone-planning.md"

[[ -f "${MS_REVIEW}" ]] || fail "missing file: ${MS_REVIEW}"
pass "exists: ah-lib/workflows/milestone-plan-review.md"

# ---- verify_composable_workflow_doc_mentions_ah_plan ----

grep -q 'Planning Entry Point' "${COMPOSABLE}" ||
  fail "Composable-Branch-Agent-Workflow.md missing a Planning Entry Point section heading"
grep -q '`ah plan`' "${COMPOSABLE}" ||
  fail "Composable-Branch-Agent-Workflow.md missing 'ah plan' mention in code"
grep -q 'Iterative-Planning.md' "${COMPOSABLE}" ||
  fail "Composable-Branch-Agent-Workflow.md missing link to Iterative-Planning.md"
pass "Composable-Branch-Agent-Workflow.md has ah plan planning-entry-point section"

# ---- verify_lhte_doc_mentions_iterative_mode ----

grep -q 'iterative-planning' "${LHTE}" ||
  fail "Long-Horizon-Task-Execution.md does not mention iterative-planning mode"
grep -q 'mode = "iterative-planning"' "${LHTE}" ||
  fail "Long-Horizon-Task-Execution.md does not show the mode = \"iterative-planning\" string"
grep -q 'Manager Agent' "${LHTE}" ||
  fail "Long-Horizon-Task-Execution.md missing Manager Agent context in iterative-planning section"
grep -q 'Iterative-Planning.md' "${LHTE}" ||
  fail "Long-Horizon-Task-Execution.md missing cross-reference to Iterative-Planning.md"
pass "Long-Horizon-Task-Execution.md describes iterative-planning mode + Manager Agent composition"

# ---- AGENTS.md command index ----

grep -q 'Command index' "${AGENTS_MD}" ||
  fail "AGENTS.md missing 'Command index' section"
grep -q '`ah plan`' "${AGENTS_MD}" ||
  fail "AGENTS.md command index missing 'ah plan' entry"
grep -q 'iterations=auto\|--iterations=1\|iterative discovery' "${AGENTS_MD}" ||
  fail "AGENTS.md ah plan entry missing iterative-mode description"
pass "AGENTS.md command index lists ah plan"

# ---- verify_changelog_entry_present ----

grep -q '## Unreleased' "${CHANGELOG}" ||
  fail "CHANGELOG.md missing '## Unreleased' section"
grep -q '`ah plan` iterative mode' "${CHANGELOG}" ||
  fail "CHANGELOG.md missing 'ah plan iterative mode' entry"
grep -q 'specs/Iterative-Planning' "${CHANGELOG}" ||
  fail "CHANGELOG.md ah plan entry missing pointer to Iterative-Planning spec"
pass "CHANGELOG.md has ah plan iterative-mode entry under Unreleased"

# ---- milestone-planning.md single-pass banner ----

grep -q 'single-pass' "${MS_PLANNING}" ||
  fail "milestone-planning.md missing single-pass banner"
grep -q -- '--iterations=1' "${MS_PLANNING}" ||
  fail "milestone-planning.md banner does not mention --iterations=1"
grep -q 'iterative-planning/' "${MS_PLANNING}" ||
  fail "milestone-planning.md banner missing link to iterative-planning templates"
pass "milestone-planning.md carries single-pass GENERATION banner"

# ---- milestone-plan-review.md single-pass banner ----

grep -q 'single-pass' "${MS_REVIEW}" ||
  fail "milestone-plan-review.md missing single-pass banner"
grep -q -- '--review' "${MS_REVIEW}" ||
  fail "milestone-plan-review.md banner does not mention --review"
grep -q 'structural-review.md' "${MS_REVIEW}" ||
  fail "milestone-plan-review.md banner missing link to structural-review.md"
grep -q 'technical-review.md' "${MS_REVIEW}" ||
  fail "milestone-plan-review.md banner missing link to technical-review.md"
pass "milestone-plan-review.md carries single-pass REVIEW banner"

# ---- referenced iterative-planning templates actually exist ----

for t in outer-agent.md discovery.md structural-review.md technical-review.md; do
  [[ -f "${ITER_DIR}/${t}" ]] ||
    fail "linked iterative-planning template missing: ${ITER_DIR}/${t}"
done
pass "all linked iterative-planning templates exist on disk"

printf '\nAll assertions passed.\n'
exit 0
