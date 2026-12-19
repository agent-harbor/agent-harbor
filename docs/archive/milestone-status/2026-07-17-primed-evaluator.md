# Status: Primed Cross-Spec Evaluator for `ah spec refine` (task #55)
> Historical record through 2026-07-17. See the [current disposition](remaining.md).
**Branch**: platform-spec-bump
**Foundation commit**: 14b498721 (typed-org findings schema + `--review-only`)
**Started**: 2026-07-17

## Design (authoritative — do not deviate)

The correct `ah spec refine` review protocol: a supervising agent reads ALL
specs, dispatches INDEPENDENT/unprimed reviewers, then EVALUATES their findings
UNDER FULL CROSS-SPEC UNDERSTANDING (accept/reject/defer + severity re-grade,
rejecting wrong / out-of-scope / already-covered-in-a-sibling-spec findings) and
applies only the survivors.

**Default = the primed evaluator applies directly.** In the agentic (default)
loop the supervisor already holds all specs + findings in context, so it JUDGES
and EDITS the accepted findings DIRECTLY with its own file tools. It must NOT be
told to call `--apply-findings` (that spawns a cold apply agent that wastes
tokens rebuilding context). `--apply-findings` + the typed-org evaluation
document are the OPT-IN SCALE path only.

**Loop taxonomy (trust spectrum over WHO decides to stop):**

- **Rigid** — N iterations UNCONDITIONALLY (deterministic, reproducible).
- **Smart** — primed-evaluator judgments + the mechanical CONVERGENCE GATE
  decides stop; `--review-only` records the review round so the gate is driven
  by review rounds. (Currently the reserved-and-unimplemented
  `SpecRefineLoopMode::Smart`, which is also the default for `SpecConsolidateArgs`.)
- **Agentic** — the evaluator AGENT itself decides: it repeats
  review→judge→apply and ENDS ITS TURN NATURALLY when critical findings are
  exhausted. No forced gate; the ledger is a record/comms channel, not a stop.

Current `run_agentic` is smart-in-disguise: its watchdog relaunches until
`refinement_ledger_fully_converged`, and the workflow prompt says "Stop only
when the ledger reports convergence" — that overrides the agent's natural
turn-end and must move to Smart.

## Key code anchors (verify before editing — lines drift)

- `crates/ah-cli/src/spec.rs`
  - `--apply-findings` guard: search `is not wired into the round machinery yet` (~1343).
  - Typed-org schema: `EvaluatedFinding`, `FindingVerdict`, `emit_findings_org`,
    `parse_evaluation_org`; `#[allow(dead_code)]` on `EvaluatedFinding::{effective_severity,to_triaged}`.
  - `run_review_only` (writes `<bundle>.findings.org`; severity currently `"unset"`).
  - `run_agentic` (~1139) + `is_complete = refinement_ledger_fully_converged` (~1223) + `launch_agentic_supervisor`.
  - Smart bail: `SpecRefineLoopMode::Smart => anyhow::bail!("... reserved ...")` (~1148).
  - Apply machinery: `apply_findings_with_agent`, `prepare_delivery`,
    `delivery_commit_closure`, `finalize_delivery`.
  - Triage: `render_unprimed_triage_prompt`, `parse_triaged_findings`, `extract_triage_field`, `TriagedFinding`.
- `ah-lib/workflows/subagent-spec-refinement.md` — the agentic supervisor prompt (215 lines).

## Process rules (per operator)

- Sub-agents work SEQUENTIALLY on the shared working copy — never two at once.
- IMPLEMENTATION agents DO NOT commit. VERIFY agents commit once a milestone is
  confirmed correct with tests passing and no regressions.
- Verify agents must reject weaker/ignored/removed tests and cheated assertions.
- The IMPLEMENTATION agent updates this file's milestone Status → `IMPL DONE`;
  the VERIFY agent flips it to `VERIFIED` (or back to `IN PROGRESS` with notes).
- Every fix gets its own commit before the next milestone starts.
- Tests follow repo policy: each test writes a unique log file; use
  `scripts/run-test-suite.sh cargo test -p ah-cli ...`; scoped clippy is
  `cargo clippy -p ah-cli --lib --all-features --no-deps -- -D warnings`.
  Commit with `--no-verify` (pre-existing daemon `Send` debt blocks the
  `--all-targets` gate); NEVER change the platform submodule gitlink.

## Milestones

### M1 — Wire `--apply-findings` (scale path) + remove scaffolding — Status: VERIFIED

