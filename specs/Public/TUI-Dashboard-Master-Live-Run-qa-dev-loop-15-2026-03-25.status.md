# TUI Dashboard Master Live Run — `qa-dev-loop-15` — 2026-03-25

## Scope

This file captures the attached no-exit live verification campaign run against the
manually started dashboard instance:

- dashboard name: `qa-dev-loop-15`
- branch: `live-qa-contract-probe`
- mode: attached tmux dashboard, never exited during verification

This was **not** a one-by-one direct-live execution of every textual entry in the
expanded 200+ master scenario list. It was the current attached live runner
campaign over the live-observable dashboard sections implemented in
`scripts/qa-dashboard-live.sh`, plus targeted follow-up fixes and reruns.

## Explicit skips

These were skipped intentionally during this campaign:

- `DS-065`
- `DS-092`
- `DS-109`
- `DS-140`
- `DS-147`
- `DS-148`
- `DS-149`
- `DS-247`
- entire runner `Section L`

Notes:

- `Section L` was dropped mid-run by user direction.
- `DS-022` remained a live attached-run skip because persisted draft state on an
  already-running dashboard does not represent the true fresh-user default path.

## Bug found during run

One real failure surfaced during the first `Section H` pass:

- the attached runner depended on a modal option target id that could go stale
  between inspect and click in the live agent selector
- symptom: the live runner hit an `Unknown dashboard target_id` error while
  clicking the Codex extra-high option in the agent selector
- classification: runner race, not product regression

Fix applied:

- `scripts/qa-dashboard-live.sh`
  - `select_attached_dashboard_agent_from_target()` now retries when the modal
    redraw invalidates a transient target id instead of aborting the section

After that fix:

- `Section H` reran green on both Codex and Claude

## Result

Attached live run result for the executed section set:

- `PASS=88`
- `FAIL=0`
- `SKIP=6`

Breakdown by section:

- `Section A`: `PASS=10`
- `Section B`: `PASS=6`
- `Section C`: `PASS=6`, `SKIP=2` (`DS-022` on Codex and Claude)
- `Section D`: `PASS=18`
- `Section E`: `PASS=6`
- `Section F`: `PASS=4`
- `Section G`: `PASS=4`, `SKIP=2` (`DS-065` on Codex and Claude)
- `Section H`: `PASS=4`
- `Section I`: `PASS=4`
- `Section K`: `PASS=6`
- `Section M`: `PASS=6`
- `Section N`: `PASS=2`, `SKIP=2` (`DS-109` on Codex and Claude)
- `Section O`: `PASS=4`
- `Section P`: `PASS=4`
- `Section Q`: `PASS=4`

## Highlights

Verified live on the attached dashboard:

- multiline draft input
- tab/focus cycling
- task title derivation and action visibility
- repository selector typing, arrows, mouse acceptance, and missing-path feedback
- branch selector typing
- running/idle stability
- stop and clear lifecycle
- per-task tmux window creation and cleanup
- `F1` dashboard return binding
- task open/return flow
- session viewer open, scroll, and close
- task info button
- arena mode defaulting to interactive and dual-pane live arena windows
- large paste input handling

## Evidence directories

The section outputs for this campaign are:

- `/tmp/ah-dashboard-qa-20260325-110152`
- `/tmp/ah-dashboard-qa-20260325-110226`
- `/tmp/ah-dashboard-qa-20260325-110350`
- `/tmp/ah-dashboard-qa-20260325-110438`
- `/tmp/ah-dashboard-qa-20260325-110544`
- `/tmp/ah-dashboard-qa-20260325-110713`
- `/tmp/ah-dashboard-qa-20260325-110823`
- `/tmp/ah-dashboard-qa-20260325-111246`
- `/tmp/ah-dashboard-qa-20260325-111355`
- `/tmp/ah-dashboard-qa-20260325-111532`
- `/tmp/ah-dashboard-qa-20260325-111643`
- `/tmp/ah-dashboard-qa-20260325-111738`
- `/tmp/ah-dashboard-qa-20260325-111833`
- `/tmp/ah-dashboard-qa-20260325-111950`
- `/tmp/ah-dashboard-qa-20260325-112103`

## Validation

Code changes made during this cycle were validated with:

- `just test-rust-single pty_classifier_same_codex_idle_prompt_after_reprompt_partial_marks_paused`
- `just test-rust-single pty_classifier_bare_codex_prompt_after_reprompt_partial_marks_paused`
- `just test-rust-single pty_classifier_merged_running_same_signature_after_answer_stays_idle`
- `just test-rust-single pty_classifier_duplicate_active_lines_with_matching_signatures_stay_running`
- `bash -n scripts/qa-dashboard-live.sh`
- `just lint-rust`
- `prek run`
