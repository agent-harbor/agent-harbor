# Review-Bench: Contestants and Mixed-Model Runs

Part of [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).
Serves: [RVB-AREQ1](Requirements.md#rvb-areq1-one-review-run-can-put-several-models-on-the-same-subject-reproducibly),
[RVB-AREQ8](Requirements.md#rvb-areq8-the-cost-of-each-contestants-reviews-is-recorded),
[RVB-AREQ9](Requirements.md#rvb-areq9-measurement-never-changes-the-code-under-review-and-never-leaks),
[RVB-AREQ11](../Code-Review-Agents/Reviewer-Coordination.md#rvb-areq11-reviewers-keep-the-fix-first-loop-in-isolated-writable-workspaces).

Measurement adds no review sessions. Every contestant result comes from a
production review the operator ran for its own sake
([Rejected for now § The token principle](Rejected-For-Now.md#the-token-principle)).
This page defines what a contestant is, and how one production run can put
several models on the same subject, which is what the
[match comparisons](Match-Ratings.md) need. The command syntax is in
[CLI/review-bench.md](../CLI/review-bench.md).

## Contestant identity

A contestant is `<agent>:<model>[@<effort>]`. Reasoning effort is part of the
identity, so `claude:example-model-a@high` and `claude:example-model-a@low` are
scored as two contestants and are never averaged together. When a launcher
exposes effort and none was requested, the effort the launcher reports using is
resolved and recorded, so two runs at different launcher defaults are not
merged under one name. A launcher that exposes no effort gives a contestant ID
without the suffix. The account a run used is recorded for audit, and is not
part of the identity.

## Several models in one run

Today a run takes one `--agent` and one `--model`
([Current state](Current-State.md)). A run of `ah review changes` or
`ah review codebase` may instead give each reviewer slot its own contestant:
by `--contestants`, which runs each role once per listed contestant
([CLI/review-bench.md](../CLI/review-bench.md)), by a
[review plan](../Code-Review-Agents/Review-Plans.md) entry, or by drawing from
`[review.bench] rotate` ([Data sources](Data-Sources.md#production-reviews-are-the-primary-source)).
Reviewing one change with several model families is how AH's guidance expects
review to find more ([Overview](../Adversarial-Review-Measurement.md#overview)),
so the operator configures it for the review's own value, never for the board.
Without per-slot contestants, the run behaves exactly as today.

- The dispatcher validates every contestant (launcher known, account available
  under the repository's routing restrictions), then writes the per-slot
  assignment into the run plan (`ReviewRunPlan.contestants`). A contestant that
  is ineligible for the subject is recorded as `ineligible` with the reason,
  and its slot falls back to the run's default agent. A rotation draw is made
  only among the listed contestants eligible for the subject. One that cannot
  be resolved for any other reason refuses the run before it starts.
- Each `ReviewerLaunch` carries its slot's `agent`, model and effort. Accounts
  are assigned per slot with the existing `select_assignments` path, called
  once per contestant agent, since accounts belong to one agent.
- **Inputs are recorded.** Slots of the same role receive the same rendered
  prompt bytes. The run manifest records `prompt_digest` per role,
  `ah_lib_digest`, `subject_commit`, and each launcher's reported
  agent-software version, model ID and effort, so a later reader can tell
  that two contestants faced the same task.
- **A role may run in more than one slot.** Two slots of one role, filled by
  different contestants, are the case in which one contestant's find is
  another's miss ([Scoring § Recall](Scoring.md#recall)). Whether a role runs
  twice is the operator's review configuration, chosen for the review.

The run merges and lands exactly as it would without measurement. Its
supervisor merges the best of the reviewers' work, and its own merge and push
policies decide what lands ([Adjudication](Adjudication.md)).

## Rotation adds no sessions

Assignment rotation (`[review.bench] rotate`) and supervisor rotation
(`[review.bench] rotate-supervisor`) only choose, at random, which configured
model fills a slot that the run would have had anyway. They spend no tokens on
measurement. They may change which accounts' quota a run draws from, which the
operator accepts by listing the models.

**The workflow guard still holds.** `ah review bench` is a new `ah review`
subcommand, so it is added to the guard's subcommand list in
`crates/ah-cli/tests/review_is_a_workflow.rs`. Its verbs only read, compute or
re-run tests mechanically, and launch no agent. No orchestration is added in
Rust.
