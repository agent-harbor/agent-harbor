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
# And, for IP-M15 (verify_outer_agent_prompt_covers_sub_agent_failure):
#   - ah-lib/workflows/iterative-planning/outer-agent.md tells the agent
#     how to handle a failed sub-agent (specs/Iterative-Planning-Risks.md
#     R5): retry the dispatch or continue with the surviving reviewer,
#     record the failure in the iteration log, never count a round with a
#     failed reviewer as clean, and report a session whose discovery or
#     draft did not complete as incomplete in Phase F. Two controls run
#     the same check on altered copies of the prompt and require it to
#     fail: one without the failed-sub-agent principle, one without the
#     sentence that a round with a failed reviewer is not clean.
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

# ---- verify_outer_agent_prompt_covers_sub_agent_failure (IP-M15) ----
#
# specs/Iterative-Planning-Risks.md R5 puts sub-agent failure inside a
# planning session on the outer agent. The prompt carries that as an
# operating principle headed "A failed sub-agent ...", and Phase F carries
# the incomplete-session report; Phases C and E carry the not-clean rule
# where the rounds run, and the Iteration log section lists the failure
# among its entries. specs/Iterative-Planning.md § "Sub-agent failures"
# states the retry cap and the N-mode rule the prompt follows. Markdown
# wraps sentences across lines, so each section is flattened to one
# lower-case line with single spaces before its phrases are matched.

OUTER_AGENT="${ITER_DIR}/outer-agent.md"
ITER_SPEC="${SPECS_PUBLIC}/Iterative-Planning.md"

# Print the lines of the section of markdown file $1 whose heading line
# matches the extended regex $2, up to (not including) the next heading.
md_section() {
  awk -v pat="$2" '
    /^#+ / && on { exit }
    $0 ~ pat { on = 1 }
    on { print }
  ' "$1"
}

# Flatten stdin to one lower-case line with single spaces.
flatten() {
  tr '\n' ' ' | tr -s '[:space:]' ' ' | tr '[:upper:]' '[:lower:]'
}

# Print one line per R5 requirement that outer-agent prompt file $1 does
# not state; print nothing when it states them all.
sub_agent_failure_gaps() {
  local principle phase_c phase_d phase_e phase_f log phrase
  principle="$(md_section "$1" '^### [0-9]+[.] A failed sub-agent' | flatten)"
  phase_c="$(md_section "$1" '^### Phase C' | flatten)"
  phase_d="$(md_section "$1" '^### Phase D' | flatten)"
  phase_e="$(md_section "$1" '^### Phase E' | flatten)"
  phase_f="$(md_section "$1" '^### Phase F' | flatten)"
  log="$(md_section "$1" '^## Iteration log' | flatten)"
  if [[ -z "${principle}" ]]; then
    echo "no operating principle headed 'A failed sub-agent'"
    return 0
  fi
  for phrase in \
    'retry the failed dispatch once, so two attempts in all' \
    'if neither reviewer of a round survives its retry, stop and report the session as incomplete in phase f' \
    'in `<n>` mode, a round with a failed reviewer is not one of the n iterations' \
    'dispatch that round again as the same round' \
    "continue with the surviving reviewer's report" \
    'record the failure in the iteration log' \
    'never count a review round with a failed reviewer as a clean round' \
    "phase a's discovery or phase b's draft does not complete" \
    'report the session as incomplete in phase f'; do
    [[ "${principle}" == *"${phrase}"* ]] ||
      echo "failed-sub-agent principle does not say: ${phrase}"
  done
  [[ "${phase_c}" == *'a round with a failed reviewer is not a clean round'* ]] ||
    echo "Phase C does not say a round with a failed reviewer is not clean"
  [[ "${phase_d}" == *'in `<n>` mode, a round with a failed reviewer does not increment it'* ]] ||
    echo "Phase D does not keep a round with a failed reviewer out of the N count"
  [[ "${phase_e}" == *'a final review with a failed reviewer has not confirmed the file'* ]] ||
    echo "Phase E does not say a final review with a failed reviewer has not confirmed the file"
  [[ "${phase_e}" == *'whatever the surviving reviewer reported: record that in the "known issues" section'* ]] ||
    echo "Phase E does not record a failed final reviewer in Known issues"
  [[ "${log}" == *'any sub-agent failure: the sub-agent, what failed, the retries'* ]] ||
    echo "the Iteration log entries do not include sub-agent failures"
  [[ "${phase_f}" == *'the summary opens by saying that the session is incomplete'* ]] ||
    echo "Phase F does not report an incomplete session"
  [[ "${phase_f}" == *'not clean because a failed reviewer did not report'* ]] ||
    echo "Phase F does not name rounds that were not clean because a reviewer failed"
}

