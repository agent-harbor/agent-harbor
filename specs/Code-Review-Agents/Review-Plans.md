# Review Plans

> **Status:** ☐ Planned, awaiting approval of
> [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md),
> which measures plans. Namespace `RVB`.

A review plan says how a review is conducted: which reviews run, in what order,
in parallel or one after another, and under which conditions. It generalizes
the two shapes `ah review` has today. The flags are in
[CLI/review-bench.md](../CLI/review-bench.md#flags-added-to-ah-review-changescodebase)
and [CLI/review.md](../CLI/review.md).

## Requirements

### RVB-AREQ16: How a review is conducted is configurable as ordered, conditional stages, and measurable as configured

`[status:proposed]`. An operator can describe how a review is conducted as an
ordered sequence of stages. Within a stage, the reviews run in parallel. Each
stage starts from the tree its predecessors produced. Each review in a stage
names its role and may name its agent, model, effort and focus. A stage may
name the coordination model its concurrent reviews use. Stages and reviews can
be conditional on what earlier stages found, for example "run this stage only
when the previous one reported a blocking issue", and the configuration is
designed to be as expressive as possible. Today's two shapes are special cases:
everything in one parallel stage (isolated review), and one review per stage
(sequential, in-place review). The description goes in the configuration AH
already has for reviews, with the existing flags as shorthands, not in a second
configuration system; that clause is a **non-negotiable constraint** stated by
the operator. The benchmark can run and score any such description as given.
Rationale: operators already tune reviews through these options, and the
configurations worth measuring include mixed and conditional ones, such as
"cheap models sweep in parallel, then one strong model reviews the merged
result, and a security pass runs only if the sweep found something". A
benchmark that only measured one fixed shape would answer the wrong question.
Observed: a three-stage plan (parallel, then parallel, then single) runs with
each stage's workspaces branched from the previous stage's merge. A stage whose
condition is false is skipped, and the run record says why. The record lists
each executed stage's reviews with their resolved agent, model and effort. The
same plan written as flags, as a named plan in config, or as a plan file
resolves to the same recorded plan.

## What exists today, and stays the source of truth

Serves: RVB-AREQ16.

How a review runs is already set by these layers, resolved through the standard
chain of [Configuration.md](../Configuration.md) (flag, then environment, then
configuration scopes):

- the `ah review` flags (`--reviewers`, `--agent`, `--model`, `--account`,
  `--accounts-strategy`, `--working-copy`, `--jobs`, `--loop`, `--merge-policy`,
  `--push-policy`, `--fs-snapshots`, `--home-isolation`, `--detach`);
- `[[review_agents]]` entries (`name`, `model`, `blocking`, `prompt_file`,
  `trigger`, per-role `extensions`), of which only `extensions` take effect
  today ([Review-bench current state](../Review-Bench/Current-State.md));
- prompt assets (`[prompts.roles.reviewer]`, the `[ah-lib]` overlay and its
  `review-agents/fragments/Project-Instructions.md`);
- a project loop's policy hooks (`resolveExecution`, `nudgeBudget`,
  `conflictLoopMode`, `keepWorkspaces`).

## Stages

Serves: RVB-AREQ16.