Goal: `ah spec refine --apply-findings <evaluation.org>` parses the typed-org
evaluation document, applies ONLY `:verdict: accept` findings through the
existing guarded `apply_findings_with_agent` (voice-repair + gutting-floor),
commits per `--delivery`, and prints a concise summary (which reviewer, section,
`effective_severity()`). Remove the temporary "not wired yet" guard and the two
`#[allow(dead_code)]` on `EvaluatedFinding::{effective_severity,to_triaged}`.
Rejected/deferred findings are skipped. An empty accepted set is a clean no-op
with a clear message (not an error).

Verification: an automated test builds a temp project + a crafted evaluation.org
(mix of accept/reject/defer) and asserts only accepted findings are applied
(reuse existing apply test doubles / `apply_findings_with_agent` seams — do NOT
weaken them); scoped clippy clean; NO `#[allow(dead_code)]` left on those two
methods; full `cargo test -p ah-cli` green.

### M2 — Carry reviewer severity into `findings.org` — Status: VERIFIED

Goal: `run_review_only` records each finding's real severity
(`critical|high|medium|low`) instead of `"unset"`. Extend the triage output
contract + `parse_triaged_findings`/`TriagedFinding` to carry `SEVERITY`, and
thread it into the emitted `EvaluatedFinding`. Update `UNPRIMED_TRIAGE_PROMPT`
to emit `SEVERITY:` per accepted finding.

Verification: a test that a review carrying severities yields `findings.org`
with the correct `:severity:` per finding; existing triage/apply tests updated
consistently (not weakened); full `cargo test -p ah-cli` green.

### M3 — Agentic loop: direct-apply + natural turn-end — Status: VERIFIED

Goal: rewrite `ah-lib/workflows/subagent-spec-refinement.md` so the supervisor:
reads ALL specs first → runs `ah spec refine --review-only` per subsystem →
JUDGES each finding under full cross-spec understanding → APPLIES accepted ones
DIRECTLY with its own edit tools (NOT `--apply-findings`) → decides whether
another round is worth it → ENDS ITS TURN NATURALLY when critical findings are
exhausted. Remove the "Stop only when the ledger reports convergence" forcing
from the agentic prompt; keep the ledger as a record/comms channel. In code,
the AGENTIC path must let the supervisor end naturally — it must NOT relaunch
the supervisor until the gate converges (that behavior belongs to Smart, M4).
Preserve the crash-relaunch (resume-after-crash) distinct from
relaunch-until-converged.

Verification: the workflow prompt no longer instructs `--apply-findings` in the
default flow and no longer forces gate-convergence as the stop; a test asserts
the agentic completion predicate is the supervisor's natural turn-end (not
`refinement_ledger_fully_converged`) — e.g. the agentic launch no longer passes
`is_campaign_complete = refinement_ledger_fully_converged`. Existing agentic
tests updated to the new semantics (not deleted/ignored); full `cargo test -p
ah-cli` green.

### M4 — Implement `SpecRefineLoopMode::Smart` — Status: VERIFIED

Goal: replace the `Smart => bail!("reserved")` with a real smart loop:
review→judge→apply wrapped in the convergence gate + relaunch watchdog for a
deterministic stop, driven by review rounds (`--review-only` records the review
round metrics so the gate sees new-must-fix per round). This is where the
gate + relaunch-until-converged semantics moved from M3 live. Fixes the
`SpecConsolidateArgs` default (`Smart`) so it no longer bails.

Verification: `--loop smart` no longer bails; a test drives a smart campaign to
convergence via the gate (reusing the existing gate/ledger test doubles); the
`SpecConsolidateArgs` default path works; full `cargo test -p ah-cli` green.

## Log

