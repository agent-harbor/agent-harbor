# Review-Bench: Panel Runs

Part of [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).
Serves: [RVB-AREQ1](Requirements.md#rvb-areq1-the-same-review-task-runs-through-several-models-in-parallel-reproducibly),
[RVB-AREQ8](Requirements.md#rvb-areq8-the-cost-of-each-contestants-reviews-is-recorded),
[RVB-AREQ9](Requirements.md#rvb-areq9-measurement-never-changes-the-code-under-review-and-never-leaks),
[RVB-AREQ11](../Code-Review-Agents/Reviewer-Coordination.md#rvb-areq11-reviewers-keep-the-fix-first-loop-in-isolated-writable-workspaces).

A panel run reviews one subject once per contestant, from identical inputs. It
is the controlled comparison that production reviews cannot give by
themselves. Panel runs are optional: they spend tokens on measurement, which the
operator avoids, so the primary evidence remains
[production reviews](Data-Sources.md). The command syntax is in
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

## The panel is a contestant list on the existing run

A run of `ah review changes` or `ah review codebase` may carry a contestant
list. Without one, the run behaves exactly as today. With one:

- The dispatcher validates every contestant (launcher known, account available
  under the repository's routing restrictions), then writes the list into the
  run plan (`ReviewRunPlan.contestants`). A contestant that is ineligible for
  the subject is recorded as `ineligible` with the reason, and the run
  continues with the rest. One that cannot be resolved for any other reason
  refuses the run before it starts.
- The fan-out loop plans one reviewer session per **(reviewer role,
  contestant)** pair. Each `ReviewerLaunch` carries that contestant's `agent`,
  model and effort. Accounts are assigned per slot with the existing
  `select_assignments` path, called once per contestant agent, since accounts
  belong to one agent. The session rows are
  `<run>.<reviewer>.<contestant-slug>`.
- **Isolation is forced.** A panel run requires isolated working copies or a
  snapshot provider, and refuses in-place review. Contestants must never see
  each other's edits.
- **Identical inputs are verified, not assumed.** The loop renders each role's
  prompt once and hands the same bytes to every contestant. Only the report
  path differs, and it is substituted after the digest is taken. The run
  manifest records `prompt_digest` per role, `ah_lib_digest`,
  `subject_commit`, and each launcher's reported agent-software version, model
  ID and effort. A digest that differs between contestants of one role fails
  the run.
- **Plans are shared.** Under a [review plan](../Code-Review-Agents/Review-Plans.md),
  the contestant list is a plan transform: the same plan runs once per
  contestant, which replaces each entry's agent, model and effort that the plan
  does not pin. The plan's digest is part of the recorded inputs.

## Panel runs are supervised, and never land

A panel run's findings are adjudicated like any others, by the review
supervisor's accept and reject decisions ([Adjudication](Adjudication.md)). So
a panel run still merges, but only onto branches that never land.

`ReviewFanOutPolicy` gains a hook, `disposition(invocation)`, beside
`resolveExecution`, `nudgeBudget`, `conflictLoopMode` and `keepWorkspaces`. It
returns `merge`, today's behaviour and the default, or `isolated-merge`, which
every panel run uses. Under `isolated-merge`, each contestant's reviewer
branches are merged by the supervisor onto that contestant's own coordinator
branch (`ah-review/<run-id>/<contestant-slug>`), settled by `conflictLoopMode`
as today, and never onto the subject's branches. Contestants' work never merges
into each other's. The same supervisor configuration decides for every
contestant of a panel, and is drawn at random where `rotate-supervisor` is
configured ([Supervisor checks § 3](Supervisor-Checks.md#3-the-supervisors-family-effect-measured-by-randomization)).
After the per-contestant merges, a comparison session of that configuration
grades the contestants' competing fixes and contributions
([Match ratings](Match-Ratings.md#fix-comparisons)).
The dispatcher refuses a panel run whose merge or push policy is other than
`manual`/`never`. `keepWorkspaces` still decides workspace retention, and
reviewer branches are kept until the supervisor checks have run on them.

Under a multi-stage plan, the merge _between_ stages runs on the same
per-contestant coordinator branch, because the next stage reviews its result.
After the last stage, those branches are archived like reviewer branches.

## Entry points

Two entry points share this mechanism:

1. **Benchmark runs** over the [optional corpus](Data-Sources.md#the-optional-corpus).
   An ah-lib workflow (`ah-lib/workflows/review-bench.ts`) materializes each
   task's subject at its pinned commit in a scratch checkout, and runs a panel
   over it. It never operates on the operator's working branches.
2. **Shadow panels on real reviews.** With `[review.bench] shadow-contestants
= [...]` and a sampling rate set, a sampled production `ah review` run gets
   a sibling panel run over the same subject commit, with `isolated-merge`
   disposition. The production run and its landing decision are untouched.
   Shadow panels default to off.

Each panel run is a daemon-backed workflow task like any review run. Its
reviewer sessions appear in `ah session list`, outlive a dispatcher that
crashes, and are torn down by `ah review cleanup`.

**The workflow guard still holds.** `ah review bench` is a new `ah review`
subcommand, so it is added to the guard's subcommand list in
`crates/ah-cli/tests/review_is_a_workflow.rs`. Every `bench` verb that
launches sessions hands off to an ah-lib workflow through the same dispatch
path as `ah review changes`. The verbs that only read or compute launch no
agent. No orchestration is added in Rust.

## Budgets

A panel run costs roughly its contestant count times one review, plus its supervisors.
Benchmark runs and shadow panels take a budget, either a task count or a quota
ceiling per contestant, and stop planning new work when it is spent. Benchmark
runs are natural consumers of quota that would otherwise expire unused at a
window's end. Scheduling them that way would be a decision of the selection
policy, so this spec only exposes the budget and the command, and leaves "when"
to the operator, or to the selection work.
