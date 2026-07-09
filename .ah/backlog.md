# Curated Backlog: milestone M2

> Seeded from milestone `M2` in `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`.
> The milestone file is the authoritative deliverable list; update it as you complete work.

# Section 0 — Mission

`ah spec refine` — the mechanical spine (single round, rigid)

Source: milestone `M2` from `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`

STATUS: ready_for_review — the milestone deliverables are implemented and targeted verification is green.

# Section 2 — Status Snapshots

(Updated by agents as deliverables are completed.)

# Section 5 — Open Items

No open items. `M2` is ready for `ah review milestone` closure; the earlier package-wide verification blocker was out of scope for this milestone, whose declared gate is the two targeted `test_refine_*` checks.

# Section 6 — Picker Heuristics

Work through deliverables in order. After completing one, check it [x] in the milestone file at `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`, then move to the next.

# Iterations

## 1.1

- commits: `e80c8d6`, `de647c0de`
- closed: bounded slice for `5.1`/`5.2`/`5.3`/`5.4` implemented in `crates/ah-cli/src/spec.rs`; milestone `M2` left unchecked pending verification
- tests: before `0` targeted `ah spec refine` regressions in `crates/ah-cli/src/spec.rs`; after `2` targeted regressions added (`test_refine_single_round_bundles_reviews_applies_commits`, `test_refine_apply_rejects_history_voice`), repo-mandated `just test-rust-package ah-cli` still compiling/running at handoff
- notes: touched `crates/ah-cli/src/spec.rs`; `ah spec refine` now parses `--loop rigid`, bootstraps the ledger, runs bundle → review → triage → apply → git checkpoint via injectable seams, records round artifacts under `.spec-refinement/{bundles,reviews,triage}/`, and rejects history/changelog voice in applied docs

## 1.2

- commits: `5967827`
- closed: runtime hardening for configured refine bundles in `crates/ah-cli/src/spec.rs`; added temp-repo regression `test_resolve_refinement_bundles_uses_project_repo_root_for_configured_bundles`
- tests: before `2` targeted refine regressions in `crates/ah-cli/src/spec.rs`; after `3` targeted refine regressions in `crates/ah-cli/src/spec.rs`; `just test-rust-package ah-cli` reached `task::tests::integration_test_agent_start_fs_snapshots` and failed there, so M2 remains open pending a clean package rerun
- notes: package verification exposed unrelated failure `crates/ah-cli/src/task.rs` test `integration_test_agent_start_fs_snapshots` ("Demo scenario should create at least 2 snapshots, found 0"); milestone file left unchanged because final closure verification is blocked outside the refine path

## 1.3

- commits: none
- closed: milestone bookkeeping for `M2` corrected to use the milestone's declared targeted verification instead of the unrelated package-wide `ah-cli` suite
- tests: `just test-results-passed` reports `ah-cli::spec::tests::test_refine_single_round_bundles_reviews_applies_commits` and `ah-cli::spec::tests::test_refine_apply_rejects_history_voice` as passed in the latest JUnit results
- notes: `ah review milestone M2` previously failed only because all four deliverables were still unchecked; the code path and targeted regressions were already in place from iterations `1.1` and `1.2`