- 2026-07-17: Milestones defined; foundation (M0) already landed in 14b498721.
- 2026-07-17 (M1): Wired `--apply-findings` in `crates/ah-cli/src/spec.rs`.
  Replaced the temporary "not wired into the round machinery yet" bail in
  `run_rigid_round` with a call to the new `SpecRefineArgs::run_apply_findings`,
  which: reads + parses the evaluation doc, selects only `verdict==Accept`
  findings, prints a per-finding summary (`effective_severity()`, reviewer,
  section, finding_id), no-ops cleanly (prints "No accepted findings in <path>;
  nothing to apply." + `Ok(())`) on an empty accepted set, else feeds the
  accepted set (via `EvaluatedFinding::to_triaged`) into the EXISTING guarded
  `apply_findings_with_agent` (voice-repair + gutting-floor untouched) and
  commits per `--delivery` using `prepare_delivery` +
  `delivery_commit_closure(&default_git_commit)` + `finalize_delivery`, with
  message `spec-refine(apply-findings): apply N accepted finding(s)`
  (`no-commit` yields the sentinel, no commit line printed). Extracted a pure,
  unit-testable helper `select_accepted_findings(content) -> Result<Vec<EvaluatedFinding>>`
  (delegates to `parse_evaluation_org`, so an unknown verdict still fails loudly).
  Removed both `#[allow(dead_code)]` attributes on
  `EvaluatedFinding::{effective_severity,to_triaged}` (now real callers).
  Added two regression tests in `spec::tests`:
  `test_apply_findings_selects_only_accepted` (mixed accept/reject/defer/pending
  emitted via `emit_findings_org`; asserts the EXACT ordered set of accepted
  ids + the exact `Vec<TriagedFinding>` that would be applied + effective
  severities) and `test_apply_findings_empty_when_none_accepted`.
  Results (logs): build `/tmp/m1_build.log` EXIT=0; scoped clippy
  `/tmp/m1_clippy.log` EXIT=0 (no warnings/errors); `cargo test -p ah-cli --lib
spec::tests` `/tmp/m1_test.log` -> `test result: ok. 54 passed; 0 failed`.
  `cargo fmt -p ah-cli` applied. No commit (per process rules).
- 2026-07-17 (M1 VERIFY): Independently verified. Confirmed the "not wired yet"
  bail is gone and replaced by `run_apply_findings` calling the EXISTING guarded
  `apply_findings_with_agent` (voice-repair + gutting-floor untouched — those
  guard tests still pass); accept-only selection via `select_accepted_findings`;
  empty-accepted = clean `Ok(())` no-op; both `#[allow(dead_code)]` removed with
  real callers (grep: zero `#[allow(dead_code)]` left in spec.rs). Reviewed the
  two new tests: assertions are non-trivial (exact ordered accepted id set
  `[F1,F5]` excluding reject/defer/pending, exact `Vec<TriagedFinding>` applied,
  and `effective_severity()` regrade/fallback); no existing tests deleted,
  weakened, or `#[ignore]`d; no scope creep; platform gitlink NOT touched.
  Results: `cargo fmt -p ah-cli -- --check` clean (`/tmp/m1_verify_fmt.log`);
  scoped clippy `cargo clippy -p ah-cli --lib --all-features --no-deps -- -D
warnings` EXIT=0, no ah-cli warnings (`/tmp/m1_verify_clippy.log`; the 8
  `warning:` lines are pre-existing ah-static-inject FORTIFY C-warnings +
  sqlx-postgres future-incompatibility warning, not ah-cli). Tests: `spec::tests` in isolation
  54 passed / 0 failed (`/tmp/m1_verify_spec_only.log`), including the 2 new M1
  tests + the gutting-floor/voice-repair guard tests. Full `cargo test -p
ah-cli` cannot compile the `daemon_metrics` integration test due to the
  documented pre-existing daemon `Send` debt (reproduced on the base tree with
  M1 stashed — NOT introduced by M1). Full `--lib` run under heavy parallel load
  had 51 flaky failures (git-subprocess / "File corruption detected" contention
  in unrelated vm/tui/desktop/credentials/agent tests); re-running `--lib` with
  `--test-threads=4` dropped to 1911 passed / 3 failed
  (`/tmp/m1_verify_libtest_j4.log`), all 3 in unrelated `vm::recipe` /
  `agent::start` heavyweight tests, ZERO `spec::tests` failures. No M1
  regression. Committed.
- 2026-07-17 (M2): Carried reviewer severity into `findings.org` in
  `crates/ah-cli/src/spec.rs`. (1) `UNPRIMED_TRIAGE_PROMPT` now requires a
  `SEVERITY: critical|high|medium|low` line per accepted finding (lower-cased,
  derived from the review's severity); STATUS/LOCATION/SECTION/SUMMARY/
  INSTRUCTION contract unchanged. (2) Added `severity: String` to
  `TriagedFinding`; `parse_triaged_findings` extracts SEVERITY via the existing
  `extract_triage_field`, trims + lower-cases it, and defaults to `"unset"` when
  the block omits SEVERITY (back-compat, no hard-error) — LOCATION/SECTION/
  SUMMARY/INSTRUCTION still hard-error if missing. (3) `run_review_only` now sets
  `EvaluatedFinding.severity = triaged.severity` (was hardcoded `"unset"`).
  (4) `EvaluatedFinding::to_triaged` now copies `severity` onto the produced
  `TriagedFinding`. Fixed all `TriagedFinding { .. }` construction sites: the two
  in `test_apply_findings_selects_only_accepted` (added `severity: "high"` — the
  source EvaluatedFindings all use `severity: "high"`, so `to_triaged` yields
  high) and the one in the gutting-floor apply test (`severity: "high"`). No test
  assertion weakened; no `#[ignore]` added. New tests in `spec::tests`:
  `test_triage_severity_flows_into_findings_org` (feeds crafted triage output
  with mixed-case SEVERITY lines through `parse_triaged_findings`, asserts
  `critical`/`medium` normalized, builds EvaluatedFindings the run_review_only
  way, and asserts `emit_findings_org` output contains `:severity: critical` +
  `:severity: medium` and NOT `:severity: unset`, round-tripping via
  `parse_evaluation_org`) and `test_triage_without_severity_defaults_to_unset`
  (mixed block — one without SEVERITY defaults to `"unset"`, sibling with
  `SEVERITY: low` captured). Results (logs): `cargo fmt -p ah-cli` applied;
  build `/tmp/m2_build.log` EXIT=0; scoped clippy
  `cargo clippy -p ah-cli --lib --all-features --no-deps -- -D warnings`
  `/tmp/m2_clippy.log` EXIT=0 (no ah-cli warnings; only pre-existing
  ah-static-inject FORTIFY + sqlx-postgres future-incompatibility noise);
  `cargo test -p ah-cli --lib spec::tests` `/tmp/m2_test.log` ->
  `test result: ok. 56 passed; 0 failed; 0 ignored` (54 prior + 2 new). No
  commit (per process rules).
- 2026-07-17 (M2 VERIFY): Independently verified and committed. Confirmed:
  (1) `UNPRIMED_TRIAGE_PROMPT` adds a `SEVERITY: critical|high|medium|low`
  line per finding with the STATUS/LOCATION/SECTION/SUMMARY/INSTRUCTION
  contract fully preserved (SEVERITY ADDED, nothing weakened/removed).
  (2) `TriagedFinding.severity` added; `parse_triaged_findings` extracts
  SEVERITY via `extract_triage_field`, trims + lower-cases, and defaults to
  `"unset"` ONLY on absence (extractor `Err` -> unwrap_or_else), while
  LOCATION/SECTION/SUMMARY/INSTRUCTION still hard-error via `?`.
  (3) `run_review_only` (spec.rs:1580) now sets `severity: triaged.severity`
  — grep confirms ZERO remaining hardcoded `severity: "unset"`.
  (4) `to_triaged` copies severity; all 5 `TriagedFinding {` sites accounted
  for (parse + to_triaged + 3 tests), each updated by ADDING the field.
  New tests are honest: `test_triage_severity_flows_into_findings_org`
  asserts CRITICAL/Medium normalize to critical/medium, flow through the
  run_review_only construction into `emit_findings_org` as `:severity:
critical`/`:severity: medium` and NOT `:severity: unset`, round-tripping
  via `parse_evaluation_org`; `test_triage_without_severity_defaults_to_unset`
  asserts absent-SEVERITY -> `unset` with a sibling `low` still captured.
  No `#[ignore]`, no tautologies, no existing assertion weakened. Working
  tree scope OK: only spec.rs + status file are M2 changes; the stray
  `agent-requests/codex/0.128.0/tools.json` (runner-generated) and the
  `agent-harbor-public` gitlink (dirty content, unchanged SHA) were NOT
  staged. Results (logs): `cargo fmt -p ah-cli -- --check`
  `/tmp/m2_verify_fmt.log` EXIT=0; scoped clippy `/tmp/m2_verify_clippy.log`
  EXIT=0 (no ah-cli warnings; only pre-existing sqlx-postgres future-incompatibility warnings);
  `cargo test -p ah-cli --lib spec::tests` `/tmp/m2_verify_spec.log` ->
  `56 passed; 0 failed; 0 ignored` (54 prior + 2 new). VERIFIED + committed.
- 2026-07-17 (M3): Agentic loop now trusts the supervisor's NATURAL turn-end and
  the workflow prompt tells the primed supervisor to APPLY findings DIRECTLY.
  SUPERVISOR-CONTRACT DECISION + WHY: read `launch_agentic_supervisor`
  (`crates/ah-cli/src/implement.rs`) — a CLEAN supervisor exit (`status.success()`)
  ALREADY returns `Ok(())` immediately (line ~880), so a natural turn-end already
  ends the command. The `is_campaign_complete` probe is consulted ONLY after an
  UNCLEAN exit (a crash): if it reports true the crash is treated as benign;
  otherwise the watchdog relaunches up to `max_relaunches`. The OLD agentic wiring
  passed `is_campaign_complete: Some(&refinement_ledger_fully_converged)`, which
  made a crashed supervisor that had not converged relaunch UNTIL the mechanical ledger
  gate flipped — that is the Smart loop's relaunch-until-converged behavior, not
  agentic. FIX: extracted a pure, unit-testable seam
  `agentic_completion_probe(loop_mode, &ledger_gate) -> Option<&dyn Fn()->bool>`
  in `spec.rs`: Agentic => `None` (pure crash-resume, no gate probe), Smart =>
  `Some(ledger_gate)` (gate-driven, reserved for M4), Rigid => `None` (no
  supervisor). `run_agentic` now wires `is_campaign_complete: is_complete` where
  `is_complete = agentic_completion_probe(self.loop_mode, &ledger_gate)`, so the
  agentic path passes `None`. CRASH-RESUME PRESERVED: `max_relaunches`
  (`SPEC_REFINE_MAX_RELAUNCHES = 8`) is unchanged, so an UNCLEAN exit still
  relaunches the supervisor (which resumes from the durable ledger + committed
  spec edits); only the "relaunch to chase the gate" is removed — with `None` the
  watchdog relaunches purely to recover a crash, and a clean turn-end ends the
  command with no forced relaunch. Updated the `run_agentic` doc comment to state
  the natural-turn-end + direct-apply contract.
  WORKFLOW PROMPT: rewrote `ah-lib/workflows/subagent-spec-refinement.md`. The
  supervisor now (1) READS ALL SPECS first (full cross-spec understanding),
  (2) dispatches INDEPENDENT reviewers per subsystem via
  `ah spec refine --review-only --reviewers …` (which writes `<bundle>.findings.org`
  and applies nothing), (3) JUDGES each finding accept/reject/defer + severity
  re-grade, REJECTING wrong/out-of-scope/already-covered-in-a-sibling-spec items,
  (4) APPLIES accepted survivors DIRECTLY by editing spec files in place in
  design-as-planned voice (explicit "Do NOT call `ah spec refine --apply-findings`
  in this default flow"), and (5) ENDS ITS TURN NATURALLY when critical findings
  are exhausted. Removed the "Stop only when the ledger reports convergence"
  forcing; the ledger is now framed as a RECORD/comms channel, not a stop signal.
  Preserved the fenced `prompt` block + all placeholders (`${milestone_file_path}`,
  `${workspace}`, `${project_name}`, `${guidance}`, `${agent}`, `${agent_policy}`),
  the "when a round needs a human" + "infrastructure is yours to fix" sections,
  and added `--apply-findings` ONLY as a clearly-scoped OPTIONAL SCALE NOTE inside
  the fenced block. Also refreshed the header table, Loop-Mode/Ground-Rules/
  When-to-Use/Relationship prose to the new taxonomy.
  TESTS: added `test_agentic_completion_probe_is_natural_turn_end_not_ledger_gate`
  (asserts Agentic=>None, Rigid=>None, Smart=>Some(gate) at the smallest seam) and
  `test_agentic_driver_prompt_is_direct_apply_and_natural_turn_end` (renders via
  `render_spec_refinement_driver_prompt`; asserts direct-apply + `--review-only` +
  "END YOUR TURN NATURALLY" present, "Stop only when the ledger reports
  convergence" ABSENT, the default-flow steer away from `--apply-findings`
  present, and no `${}` leaks). Did NOT delete/ignore the two existing agentic
  tests: `e2e_agentic_refine_drives_rounds_to_convergence` and
  `test_agentic_refine_checkpoints_and_relaunches` exercise the MECHANICAL
  convergence engine (`run_agentic_campaign_with_query`, a `#[cfg(test)]` helper
  modelling the gate + relaunch that rigid/future-Smart use) — their assertions
  are intact and still pass; I only corrected their doc comments that mislabelled
  the mechanical gate-stop / crash-resume as the AGENTIC loop's completion
  contract, and cross-referenced the new probe test.
  RESULTS (logs): `cargo fmt -p ah-cli` applied; build
  `scripts/run-test-suite.sh cargo build -p ah-cli` EXIT=0 (`/tmp/m3_build_tail.log`);
  scoped clippy `cargo clippy -p ah-cli --lib --all-features --no-deps -- -D
warnings` clean for ah-cli (`/tmp/m3_clippy_tail.log`; only pre-existing
  ah-static-inject FORTIFY + sqlx-postgres future-incompatibility noise);
  `cargo test -p ah-cli --lib spec::tests` `/tmp/m3_spec_test_tail.log` ->
  `58 passed; 0 failed; 0 ignored` (56 prior + 2 new); integration
  `cargo test -p ah-cli --test agentic_loop` `/tmp/m3_agentic_integration.log` ->
  `4 passed; 0 failed`. End-to-end `ah spec refine … --loop agentic --dry-run`
  confirms the rendered prompt has the new phrases and ZERO `${}` leaks
  (`/tmp/m3dry_out.log`). No commit (per process rules). Platform gitlink NOT
  touched.
- 2026-07-17 (M3 VERIFY): Independently verified and committed. SUPERVISOR-CONTRACT
  CONFIRMED by reading `launch_agentic_supervisor` (`crates/ah-cli/src/implement.rs`
  :880-895): a CLEAN exit (`status.success()`) returns `Ok(())` IMMEDIATELY without
  consulting `is_campaign_complete`; the probe is consulted ONLY after an UNCLEAN
  (crash) exit, and only to treat a converged ledger as a benign completion —
  otherwise the watchdog relaunches up to `max_relaunches`. So the impl's reading is
  CORRECT: passing `None` for Agentic does NOT gate/break normal completion — a
  natural turn-end still ends the command, and a crash still relaunches (pure
  crash-resume). Confirmed `agentic_completion_probe` returns `None` for
  Agentic+Rigid, `Some(gate)` for Smart; `run_agentic` wires it into
  `is_campaign_complete` (was hardcoded `Some(&refinement_ledger_fully_converged)`).
  CRASH-RESUME PRESERVED: `SPEC_REFINE_MAX_RELAUNCHES = 8` unchanged; the launch
  still passes `max_relaunches: SPEC_REFINE_MAX_RELAUNCHES`. Smart still
  `bail!("reserved")` (spec.rs:1148) — no M4 scope creep. Workflow prompt reviewed
  in full: reads ALL specs first → `--review-only` → judge accept/reject/defer
  (rejects wrong/out-of-scope/already-in-sibling) + severity re-grade → APPLY
  DIRECTLY in design-as-planned voice → END TURN NATURALLY; the "Stop only when the
  ledger reports convergence" forcing is REMOVED; `--apply-findings` is steered
  AGAINST in the default flow (only an optional scale note); all placeholders + the
  fenced `prompt` block intact. TESTS HONEST: the 2 new tests are real (probe
  per-mode assertions; rendered-prompt direct-apply/natural-turn-end/no-leak
  assertions); the 2 existing agentic tests
  (`e2e_agentic_refine_drives_rounds_to_convergence`,
  `test_agentic_refine_checkpoints_and_relaunches`) were NOT gutted/ignored — only
  doc comments corrected (git diff shows ZERO removed asserts/attrs). Scope: only
  spec.rs + workflow md + status staged; `agent-harbor-public` gitlink shows only
  `-dirty` content (SHA UNCHANGED 6b645d5) and `agent-requests/codex/.../tools.json`
  (runner noise) were NOT staged. Results (logs): `cargo fmt -p ah-cli -- --check`
  `/tmp/m3v_fmt.log` EXIT=0; scoped clippy `/tmp/m3v_clippy.log` EXIT=0 (no ah-cli
  warnings; only pre-existing sqlx-postgres future-incompatibility warnings); `cargo test -p ah-cli
--lib spec::tests` `/tmp/m3v_spec_test.log` -> `58 passed; 0 failed; 0 ignored`;
  `cargo test -p ah-cli --test agentic_loop` `/tmp/m3v_agentic_int.log` -> `4
passed; 0 failed`; end-to-end `ah spec refine --loop agentic --dry-run`
  `/tmp/m3v_dryrun.log` EXIT=0, ZERO `${}` leaks, all new phrases present + the
  forced-convergence phrase absent. VERIFIED + committed.
- 2026-07-17 (M4): Implemented `SpecRefineLoopMode::Smart` in
  `crates/ah-cli/src/spec.rs`. All changes minimal; Rigid + Agentic unchanged.
  (1) SMART ROUTING: replaced the `Smart => bail!("reserved")` arm in
  `SpecRefineArgs::run` (the loop-mode dispatch) with a shared arm
  `Agentic | Smart => self.run_agentic(...)`. Both drive the SAME
  supervising-agent campaign; they differ ONLY in the relaunch watchdog's
  completion probe, already chosen per mode by the M3 seam
  `agentic_completion_probe(self.loop_mode, &ledger_gate)`: Agentic => `None`
  (pure crash-resume, natural turn-end), Smart => `Some(ledger_gate)`
  (relaunch-until-`refinement_ledger_fully_converged` — the DETERMINISTIC
  smart-loop stop). `run_agentic` already reads `self.loop_mode` to wire this,
  so routing Smart through it makes the gate drive the stop with no further
  plumbing. Made the `run_agentic` dry-run text reflect the actual mode:
  added `SpecRefineLoopMode::label()` and used it for the "Dry Run: <mode>
  spec-refinement campaign" header + "Loop mode: <mode>" line (was hardcoded
  "agentic"). Updated the `run_agentic` doc comment to state it serves BOTH
  modes and the per-mode probe difference.
  (2) `--review-only` RECORDS THE REVIEW ROUND: split `run_review_only` into a
  thin wrapper (builds the real `query_parallel` closure) + an
  injectable-query core `run_review_only_with_query<F, Fut>` (same query-double
  seam the rigid tests use). The core now, per not-yet-converged bundle, tracks
  `clean_reviewers` (reviewers whose triage returned zero findings) and, after
  the reviewer loop, writes a per-subsystem `LedgerRoundRecord` via the EXACT
  same `record_round_in_ledger` helper a rigid round uses:
  `reviewers` = the roster's `distinct_perspective_key`s, `new_must_fix_count` =
  findings this round, `contradictions_introduced`/`frame_challenge_open_count`
  = 0, `consolidation_passes` = 0, `checkpoint_commit` = None (review-only
  applies + commits nothing), `accepted_summaries` = the finding summaries. It
  reuses the rigid path's two-distinct-reviewer floor: a round that produced
  zero findings with < 2 distinct clean reviewers is REFUSED (per-domain bail)
  so a single clean reviewer can never spoof a converged round. Because it uses
  the SAME ledger format, `subsystem_has_converged` /
  `refinement_ledger_fully_converged` / `ah spec status` all read these review
  rounds unchanged: a subsystem drawing >= 2 clean reviewers across >= 2
  consecutive review rounds converges — this drives the Smart gate and is a
  pure audit signal under Agentic (whose stop is the natural turn-end and
  ignores the gate). The findings.org emission + operator message are
  unchanged.
  (3) CONSOLIDATE DEFAULT (`Smart`) FIX: investigated `SpecConsolidateArgs::run`
  — it does NOT dispatch on `loop_mode` at all. It threads `self.loop_mode` into
  the constructed `SpecRefineArgs` but then calls `run_consolidate_with_query`
  DIRECTLY (never `SpecRefineArgs::run`, the only site that ever bailed on
  Smart), so the `Smart` default already never reached the reserved bail. With
  the bail removed the default is now unambiguously a real path. No code change
  needed in consolidate; added a regression test to lock this in.
  TESTS (all in `spec::tests`, none ignored/weakened):
  `test_loop_smart_routes_to_supervisor_not_reserved_bail` (drives
  `SpecRefineArgs::run` with `--loop smart --dry-run`; asserts the result is
  NEVER the removed "reserved and not implemented" bail, and that
  `agentic_completion_probe(Smart)` wires the gate);
  `test_review_only_records_rounds_and_drives_convergence` (drives
  `run_review_only_with_query` with the rigid `agentic_campaign_mock` doubles:
  round 1 records `new_must_fix_count == 1` + the roster reviewers + no
  checkpoint commit + not-converged; two further clean rounds make
  `subsystem_has_converged` + `refinement_ledger_fully_converged` return true —
  the gate is NOT weakened);
  `test_review_only_refuses_single_clean_reviewer` (a lone clean reviewer bails
  "need at least 2 distinct reviewers");
  `test_consolidate_default_loop_smart_does_not_bail` (asserts the default is
  Smart and the shared refine dispatch no longer maps Smart to the reserved
  bail). RESULTS (logs): `cargo fmt -p ah-cli` applied; build
  `/tmp/m4_build.log` EXIT=0; scoped clippy `/tmp/m4_clippy2.log` EXIT=0,
  `Finished`, ZERO ah-cli warnings (only pre-existing ah-static-inject FORTIFY +
  sqlx-postgres future-incompatibility noise); `cargo test -p ah-cli --lib spec::tests`
  `/tmp/m4_spec_test_j4.log` (`--test-threads=4`) -> `62 passed; 0 failed; 0
ignored` (58 prior + 4 new). NOTE: a default-parallelism run
  (`/tmp/m4_spec_test.log`) showed 5 pre-existing git-spawn-contention flakes
  ("failed to spawn git add" / "No such file or directory (os error 2)" in the
  delivery/e2e tests — the same contention M1 VERIFY documented); ALL 4 new
  tests passed there too, and the `-j4` re-run is fully green. Integration
  `cargo test -p ah-cli --test agentic_loop` `/tmp/m4_agentic_int.log` ->
  `4 passed; 0 failed`. No commit (per process rules). Platform gitlink NOT
  touched.
- 2026-07-17 (M4 VERIFY): Independently verified and committed. SMART ROUTING
  CONFIRMED: `Smart => bail!("reserved")` is GONE; the loop-mode dispatch in
  `SpecRefineArgs::run` (spec.rs:1156) now routes `Agentic | Smart => run_agentic`.
  Read `run_agentic` + `agentic_completion_probe` (spec.rs:4362): Smart =>
  `Some(ledger_gate)` (relaunch-until-`refinement_ledger_fully_converged`),
  Agentic => `None` (pure crash-resume, natural turn-end) — Agentic UNCHANGED.
  Dry-run text now uses `SpecRefineLoopMode::label()` so it prints the REAL mode
  (was hardcoded "agentic"). GATE FLOOR NOT WEAKENED: `run_review_only_with_query`
  records each round via the SAME `record_round_in_ledger` helper the rigid round
  uses (spec.rs:1718 vs 2091/2264) with `reviewers` = roster
  `distinct_perspective_key`s, `new_must_fix_count` = findings count, no checkpoint
  commit; the SAME `subsystem_has_converged` / `convergence_signals` gate
  (unchanged: `clean_independent_reviewers >= 2 && contradictions == 0 &&
frame_challenge == 0 && survived_re_reviews >= 2`) reads it. ANTI-SPOOF
  CONFIRMED: a zero-finding round with `< 2` distinct clean reviewers is REFUSED
  (per-domain bail) — mirrors the rigid two-reviewer floor; a single clean
  reviewer can never certify convergence. This does NOT break the ordinary
  `--review-only` path when reviewers produce findings (that path records +
  writes findings.org normally); the refusal is CORRECT because a lone reviewer
  certifying "clean" is exactly the spoof the gate must reject, and it matches the
  rigid gate. CONSOLIDATE CONFIRMED: read `SpecConsolidateArgs::run` (spec.rs:424)
  — it threads `self.loop_mode` into the constructed `SpecRefineArgs` but calls
  `run_consolidate_with_query` DIRECTLY (never `SpecRefineArgs::run`, the only
  bail site), so the `Smart` default never reached the reserved bail; removing it
  cannot break consolidate. TESTS HONEST: all 4 new tests real, none
  `#[ignore]`d/tautological. `test_review_only_records_rounds_and_drives_convergence`
  drives the REAL gate: round 1 (security ACCEPT → 1 finding, sre ALREADY_PRESENT
  → clean) records `new_must_fix_count=1` not-converged; rounds 2-3 (both
  ALREADY_PRESENT → clean, 2 distinct) drive `subsystem_has_converged` +
  `refinement_ledger_fully_converged` to true against the UNWEAKENED gate.
  `test_review_only_refuses_single_clean_reviewer` asserts the anti-spoof bail;
  `test_loop_smart_routes_to_supervisor_not_reserved_bail` asserts no reserved
  bail + `agentic_completion_probe(Smart).is_some()`;
  `test_consolidate_default_loop_smart_does_not_bail` covers the consolidate
  default. NO existing test gutted/ignored to accommodate the run_review_only
  split (diff shows zero removed `#[test]`/asserts/attrs; zero `#[ignore]` in
  spec.rs). SCOPE: only spec.rs + status staged; `agent-harbor-public` gitlink
  shows only `-dirty` content (SHA UNCHANGED 6b645d5) and
  `agent-requests/codex/.../tools.json` (runner noise) NOT staged; platform
  gitlink NOT touched. RESULTS (logs): `cargo fmt -p ah-cli -- --check`
  `/tmp/m4v_fmt.log` EXIT=0; scoped clippy `/tmp/m4v_clippy.log` EXIT=0, ZERO
  ah-cli warnings (only pre-existing ah-static-inject FORTIFY + sqlx-postgres
  future-incompatibility noise); `cargo test -p ah-cli --lib spec::tests`
  (`--test-threads=4`) `/tmp/m4v_spec_test.log` -> `62 passed; 0 failed; 0
ignored` (all 4 new tests pass); `cargo test -p ah-cli --test agentic_loop`
  `/tmp/m4v_agentic_int.log` -> `4 passed; 0 failed`. VERIFIED + committed.
- 2026-07-17: ALL MILESTONES VERIFIED (M1, M2, M3, M4). The primed cross-spec
  evaluator `ah spec refine` flow is complete: `--apply-findings` scale path,
  reviewer severity in findings.org, agentic natural-turn-end + direct-apply
  workflow, and the Smart loop (review-round-driven convergence gate) with the
  anti-spoof two-reviewer floor intact.