# Print one line per sub-agent-failure rule that spec file $1 does not
# state in its "Sub-agent failures" section; print nothing when it states
# them all.
spec_sub_agent_failure_gaps() {
  local section phrase
  section="$(md_section "$1" '^## Sub-agent failures' | flatten)"
  if [[ -z "${section}" ]]; then
    echo "no section headed 'Sub-agent failures'"
    return 0
  fi
  for phrase in \
    'one retry per failed dispatch, two attempts in all' \
    "continues with the surviving reviewer's report" \
    'records the failure in the iteration log' \
    'a round with a failed reviewer is never a clean round' \
    'in `n` mode, a round with a failed reviewer is not one of the n review-and-fix cycles' \
    'dispatches that round again as the same round' \
    'if no reviewer of a round survives its retry' \
    'reports the session as incomplete'; do
    [[ "${section}" == *"${phrase}"* ]] ||
      echo "Sub-agent failures section does not say: ${phrase}"
  done
}

# The IP-M15 Verification entry names this function (a shell pointer,
# ah-lib/specs/Milestones-Files.md § Verification Pointer Forms).
verify_outer_agent_prompt_covers_sub_agent_failure() {
  local gaps
  [[ -f "${OUTER_AGENT}" ]] || fail "missing file: ${OUTER_AGENT}"
  gaps="$(sub_agent_failure_gaps "${OUTER_AGENT}")"
  [[ -z "${gaps}" ]] ||
    fail "outer-agent.md does not cover a failed sub-agent (R5):
${gaps}"
  pass "outer-agent.md tells the agent how to handle a failed sub-agent (R5)"

  [[ -f "${ITER_SPEC}" ]] || fail "missing file: ${ITER_SPEC}"
  gaps="$(spec_sub_agent_failure_gaps "${ITER_SPEC}")"
  [[ -z "${gaps}" ]] ||
    fail "Iterative-Planning.md does not state the sub-agent failure rules:
${gaps}"
  pass "Iterative-Planning.md states the retry cap and the N-mode rule for a failed sub-agent"

  # Controls: the check must fail on the prompt without the principle, and
  # on the prompt without the sentence that a round with a failed reviewer
  # is not clean. A check that passes on either copy proves nothing.
  CONTROL_DIR="$(mktemp -d)"
  trap 'rm -rf "${CONTROL_DIR}"' EXIT

  awk '
    /^#+ / { skip = ($0 ~ /^### [0-9]+\. A failed sub-agent/) }
    !skip { print }
  ' "${OUTER_AGENT}" >"${CONTROL_DIR}/without-principle.md"
  gaps="$(sub_agent_failure_gaps "${CONTROL_DIR}/without-principle.md")"
  [[ -n "${gaps}" ]] ||
    fail "control: the R5 check passes on outer-agent.md without its failed-sub-agent principle"
  pass "control: the R5 check fails on outer-agent.md without its failed-sub-agent principle"

  perl -0pe 's/never\s+count\s+a\s+review\s+round\s+with\s+a\s+failed\s+reviewer\s+as\s+a\s+clean\s+round//gi' \
    "${OUTER_AGENT}" >"${CONTROL_DIR}/without-not-clean.md"
  cmp -s "${OUTER_AGENT}" "${CONTROL_DIR}/without-not-clean.md" &&
    fail "control: outer-agent.md has no not-clean sentence to remove"
  gaps="$(sub_agent_failure_gaps "${CONTROL_DIR}/without-not-clean.md")"
  [[ "${gaps}" == *'failed reviewer as a clean round'* ]] ||
    fail "control: the R5 check passes on outer-agent.md without its not-clean sentence"
  pass "control: the R5 check fails on outer-agent.md without its not-clean sentence"

  perl -0pe 's/in\s+`<N>`\s+mode,\s+a\s+round\s+with\s+a\s+failed\s+reviewer\s+is\s+not\s+one\s+of\s+the\s+N\s+iterations//gi' \
    "${OUTER_AGENT}" >"${CONTROL_DIR}/without-n-rule.md"
  cmp -s "${OUTER_AGENT}" "${CONTROL_DIR}/without-n-rule.md" &&
    fail "control: outer-agent.md has no N-mode sentence to remove"
  gaps="$(sub_agent_failure_gaps "${CONTROL_DIR}/without-n-rule.md")"
  [[ "${gaps}" == *'not one of the n iterations'* ]] ||
    fail "control: the R5 check passes on outer-agent.md without its N-mode sentence"
  pass "control: the R5 check fails on outer-agent.md without its N-mode sentence"

  awk '
    /^#+ / { skip = ($0 ~ /^## Sub-agent failures/) }
    !skip { print }
  ' "${ITER_SPEC}" >"${CONTROL_DIR}/spec-without-section.md"
  gaps="$(spec_sub_agent_failure_gaps "${CONTROL_DIR}/spec-without-section.md")"
  [[ -n "${gaps}" ]] ||
    fail "control: the spec check passes on Iterative-Planning.md without its Sub-agent failures section"
  pass "control: the spec check fails on Iterative-Planning.md without its Sub-agent failures section"
}

verify_outer_agent_prompt_covers_sub_agent_failure

printf '\nAll assertions passed.\n'
exit 0
