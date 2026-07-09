# Curated Backlog: milestone M2

> Seeded from milestone `M2` in `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`.
> The milestone file is the authoritative deliverable list; update it as you complete work.

# Section 0 — Mission

`ah spec refine` — the mechanical spine (single round, rigid)

Source: milestone `M2` from `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`

STATUS: in_progress — work on the deliverables listed in Section 5.

# Section 2 — Status Snapshots

(Updated by agents as deliverables are completed.)

# Section 5 — Open Items

## 5.1 `ah spec refine [<subsystem-glob>]` deterministic rigid-round vertical slice landed in `crates/ah-cli/src/spec.rs`; outstanding work is final verification and runtime hardening

From milestone `M2` in `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`.
Mark [x] in the milestone file when done.
Leverage: high.

## 5.2 The External Design Review Prompt wired as the review prompt; the un-primed triage prompt wired for dedup

From milestone `M2` in `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`.
Mark [x] in the milestone file when done.
Leverage: high.

## 5.3 Apply step enforces design-as-planned voice (reject changelog/history markers in the diff)

From milestone `M2` in `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`.
Mark [x] in the milestone file when done.
Leverage: high.

## 5.4 `--loop rigid` selects this deterministic path; a git commit checkpoints each round

From milestone `M2` in `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`.
Mark [x] in the milestone file when done.
Leverage: high.

## 5.5 Harden repo-root / bundle-resolution behavior for refine-in-temp-repo tests and complete the targeted `ah-cli` verification run

Follow-up from iteration `1.1`: the rigid round currently falls back to synthetic project bundling in tests and uses the process cwd for configured bundles. Finish the targeted `just test-rust-package ah-cli` verification and tighten bundle resolution if the higher-layer run exposes repo-root coupling.
Leverage: medium.

# Section 6 — Picker Heuristics

Work through deliverables in order. After completing one, check it [x] in the milestone file at `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`, then move to the next.

# Iterations

## 1.1

- commits: pending in this session
- closed: bounded slice for `5.1`/`5.2`/`5.3`/`5.4` implemented in `crates/ah-cli/src/spec.rs`; milestone `M2` left unchecked pending verification
- tests: before `0` targeted `ah spec refine` regressions in `crates/ah-cli/src/spec.rs`; after `2` targeted regressions added (`test_refine_single_round_bundles_reviews_applies_commits`, `test_refine_apply_rejects_history_voice`), repo-mandated `just test-rust-package ah-cli` still compiling/running at handoff
- notes: touched `crates/ah-cli/src/spec.rs`; `ah spec refine` now parses `--loop rigid`, bootstraps the ledger, runs bundle → review → triage → apply → git checkpoint via injectable seams, records round artifacts under `.spec-refinement/{bundles,reviews,triage}/`, and rejects history/changelog voice in applied docs
