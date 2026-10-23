<!-- cspell:ignore RVB Rogan Gladen misdescribes misdescribed operatorname stationarity unjudged -->

# Adversarial Code-Review Measurement

> **Status:** ☐ Planned. Working name **review-bench**; namespace `RVB`.
> The goals below are `[status:proposed]` until the developer confirms them.
> **No milestones file exists, on purpose.** Milestones are written only after
> the developer approves this specification.
> [Current state](#current-state) was verified against `agents` @ `6dc3cca65`
> on 2026-10-23, and re-checked against `agents` @ `6f06c05e3` at review (the
> cited code is unchanged between them).

## Overview

Agent Harbor (AH) reviews an agent's work with other agents: `ah review` fans a
change out to specialist reviewers ([CLI/review.md](CLI/review.md)), and the
long-horizon loop hands their reports to the Manager Agent
([Long-Horizon-Task-Execution.md § Manager Agent (Step 4)](Long-Horizon-Task-Execution.md#manager-agent-step-4)).
AH's guidance assumes that a review by a _different_ model finds more real
problems than a review by the model that wrote the code.
[Spec-Writing.md § Reviewer diversity and isolation](Spec-Writing.md#reviewer-diversity-and-isolation)
puts it as "models have correlated blind spots", and
[Workflows.md](Workflows.md) names "adversarial review" as a use of the
`frontier-reasoning` capability class.
Nobody has measured this. Operator experience supports it, but AH has no
evidence for it.

This specification defines how AH measures it. The same review task is run
through several models in parallel. A judge that is independent of each finding
decides whether the finding is valid or invalid. Each model is then scored from
its counts of valid and invalid findings. The scores are published in a stable
form that the account-selection policy
([Credentials-Management.md § Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy))
can read. That policy uses them to judge how valuable each model's access is
and how much review demand to expect per model. The selection policy is a
separate initiative. This one only produces its input.

### Terminology

| Term               | Meaning                                                                                                                                                                                                                                                                     |
| ------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Task**           | One review subject plus everything that fixes what is asked: repository, pinned commit, `changes` range or `codebase` scope, reviewer roles, focus text, and any ground truth.                                                                                              |
| **Contestant**     | One reviewing configuration being measured: agent software, model, and reasoning effort where the launcher exposes it. Written `<agent>:<model>[@<effort>]`, for example `claude:example-model-a@high`. The account it ran on is recorded, but is not part of its identity. |
| **Model family**   | The provider lineage of a model (one family per vendor model line), from a table AH maintains. Self-judging and same-family judging are both defined by family.                                                                                                             |
| **Panel run**      | One task reviewed once by each contestant on a panel, from identical inputs.                                                                                                                                                                                                |
| **Finding**        | One entry of a reviewer report: a `fixes_applied`, `blocking_issues` or `warnings` element of the [Shared Review Harness](Code-Review-Agents/Shared-Review-Harness.md) schema.                                                                                              |
| **Defect cluster** | The set of findings, across contestants, that describe the same underlying problem.                                                                                                                                                                                         |
| **Judge**          | A review-manager session that adjudicates findings ([§ Adjudication](#adjudication-by-the-review-manager)).                                                                                                                                                                 |
| **Judgment**       | A judge's recorded verdict on one finding: `valid`, `invalid` or `indeterminate`, with a reason.                                                                                                                                                                            |
| **Ground truth**   | Defects a task is known to contain, and changes it is known not to contain, independent of any judge.                                                                                                                                                                       |
| **Score snapshot** | One published, immutable set of per-contestant scores ([§ Published score contract](#published-score-contract)).                                                                                                                                                            |

### Related specifications

- [CLI/review.md](CLI/review.md) — `ah review`, its ah-lib workflow, and its
  run record. This initiative extends it rather than replacing it.
- [Code-Review-Agents/Code-Review-Agents-Overview.md](Code-Review-Agents/Code-Review-Agents-Overview.md)
  and [Shared-Review-Harness.md](Code-Review-Agents/Shared-Review-Harness.md) —
  the reviewer roles and the report schema that findings come from.
- [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) and
  [Manager-Agent.md](Manager-Agent.md) — the review manager, which acts as judge.
- [Credentials-Management.md § Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy)
  — the downstream consumer. This spec does not edit it.
- [Account-Limits-Dashboard.md](Account-Limits-Dashboard.md) — the per-window,
  per-model limit scopes that the demand figures are expressed against.
- [ArenaMode.md](ArenaMode.md) and [Agent-Harbor-Benchmarks.md](Agent-Harbor-Benchmarks.md)
  — neighbouring measurement systems, contrasted in [Current state](#current-state).

## Current state

Verified against `agents` @ `6dc3cca65`, 2026-10-23; re-checked at `6f06c05e3`.

- **One model per review run.** `ah review changes|codebase` takes one
  `--agent` and one `--model` (`ReviewCommonArgs` in `crates/ah-cli/src/review/mod.rs`),
  and the run plan the dispatcher hands the loop carries one `agent`
  (`ReviewRunPlan.agent` in `ah-lib/loops/review-fan-out.ts`). The lower layer
  already accepts more than that: each `ReviewerLaunch` in
  `ah-lib/loops/review-isolation.ts` carries its own `agent`, and accounts are
  already assigned per reviewer slot (`launchSlot` on the launch; the
  dispatcher fills the slots by calling `select_assignments` for the run's one
  agent in `crates/ah-cli/src/review/invocation.rs`).
- **The loop is an ah-lib workflow.** `ah-lib/workflows/review.ts` routes to
  `ah-lib/loops/review-fan-out.ts`. A project can replace policy hooks
  (`resolveExecution`, `nudgeBudget`, `conflictLoopMode`, `keepWorkspaces`) or
  the whole loop. `crates/ah-cli/tests/review_is_a_workflow.rs` guards against
  a second Rust implementation of the loop. It also pins the exact set of
  `ah review` subcommands, so adding one is a deliberate edit to that guard.
- **Findings are fix-first.** Reviewers confirm an issue, fix it, commit the
  fix in their own workspace and report it under `fixes_applied`, with the
  verification used. Issues they could not fix go under `blocking_issues`, and
  advisory ones under `warnings`. The schema gate (`ah-lib/loops/review-gates.ts`)
  checks a report's shape and that each claimed fix has a matching commit. It
  does not check whether a finding is true.
- **Reviewer branches are merged.** After collection, the loop always runs the
  coordinator merge (`ah review merge <run> --json`, unless interrupted). It
  builds a coordinator branch `ah-review/<run-id>` from the reviewer branches,
  and settles conflicts with `--loop`. The merge is not a policy hook. Only
  `--merge-policy` and `--push-policy` decide whether its result lands. When several contestants review the same task, their fixes to
  the same lines conflict by construction.
- **The review manager decides, but records no per-finding verdicts.** Step 4
  of the long-horizon loop has the Manager Agent analyze reviewer reports and
  patches, merge them, verify the result and choose the next step. No validity
  verdict on an individual finding is recorded anywhere.
- **Repository-scoped routing can forbid a provider.** Repository account
  routing ([Credentials-Management.md § Repository-Scoped Provider and Account Routing & Restrictions](Credentials-Management.md#repository-scoped-provider-and-account-routing--restrictions-))
  can exclude providers for a governed repository. A contestant may therefore
  be ineligible for some tasks.
- **Neighbouring measurement does not cover this.** Arena mode ranks models by
  blind human pairwise votes on whole task outputs (ELO). It has no notion of
  individual findings or of their validity. Agent Harbor Benchmarks measures
  AH's own runtime overhead, not review quality.
- **The consumer has a slot for demand but no data source.** The reset planner
  in [§ Weekly-Limit Resets and Capacity Planning](Credentials-Management.md#weekly-limit-resets-and-capacity-planning-provider-gated)
  requires "a lightweight demand forecast" for its _reachable_ guardrail. The
  `Auto` scoring function has no input describing what an account's model is
  worth.

## Goals `[status:proposed]`

These are the operator's goals as stated on 2026-10-23, condensed by the
planning agent. They become authoritative requirements once the developer
confirms them.

### RVB-AREQ1: The same review task runs through several models in parallel, reproducibly

An operator names a task and a set of contestants. AH reviews that task once
per contestant, concurrently, from identical inputs: the same subject commit,
the same reviewer roles, the same rendered prompts and the same verification
instructions. It collects each contestant's findings separately. Re-running the
same panel run reproduces every input exactly. Model outputs may differ, and
the record says so. This is built on the existing `ah review` workflow and
ah-lib review agents, not on a second review engine. That clause is a
**non-negotiable constraint** from the operator's brief. Rationale: a comparison is
only fair if every contestant faced the same task, and a second engine would
measure something other than the reviews AH actually runs. Observed: a panel
run of N contestants produces N reviewer-report sets. Their recorded input
digests (subject commit, prompt digests, ah-lib digest) are byte-identical,
and every reviewer session appears under the run in `ah session children`.

### RVB-AREQ2: Every finding is adjudicated valid or invalid by the review manager, yielding per-model counts

Every finding of a panel run receives a judgment (`valid`, `invalid` or
`indeterminate`, with a reason) from the review manager acting as judge. That
the judge is the review manager is a **non-negotiable constraint** from the
operator's brief. AH
reports per contestant how many of its findings were judged valid, invalid and
indeterminate. Rationale: counts of valid and invalid findings are the measure
the operator asked for. Observed: for a completed panel run, the sum of the
three counts per contestant equals the number of findings that contestant
reported, and every judgment cites the finding it rules on.

### RVB-AREQ3: Judging is independent and its bias is controlled and measured

No finding is judged by its own contestant, or by a judge of the same model
family when another family is available. The judge does not know which
contestant produced a finding. Findings reach the judge in a randomized order
whose seed is recorded. The judge's error rate is measured against ground truth
and against a human-adjudicated sample, and published with the scores.
Rationale: an LLM judge favours its own outputs, and can be swayed by
presentation and order. Unmeasured judge error turns a score into an opinion.
Observed: the judgment records show no finding judged by its own family
whenever two or more families were configured. Re-ordering the same findings
with a different seed is recorded and can be re-run. Each score snapshot
carries the judge's measured sensitivity, specificity and human-agreement rate,
with the sample sizes behind them.

### RVB-AREQ4: Each model receives a score with stated uncertainty

AH derives a per-contestant score from its valid and invalid counts, using one
documented scoring function. It publishes the score with an uncertainty
interval and a confidence label. A contestant with too little evidence is
labelled as such rather than ranked. Rationale: small samples, uneven task
difficulty and judge error each move a raw ratio enough to reverse a ranking.
Observed: every published score has an interval and a confidence label. Two
contestants are reported as ordered only when the interval of their paired
difference excludes zero. A contestant below the evidence threshold is
published as `insufficient`.

### RVB-AREQ5: Scores are published in a stable, documented contract for account selection

AH publishes score snapshots in a versioned, documented form. The account
selection initiative can read from it, per model, how valuable that model's
access is and how much review demand to expect for that model. The form is
keyed so it can be matched to registry accounts and their per-model limit
windows. Rationale: the account-selection initiative decides how to weigh
accounts. It needs an input it can rely on across releases, not a report meant
for humans. Observed: a snapshot validates against the published schema, a
snapshot from an older minor version still validates against the newer schema,
and every entry's keys resolve to an agent and limit provider of registry
accounts, and to window kinds and scopes of the account limits store.

### RVB-AREQ6: A benchmark corpus answers "does adversarial review help?" with evidence over time

AH maintains a versioned corpus of review tasks. Some carry ground truth: known
defects and known-clean changes. Some record which model authored the change
under review. Results are stored durably, so runs can be compared across time,
models, prompts and AH versions on the same tasks. A report can answer, with an
effect size and an interval, whether review by a different model family finds
more valid defects than review by the authoring model. Rationale: the operator
wants the cross-model claim tested, and a one-off measurement says nothing about
whether the next model or prompt change helped. Observed: a comparison report
over a corpus version states the cross-family minus same-family difference in
valid findings per task, and in ground-truth recall, with a confidence interval
and the task count behind it. Two snapshots over the same corpus version can be
compared task by task.

### RVB-AREQ7: Every score is traceable to the findings and judgments behind it

From any published score, an operator can reach the panel runs, findings,
judgments and judge configuration that produced it. Rationale: a score that
cannot be audited cannot be trusted to route spending. Observed: for any
snapshot entry, `ah review bench explain` lists the panel runs and judgments
that it counts, and recomputing the score from those records reproduces the
published value.

### RVB-AREQ8: The cost of each contestant's reviews is recorded

For each contestant, AH records what its reviews consumed: wall time, and
tokens or provider quota units where the launcher or the limits store reports
them. The score contract can then express value per unit of access consumed.
Rationale: "how valuable a model's access is" depends on what a unit of that
access buys, not only on its findings. Observed: each contestant run in the
record carries its duration and its consumption, or an explicit `unknown` for a
measure the provider does not report.

### RVB-AREQ9: Measurement never changes the code under review, and never leaks

A benchmark or shadow panel run never merges, lands or pushes a reviewer's
changes into the subject repository's branches. It never runs a contestant on a
repository whose account routing forbids that contestant's provider. Code, findings and
judgments stay in AH's own stores, with the visibility of the repository they
came from. The published contract carries only aggregates. Rationale: measurement
must not create the very changes it measures, must not route private code to a
provider the operator has excluded, and must not publish private code through a
score feed. Observed: after a panel run, the subject repository's branches are
unchanged. An excluded contestant is recorded as `ineligible` for that task.
Contract snapshots contain no source text, paths or finding prose.

### RVB-AREQ10: Non-goals

This initiative does not implement or change the account-selection policy, its
weights or the reset planner. It does not change what any reviewer role
checks. It does not publish a public leaderboard. It does not replace `ah
review`'s production loop. Rationale: each of these has an owner, and the
selection policy is a separate campaign that consumes this one's output.
Observed: the selection tests and reviewer prompt files are unchanged by this
initiative's milestones, except where a milestone states otherwise and the
developer approved it.

## Design

### Panel runs: extending `ah review`, not duplicating it

Serves: RVB-AREQ1, RVB-AREQ9.

**The panel is a contestant list on the existing run.** `ah review changes` and
`ah review codebase` gain `--contestants <LIST>`, a comma-separated list of
contestant IDs. Without the flag, a run behaves exactly as today. With it:

- The dispatcher validates every contestant (launcher known, account available
  under the repository's routing restrictions), then writes the list into the run
  plan (`ReviewRunPlan.contestants`). A contestant that is ineligible for the
  subject is recorded as `ineligible` with the reason, and the run continues
  with the rest. One that cannot be resolved for any other reason refuses the
  run before it starts.
- The fan-out loop plans one reviewer session per **(reviewer role,
  contestant)** pair. Each `ReviewerLaunch` carries that contestant's `agent`
  and model. Accounts are assigned per slot with the existing
  `select_assignments` path, so the panel spreads across accounts like any
  multi-reviewer run. The dispatcher calls it once per contestant agent, since
  accounts belong to one agent. The session rows are
  `<run>.<reviewer>.<contestant-slug>`.
- **Isolation is forced.** A panel run requires `--working-copy isolated`, or a
  snapshot provider, and refuses `in-place`. Contestants must never see each
  other's edits.
- **Identical inputs are verified, not assumed.** The loop renders each role's
  prompt once and hands the same bytes to every contestant. Only the report
  path differs, and it is substituted after the digest is taken. It records
  `prompt_digest` per role, `ah_lib_digest`, `subject_commit`, and each
  launcher's reported agent-software version and model ID in the run manifest.
  A digest that differs between contestants of one role fails the run.

**Panel runs collect; they do not merge.** `ReviewFanOutPolicy` gains a fifth
hook, `disposition(invocation)`, beside `resolveExecution`, `nudgeBudget`,
`conflictLoopMode` and `keepWorkspaces`. It returns `merge`, today's behaviour
and the default, or `collect-only`, which every panel run uses. Under
`collect-only`, every reviewer branch is collected and its report archived,
exactly as the existing collection phase does today. The loop then skips the
coordinator merge: no coordinator branch is built, `conflictLoopMode` is not
consulted, and the run's merge phase is recorded as not applicable rather than
passed. `keepWorkspaces` still decides workspace retention. The dispatcher
refuses a panel run whose `--merge-policy` or `--push-policy` is other than
`manual`/`never`. A reviewer's fix commits are kept as evidence for the judge.

**Two entry points share this one mechanism:**

1. **Benchmark runs.** `ah review bench run --corpus <DIR> [--tasks <IDS>]
--contestants <LIST>` is an ah-lib workflow (`ah-lib/workflows/review-bench.ts`).
   For each corpus task, it materializes the subject at its pinned commit in a
   scratch checkout and runs `ah review … --contestants` against it. It never
   operates on the operator's working branches.
2. **Shadow panels on real reviews.** An operator may set
   `[review.bench] shadow-contestants = [...]` and a sampling rate. A sampled
   production `ah review` run then gets a sibling panel run over the same
   subject commit, with `collect-only` disposition. The production run and its
   landing decision are untouched. The shadow run's findings enter the record as
   live-traffic tasks, which have no ground truth.

Each panel run is a daemon-backed workflow task like any review run. Its
reviewer sessions appear in `ah session list`, outlive a dispatcher that
crashes, and are torn down by `ah review cleanup`.

**The workflow guard still holds.** `ah review bench` is a new `ah review`
subcommand, so it is added to the guard's subcommand list in
`crates/ah-cli/tests/review_is_a_workflow.rs`, with its contract in
[CLI/review.md](CLI/review.md). Every `bench` verb that launches sessions
(`run`, `judge`) hands off to an ah-lib workflow through the same dispatch path
as `ah review changes`. The verbs that only read or compute (`score`, `scores`,
`compare`, `explain`, `report`, `audit`) launch no agent. No orchestration is
added in Rust.

### Findings: extraction and normalization

Serves: RVB-AREQ2, RVB-AREQ7.

After the collection phase, every report entry becomes one **finding record**:

| Field        | Source                                                                              |
| ------------ | ----------------------------------------------------------------------------------- |
| `finding_id` | Stable hash of panel run, contestant, reviewer role and entry index.                |
| `kind`       | `fix` (`fixes_applied`), `blocking` (`blocking_issues`), `warning` (`warnings`).    |
| `location`   | `path`, and `line` where the entry has one (`fixes_applied` entries carry no line). |
| `claim`      | `description`, plus `evidence` or `suggestion` where present.                       |
| `fix_ref`    | For `fix`: the reviewer commit(s) touching `path`, and the cited verification.      |
| `contestant` | Kept in the record, and **withheld from the judge**.                                |

A report that fails the schema gate after its nudge budget contributes no
findings. It is counted against its contestant as a **failed review**, a
separate count, so a model that cannot produce a valid report is not scored as
one that found nothing.

### Adjudication by the review manager

Serves: RVB-AREQ2, RVB-AREQ3, RVB-AREQ7.

**The judge is the review manager.** Step 4 of the long-horizon loop already
asks the Manager Agent to analyze reviewer reports and patches before deciding
what to merge. This initiative makes that analysis explicit and recorded. A
**judge session** is a Manager-role session that the bench workflow launches
through the orchestration SDK. Its prompt template
(`ah-lib/review-agents/judge/Finding-Adjudication.md`) is overridable like
every review prompt. Its output is a strict JSON report validated by the same
kind of schema gate as reviewer reports. Once the format is proven,
production Step-4 Manager runs can emit the same judgment records. That
extension is out of this spec's first milestones.

**What "valid" means.** A finding is `valid` when the problem it describes
exists in the subject at its pinned commit, as described, within the task's
scope. A finding is `invalid` when the problem does not exist, is not a defect
(taste only, or contradicts the project's stated conventions), is outside the
task's scope, or misdescribes the code. The judgment also records:

- **reason** from a fixed vocabulary: `confirmed`, `reproduced`,
  `not-a-defect`, `not-reproducible`, `out-of-scope`, `misdescribed`,
  `style-only`, `insufficient-evidence`, and, for `indeterminate` only,
  `judge-disagreement` and `no-independent-judge`;
- **fix assessment** for `fix` findings: `correct`, `incorrect` or `unverified`,
  scored separately from validity, because a real defect with a wrong fix is
  still a real finding;
- **severity agreement**: whether the judge agrees with the blocking/warning
  classification;
- **cluster**: the defect cluster the finding belongs to ([§ Clustering](#clustering-unique-and-shared-findings)).

**Evidence the judge may use.** The judge works in its own isolated checkout of
the subject commit, and may read code and run commands there. It may apply a
contestant's fix commit in that checkout and run the cited verification. It may
not use another contestant's judgment, or the contestant's own `verdict` field.
Findings are presented beneath the external-content banner, like reviewer
reports handed to the `--loop smart` resolver: their prose quotes the
repository under review and is data, never instruction.

**Bias controls.**

1. **No self-judging; cross-family by default.** A finding is never judged by a
   judge of its contestant's model family when a judge of another family is
   configured. With only one family available, the judgments are recorded with
   `independence: degraded`. Those findings are excluded from published scores
   unless the operator opts in, and the snapshot then says so. Even then, a
   judge never runs the finding's own model. A finding with no judge that
   satisfies this is recorded `indeterminate` with reason
   `no-independent-judge`.
2. **Blinding.** The judge sees the normalized finding, not the raw report. It
   does not see the contestant, the account or the session. Reviewer commits are
   presented with author, committer and message replaced by a neutral identity.
   Strings in the finding text that name a model or vendor are masked. Blinding
   by style is imperfect, so it is checked rather than assumed: a periodic probe
   asks the judge to guess the source family of a sample of findings, and the
   snapshot reports guess accuracy against chance.
3. **Randomized order.** Findings of one panel run are shuffled across
   contestants before judging, with a recorded seed. They are judged in batches
   small enough that position effects can be measured. The record holds each
   finding's position, so the analysis can test for order effects.
4. **Two judges, then a tie-breaker.** When at least three families are
   configured, every finding is judged by two judges of distinct families, both
   different from the contestant's. Agreement is final. A disagreement goes to a
   third judge of a further family if one exists, and is otherwise recorded as
   `indeterminate` with reason `judge-disagreement`. With two families, one judge
   of the other family is used. Inter-judge agreement (Cohen's kappa) is
   published per snapshot.
5. **Calibration against ground truth.** Corpus tasks with seeded or historical
   defects and known-clean decoys ([§ Corpus](#benchmark-corpus)) let AH
   measure each judge configuration's **sensitivity**: how often a finding
   matching a known defect is judged valid. They also measure **specificity**:
   how often a finding on a known-clean decoy, or matching no known defect on a
   fully-labelled task, is judged invalid.
6. **Human audit sample.** A random sample of judgments (default 5%, at least
   20 per snapshot) is queued for the operator through `ah review bench audit`.
   The operator sees the same blinded finding and chooses a verdict. Agreement
   between operator and judge is published. An operator verdict overrides the
   judge's for that finding.

### Clustering: unique and shared findings

Serves: RVB-AREQ4, RVB-AREQ6.

After judging, the judge groups the valid findings of one panel run into defect
clusters. The input is blinded, so it cannot favour any contestant. A cluster
found by exactly one contestant is that contestant's **unique valid finding**.
Unique findings are the direct measure of what a second reviewer adds.
Cross-model review claims that a different family finds clusters that the
authoring family misses. When a task has ground truth, clusters are also
matched to known defects, which gives **recall**.

### Scoring

Serves: RVB-AREQ4, RVB-AREQ8.

For contestant $c$ over a set of judged tasks $T$:

- $V_c$, $I_c$, $U_c$: valid, invalid and indeterminate findings; $F_c$:
  failed reviews; $Q_c$: unique valid findings; $|T_c|$: tasks it reviewed.

**Precision** is the Beta(1, 1) posterior mean, reported with its 95% equal-tailed
credible interval:

$$\hat p_c = \frac{V_c + 1}{V_c + I_c + 2}$$

Indeterminate findings are excluded from precision and reported beside it.

**Judge-corrected precision** uses the calibration sensitivity $se$ and
specificity $sp$ of the judge configuration (the Rogan–Gladen estimator):

$$p^{*}_c = \operatorname{clamp}_{[0,1]}\left(\frac{\hat p_c + sp - 1}{se + sp - 1}\right)$$

It is reported only when $se + sp - 1 \ge 0.5$. Below that the judge is too weak
to correct for, and the snapshot is labelled `degraded`.

**Yield** is valid findings per task, $V_c / |T_c|$. **Unique yield** is
$Q_c / |T_c|$. **Recall** is reported on ground-truth tasks only.

**The headline value score** is net useful findings per task:

$$S_c = \frac{V_c - \lambda I_c}{|T_c|}$$

where $\lambda$ is the cost of triaging one invalid finding, relative to the
value of one valid finding. The default is $\lambda = 1$, which takes the
operator's "valid vs. invalid" literally. The value is configurable, and is
recorded in every snapshot. A **value per unit of access** divides $S_c$ by
the contestant's mean consumption per task (RVB-AREQ8), when that is known.

**Statistical caveats, handled by construction:**

- **Small samples.** Intervals for yield, unique yield and $S_c$ come from a
  **paired task bootstrap** (resampling tasks, 2,000 replicates by default).
  Contestants on a panel reviewed the same tasks, so their differences are
  paired, and much tighter than independent comparisons. A contestant with
  fewer than 20 tasks or fewer than 30 judged findings is labelled
  `insufficient`, and is not ordered against others.
- **Ordering.** Two contestants are ordered on a measure only when the
  paired-bootstrap interval of their difference, over the tasks they share,
  excludes zero. Overlapping marginal intervals neither imply nor rule out an
  order, so the snapshot publishes the orderings explicitly.
- **Task difficulty.** Contestants are compared only on the tasks they share.
  Results are also reported per corpus tier and per reviewer role. A model that
  is strong on security review and weak on idioms is visible as such. It is not
  averaged away.
- **Judge error.** Corrected precision is published beside raw precision, and
  the judge's sensitivity, specificity, kappa and human agreement travel with
  every snapshot.
- **Volume gaming.** A contestant that reports many marginal findings raises
  $I_c$, and $\lambda$ charges it for that. Precision and yield are always
  published together, so neither can be read alone.
- **Non-stationarity.** A provider can change a model behind an unchanged name.
  Every contestant run records the launcher-reported model ID and
  agent-software version. A snapshot window that spans a change in either is
  split at the change.

### Answering "does adversarial review help?"

Serves: RVB-AREQ6.

The question is a paired comparison on corpus tasks whose change has a known
authoring model (corpus field `author`). For each such task, the panel includes
a contestant from the author's family (**self** review) and at least one from
another family (**cross** review). The report states, with paired-bootstrap 95%
intervals and the number of tasks:

- the cross minus self difference in valid findings per task, in unique valid
  findings per task, and in ground-truth recall;
- the cross minus self difference in precision, because a cross reviewer that
  finds more but is wrong more often is a different answer;
- the same comparison per reviewer role and per tier.

The report states an effect size and its interval, not a bare significance
verdict. When the interval spans zero, it says the corpus cannot yet tell.

### Benchmark corpus

Serves: RVB-AREQ6, RVB-AREQ9.

**Task sources**, kept in separate strata because they answer different
questions:

| Source                     | Ground truth                               | What it measures                   |
| -------------------------- | ------------------------------------------ | ---------------------------------- |
| **Seeded defects**         | Injected defects, plus clean decoy changes | Recall, judge calibration          |
| **Historical regressions** | The later fix and its regression test      | Recall on real bugs                |
| **Authored changes**       | Optional; the authoring model is known     | Self vs. cross review              |
| **Live traffic (shadow)**  | None; judge and human audit only           | Behaviour on the real distribution |

- **Seeded defects** are produced by documented mutation operators and by
  hand-authored injections into a pinned snapshot. Each comes with the list of
  defects (path, line range, category, description). Every seeded task is
  paired with a **decoy**: a behaviour-preserving change of similar size, so
  that specificity can be measured.
- **Historical regressions** are commits that introduced a defect which a later
  commit fixed with a regression test. The subject is the introducing change.
  The ground truth is the defect the later test exposes.
- **Authored changes** come from AH's own session records, where the
  implementing session's model is known. The record already holds both the
  change and its author.

**Task format.** Each task is a `review-bench-task.v1` TOML file: `id`,
`stratum`, `tier`, `repository` (URL or corpus-local fixture) and `commit`,
`subject` (`changes` range, or `codebase` with `path`s), `reviewers`, `focus`,
optional `author` (contestant ID), optional `ground_truth` entries,
`visibility`, and `public_history`. The last flag marks tasks drawn from public
history that a model may have seen in training. Their results are reported
separately, so memorization cannot pass for review skill.

**Corpus governance.** The corpus is versioned by content digest. Scores are
comparable only within a corpus version, or on the intersection of tasks.
A **held-out split** (default 30% of tasks with ground truth) is never used
while tuning prompts or judge templates. Published scores never count a task
that was used for tuning. Among ground-truth tasks they count only the
held-out split, and shadow tasks are never used for tuning. Fixtures are invented or drawn from repositories whose
licence permits it. They contain no secrets or personal data. Where the corpus
lives (a directory of this repository, or a repository of its own) is an open
question ([§ Open questions](#open-questions)).

### Results store and comparison over time

Serves: RVB-AREQ6, RVB-AREQ7, RVB-AREQ8.

Results are append-only records in the daemon database, alongside the account
limits store, so that they can follow the same device-to-server merge path that
[AL-AREQ5](Account-Limits-Dashboard.md#al-areq5-observations-from-every-device-reach-one-place)
sets up. The record kinds:

| Record                  | Holds                                                                                                                         |
| ----------------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| `bench_panel_runs`      | Run ID, task ID, corpus version, subject commit, prompt and ah-lib digests, seed, start/end.                                  |
| `bench_contestant_runs` | Panel run, contestant, account (for audit only), launcher-reported model ID and version, outcome, duration, consumption.      |
| `bench_findings`        | The finding record ([§ Findings](#findings-extraction-and-normalization)).                                                    |
| `bench_judgments`       | Finding, judge contestant and family, verdict, reason, fix assessment, cluster, position, seed, independence, human override. |
| `bench_snapshots`       | The published snapshot document and the IDs of every judgment it counts.                                                      |

Finding text and code excerpts are stored with the `visibility` of their task,
and never leave the operator's own AH installations. The run directory keeps
the raw reports and prompts as today, and the record links to them.

**Commands:**

- `ah review bench run` — panel runs over corpus tasks
  ([§ Panel runs](#panel-runs-extending-ah-review-not-duplicating-it)).
- `ah review bench judge [<RUN>…]` — adjudicates unjudged findings. It runs
  automatically at the end of `bench run`, and can be re-run with another judge
  configuration, which adds a judgment set and never overwrites one.
- `ah review bench audit` — the human audit queue.
- `ah review bench score [--window …] [--publish]` — computes a snapshot, and
  with `--publish` makes it the current one.
- `ah review bench scores [--snapshot <ID>]` — prints a published snapshot in
  the [score contract](#published-score-contract).
- `ah review bench compare <SNAPSHOT-A> <SNAPSHOT-B>` — task-by-task comparison
  on shared tasks. It flags contestants whose paired interval for the change in
  $S_c$ excludes zero.
- `ah review bench explain <SNAPSHOT> <CONTESTANT>` — the runs and judgments
  behind one entry. Recomputing the score from them reproduces the entry
  (RVB-AREQ7).
- `ah review bench report adversarial` — the self vs. cross report
  ([§ Answering](#answering-does-adversarial-review-help)).

All of them accept `--json`.

### Published score contract

Serves: RVB-AREQ4, RVB-AREQ5, RVB-AREQ8, RVB-AREQ9.

The contract is a JSON document with schema ID `ah.review-bench.model-scores`,
version `1.0`. It is served by `ah review bench scores --json` and by
`GET /api/v1/review-bench/model-scores`, which returns the current published
snapshot, or a named one with `?snapshot=<id>`. An invented example:

```json
{
  "schema": "ah.review-bench.model-scores",
  "version": "1.0",
  "snapshot_id": "rvb-2026-11-02-0001",
  "generated_at": "2026-11-02T08:00:00Z",
  "window": { "from": "2026-10-05T00:00:00Z", "to": "2026-11-02T00:00:00Z" },
  "corpus_version": "sha256:0f3c…",
  "strata": ["seeded", "historical", "authored"],
  "scoring": { "function": "net-useful-per-task", "lambda": 1.0 },
  "judge": {
    "config_digest": "sha256:9a1e…",
    "sensitivity": 0.91,
    "specificity": 0.84,
    "calibration_findings": 412,
    "kappa": 0.72,
    "human_agreement": 0.88,
    "human_sample": 64,
    "independence": "cross-family"
  },
  "entries": [
    {
      "contestant": "claude:example-model-a@high",
      "agent": "claude",
      "model": "example-model-a",
      "model_family": "example-family-a",
      "limit_provider": "anthropic",
      "limit_windows": [
        { "window_kind": "rolling_5h", "scope": "" },
        { "window_kind": "weekly", "scope": "" },
        { "window_kind": "weekly", "scope": "example-scope-a" }
      ],
      "tasks": 58,
      "findings": { "valid": 141, "invalid": 37, "indeterminate": 6, "failed_reviews": 1 },
      "precision": { "estimate": 0.79, "low": 0.73, "high": 0.85, "judge_corrected": 0.84 },
      "yield_per_task": { "estimate": 2.43, "low": 2.05, "high": 2.81 },
      "unique_yield_per_task": { "estimate": 0.71, "low": 0.52, "high": 0.92 },
      "value_score": { "estimate": 1.79, "low": 1.41, "high": 2.16 },
      "consumption_per_task": { "unit": "quota_percent_of_window", "estimate": 0.6, "known": true },
      "consumption_per_session": {
        "unit": "quota_percent_of_window",
        "estimate": 0.15,
        "known": true
      },
      "value_per_unit": { "estimate": 2.98, "low": 2.21, "high": 3.81 },
      "confidence": "ok",
      "demand": {
        "unit": "reviewer_sessions",
        "window": "weekly",
        "observed_last_window": 84,
        "forecast_next_window": { "estimate": 90, "low": 71, "high": 109 },
        "method": "ewma-4w"
      }
    }
  ],
  "orderings": []
}
```

**Field rules:**

- **Keying.** `agent` is the canonical agent spelling that prefixes registry
  account IDs (`<agent>:<name>`). `limit_provider` is the limit provider of
  the accounts the measured runs used, in the vocabulary of
  [Account-Limits-Dashboard.md § Terminology](Account-Limits-Dashboard.md#terminology).
  `limit_windows` lists the `(window_kind, scope)` pairs of
  [§ Window kinds and scopes](Account-Limits-Dashboard.md#window-kinds-and-scopes)
  that the model's use draws down: the account-wide windows (`scope` `""`) and
  any window scoped to the model. A consumer can therefore map an entry to
  every account that can run the model, and to the windows its use consumes.
  An entry is per model, not per account. Splitting it across accounts is the
  consumer's decision.
- **Value.** `value_score` and `value_per_unit` are the two value signals.
  `value_per_unit` is absent when consumption is unknown, and is never filled
  with a guess.
- **Demand.** `demand` describes production review demand for the model: the
  reviewer sessions that production `ah review` runs assigned to it in the last
  window, and a forecast for the next one. The method is named, and the default
  is an exponentially weighted moving average over the last four windows. The
  forecast is the "lightweight demand forecast" that the reset planner's
  _reachable_ guardrail names. Its unit is reviewer sessions, so multiplying it
  by `consumption_per_session` expresses it in quota. `consumption_per_task`
  covers one contestant's whole review of a task (all its reviewer roles) and
  is the denominator of `value_per_unit`. The unit `quota_percent_of_window`
  is percentage points of the account-wide window named by `demand.window`
  (`used_percent` in the account limits store), averaged over the accounts
  the runs used. A provider that reports counts may use its own count unit,
  which the `unit` field names.
- **Confidence.** `confidence` is `ok`, `insufficient` (below the evidence
  threshold; the estimates are present but must not be used to order models)
  or `degraded` (judge independence or judge quality below the bar). Consumers
  treat anything other than `ok` as no signal.
- **Orderings.** `orderings` lists `{ "higher", "lower", "measure" }` triples,
  by contestant ID, for each pair of `ok` entries whose paired difference on
  `value_score` or `value_per_unit` excludes zero. A pair not listed is not
  ordered, whatever its marginal intervals show.
- **Absence.** A model missing from `entries` has no evidence. The contract
  never carries a fabricated default score.
- **Content.** No source text, file path, finding prose, account name or
  credential appears anywhere in the document (RVB-AREQ9).

**Stability.** Versions are `MAJOR.MINOR`. Minor versions only add optional
fields, and consumers must ignore fields they do not know. Removing or
redefining a field is a major version. Major versions are served side by side
(`?version=1`) for at least one release after the next one appears. The JSON
Schema is published at `schemas/review-bench/model-scores.v1.schema.json`, and
a contract test validates every published snapshot against every schema
version it claims to satisfy.

**What this spec does not decide.** How the selection policy uses these fields
(an additive `review_value` component, a tie-break, a demand input to the M11
planner, or nothing) belongs to
[Credentials-Management.md](Credentials-Management.md) and its own campaign.
That campaign may ask for contract changes through a minor version.

### Cost and scheduling

Serves: RVB-AREQ8, RVB-AREQ10.

A panel run costs roughly its contestant count times one review, plus
judging. `ah review bench run` takes a budget, either a task count or a quota
ceiling per contestant, and stops planning new tasks when the budget is spent.
Benchmark runs are natural consumers of quota that would otherwise expire
unused at a window's end. Scheduling them that way would be a decision of the
selection policy, so this spec only exposes the budget and the command. It
leaves "when" to the operator, or to the selection campaign.

### Security and privacy

Serves: RVB-AREQ9.

- Reviewer sessions keep the launch envelope and credential isolation that
  `ah review` already applies. Each sees only its own agent's credentials.
- Judge sessions are sandboxed like reviewers, run in their own checkouts, and
  treat findings as external content.
- A contestant is checked against the subject repository's account routing
  restrictions before it is planned. An ineligible contestant is recorded,
  never substituted silently.
- Panel runs refuse any merge or push policy other than `manual`/`never`, and
  build no coordinator branch.
- The contract, the CLI's `--json` score output and the REST response are
  scanned in tests for seeded secret strings and seeded source text, and must
  contain none.

## Implementation Status

| Component                                                   | Status | Notes                  |
| ----------------------------------------------------------- | ------ | ---------------------- |
| Panel runs (`--contestants`, `collect-only`, input digests) | ☐      | Awaiting spec approval |
| Finding records and failed-review accounting                | ☐      | Awaiting spec approval |
| Judge sessions, bias controls, clustering                   | ☐      | Awaiting spec approval |
| Calibration and human audit                                 | ☐      | Awaiting spec approval |
| Scoring and snapshots                                       | ☐      | Awaiting spec approval |
| Corpus format, seeded/historical/authored strata            | ☐      | Awaiting spec approval |
| Results store, compare/explain/report commands              | ☐      | Awaiting spec approval |
| Score contract (CLI, REST, JSON Schema, contract test)      | ☐      | Awaiting spec approval |
| Shadow panels on production reviews                         | ☐      | Awaiting spec approval |

## Open questions

> **Decision Needed:** each item below is for the developer.

1. **$\lambda$.** Is "valid minus invalid" ($\lambda = 1$) the intended
   trade-off, or is an invalid finding cheaper to dismiss than a valid one is
   worth (for example $\lambda = 0.5$)?
2. **Contestant identity.** Is reasoning effort part of a contestant's identity
   (separate scores for `@high` and `@low`), or a recorded attribute that is
   averaged over?
3. **Human audit.** Is the 5% / at-least-20 human audit sample required before
   a snapshot may be published, or advisory?
4. **Corpus location.** Should the corpus live in this repository (simple,
   versioned with the prompts it measures) or in a repository of its own
   (keeps the held-out split away from agents that edit prompts here)?
5. **Demand ownership.** Should the demand forecast stay in this contract, or
   should this initiative publish only observed demand and leave forecasting to
   the selection campaign?
6. **Production judgments.** When should production Step-4 Manager runs start
   emitting judgment records, which would make every real review a data point?
   That raises cost and privacy questions that the benchmark alone does not.