A plan is an ordered list of stages. Each stage is a set of review entries
that run concurrently, each in its own workspace. An entry is a reviewer role
plus optional overrides: `agent`, `model` (or a `contestant` ID, which carries
effort), `focus`, `account`. A stage may also set `coordination` (`none`,
`transparent` or `hidden`, [Reviewer coordination](Reviewer-Coordination.md))
and `jobs`. Between stages, the coordinator merge runs exactly as it does at
the end of a run today (`--loop` settles conflicts). The next stage's
workspaces branch from that merge, so later stages review earlier stages'
fixes. A refused merge stops the plan there, unless the plan says otherwise
([§ Conditions](#conditions-and-control-flow)).

```toml
# Invented example: a wide cheap sweep, a security pass only when the sweep
# found something, then one strong reviewer, repeated while it still blocks.
[review.plans.sweep-then-verify]
  [[review.plans.sweep-then-verify.stage]]
  name = "sweep"
  coordination = "transparent"
  reviews = [
    { role = "corner-cases", contestant = "codex:example-model-b@low" },
    { role = "idioms",       contestant = "codex:example-model-b@low" },
    { role = "duplication",  contestant = "claude:example-model-c" },
  ]
  [[review.plans.sweep-then-verify.stage]]
  name = "security"
  when = "stages.sweep.blocking > 0 || subject.paths.exists(p, p.matches('auth|session'))"
  reviews = [
    { role = "security-auth" },
    { role = "security-injection", when = "subject.languages.exists(l, l in ['sql', 'typescript'])" },
  ]
  [[review.plans.sweep-then-verify.stage]]
  name = "verify"
  reviews = [{ role = "goal-adherence", contestant = "claude:example-model-a@high" }]
  repeat = { until = "prev.blocking == 0", max = 3 }
```

- **Where plans come from.** A named plan lives in any configuration scope
  under `[review.plans.<name>]`, and a run selects it by name or file. A
  `[[review_agents]]` role (including a repository-specific one) may appear in
  a plan by its name, and its own `model` is its default there. `ah review`
  does not read these entries today, so honouring them is part of this change,
  for plans and for the equivalent flags.
- **Flags are shorthands, not a second system.** Without a plan, the existing
  flags resolve to one, and the run records it. Isolated working copies give
  one stage holding every selected reviewer. In-place gives one stage per
  reviewer, in the current order. `--jobs` caps each stage's concurrency. With
  a plan, a flag that is also set in the plan overrides the plan for every
  entry, and a conflicting combination is refused with the reason. One example
  is in-place review with a stage of several entries, which would put
  concurrent writers in one checkout.
- **The loop runs plans.** Executing stages is a change to
  `ah-lib/loops/review-fan-out.ts`, behind the existing policy surface: a new
  `resolvePlan` hook, so a project loop can still replace the decision. It is
  not a second engine, which `crates/ah-cli/tests/review_is_a_workflow.rs`
  continues to forbid.
- **Recorded as executed.** The run manifest stores the resolved plan and its
  execution trace: every executed entry's role, agent, model, effort, account
  and prompt digest; each stage's coordination and base commit; and, for each
  condition, the values it was evaluated on and its result. `ah session
report` names the stage and iteration each reviewer ran in.

## Conditions and control flow

Serves: RVB-AREQ16.

Plans are designed to be as expressive as the operator needs, in two layers
that compile to one interface.

**The declarative layer**, in configuration:

| Construct                 | Where          | Meaning                                                                                                             |
| ------------------------- | -------------- | ------------------------------------------------------------------------------------------------------------------- |
| `when = "<expr>"`         | stage or entry | Run only when the expression is true. A skipped stage or entry is recorded with the values that decided it.         |
| `repeat = { until, max }` | stage          | Run the stage, merge, and run it again on the merged tree until `until` is true or `max` runs are done.             |
| `choose = [ … ]`          | stage          | A list of `{ when, reviews, … }` alternatives; the first whose `when` is true runs, and `else` may close it.        |
| `on_refused_merge`        | stage          | `stop` (default), `continue` from the last merged tree, or `goto = "<stage>"`.                                      |
| `goto = "<stage>"`        | stage          | After this stage, continue at a named stage. A plan's total stage executions are capped (`max-stages`, default 12). |

Expressions are written in the
[Common Expression Language](https://github.com/google/cel-spec) (CEL): typed,
side-effect free and guaranteed to terminate, with implementations in both Rust
and TypeScript. A plan's expressions are type-checked against the context
schema when the plan is loaded, so a misspelt field refuses the plan before any
reviewer starts. The context an expression sees:

- `subject`: the repository, changed `paths`, `languages`, lines added and
  removed, and labels the operator attached to the run;
- `stages.<name>` and `prev`: for each executed stage, its outcome, and counts
  of `fixes`, `blocking` and `warnings`, the reviewers' `verdict`s, the merge
  outcome and conflicts, and per-role results;
- `iteration`: the current run of a repeating stage;
- `run`: elapsed time, consumption so far, and the remaining budget.

**The programmatic layer.** A project loop's `resolvePlan` hook may return a
plan generator instead of a plan: an ah-lib TypeScript function that receives
the same context after each stage and returns the next stage, or done. It can
express anything the declarative layer cannot, such as choosing reviewers from
a model of the subject. The declarative layer is itself executed through this
interface, so both are recorded and measured the same way. The stage cap
applies to both.

## How plans meet measurement

Serves: RVB-AREQ16, [RVB-AREQ1](../Review-Bench/Requirements.md#rvb-areq1-the-same-review-task-runs-through-several-models-in-parallel-reproducibly).

- **Panels share plans.** A panel run executes the same plan once per
  contestant, replacing each entry's agent, model and effort that the plan does
  not pin ([Panel runs](../Review-Bench/Panel-Runs.md)). Contestants face
  identical plans, and the plan's digest is part of the recorded inputs.
  Conditions are evaluated per contestant, so two contestants' runs of one plan
  may execute different stages. The execution traces say so.
- **Whole plans can be measured.** `ah review bench run --plans A,B` runs
  several plans on the same tasks and scores each plan as a unit: distinct
  valid clusters, precision, cost and wall time. This is how "sweep then
  verify" is tested against "everything in parallel", against sequential
  review, and against its own conditional variants. Each report also states how
  often each condition fired.
- **Findings are scored by executed stage position.** A reviewer in the second
  executed stage reviews a tree that the first already fixed, so its findings
  are not comparable with first-stage findings
  ([Scoring](../Review-Bench/Scoring.md#counts)). Skipped stages do not count
  as positions, and repeat iterations are positions of their own.
